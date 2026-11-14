//! 작업 컨테이너 설정과 안전 규칙.
//!
//! `TaskContainerSpec`은 금지된 설정(privileged, 호스트 경로 마운트, Docker 소켓, host 네트워크)을
//! 애초에 표현할 수 없게 만든 타입이다. `validate`가 나머지 규칙을 검사하고,
//! `build_create_body`가 항상 같은 보안 기본값으로 Docker 생성 요청을 만든다.

use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, RestartPolicy, RestartPolicyNameEnum};
use serde::{Deserialize, Serialize};

use super::error::DockerError;
use super::naming::{LABEL_MANAGED, LABEL_PREFIX, LABEL_TASK, TaskId};

/// 저장소 worktree가 마운트되는 위치. 모든 작업은 여기서 한다.
pub const WORKSPACE_DIR: &str = "/workspace";
/// CLI 세션·설정이 남는 위치 (resume용).
pub const AGENT_HOME_DIR: &str = "/home/agent";
/// 팀 공유 메모리가 붙는 위치. 같은 프로젝트의 팀 컨테이너가 모두 같은 볼륨을 본다 (노트·공유 산출물).
pub const TEAM_DIR: &str = "/team";
/// 팀 공유 메모리 볼륨 이름 접두사. 이 접두사로 시작하는 앱 볼륨만 공유로 붙일 수 있다.
pub const MEMORY_VOLUME_PREFIX: &str = "oe-memory-";
/// 인증 파일을 메모리에만 두는 위치 (tmpfs). 볼륨에 남지 않는다.
pub const SECRETS_DIR: &str = "/run/oe-secrets";
/// 컨테이너 실행 사용자. 기본 템플릿 이미지는 이 UID/GID로 /workspace와 /home/agent를 만들어 둬야 한다.
pub const AGENT_UID: u32 = 1000;
pub const AGENT_GID: u32 = 1000;

const MIN_MEMORY_BYTES: i64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// 네트워크 없음.
    None,
    /// Docker 기본 bridge 네트워크.
    Bridge,
    /// 앱이 만든 이름 있는 네트워크 (허용 목록 프록시용).
    Named(String),
}

impl NetworkPolicy {
    fn mode(&self) -> String {
        match self {
            NetworkPolicy::None => "none".into(),
            NetworkPolicy::Bridge => "bridge".into(),
            NetworkPolicy::Named(name) => name.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub memory_bytes: i64,
    /// CPU 1개 = 1_000_000_000
    pub nano_cpus: i64,
    pub pids: i64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_bytes: 4 * 1024 * 1024 * 1024,
            nano_cpus: 2_000_000_000,
            pids: 512,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImagePolicy {
    /// 이미지는 digest(`@sha256:...`)로 고정해야 한다 (기획서 9장).
    pub require_digest: bool,
}

impl Default for ImagePolicy {
    fn default() -> Self {
        Self { require_digest: true }
    }
}

#[derive(Debug, Clone)]
pub struct TaskContainerSpec {
    pub task_id: TaskId,
    pub image: String,
    pub network: NetworkPolicy,
    pub limits: ResourceLimits,
    /// 비밀값이 아닌 환경변수만. 토큰은 exec 시점에만 넣는다.
    pub env: Vec<(String, String)>,
    pub extra_labels: BTreeMap<String, String>,
    /// 여러 컨테이너가 함께 쓰는 팀 메모리 볼륨 (`oe-memory-…`). 있으면 /team에 붙인다.
    /// 호스트 경로가 아니라 앱이 만든 Docker 볼륨만 받는다.
    pub shared_volume: Option<String>,
}

impl TaskContainerSpec {
    pub fn new(task_id: TaskId, image: impl Into<String>) -> Self {
        Self {
            task_id,
            image: image.into(),
            network: NetworkPolicy::Bridge,
            limits: ResourceLimits::default(),
            env: Vec::new(),
            extra_labels: BTreeMap::new(),
            shared_volume: None,
        }
    }
}

/// 이름에 이 단어가 들어간 환경변수는 컨테이너 생성 시 넣을 수 없다.
const SECRET_HINTS: [&str; 6] = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "API_KEY", "CREDENTIAL"];

pub fn validate(spec: &TaskContainerSpec, policy: &ImagePolicy) -> Result<(), DockerError> {
    validate_image(&spec.image, policy)?;
    validate_network(&spec.network)?;
    validate_limits(&spec.limits)?;
    if let Some(v) = &spec.shared_volume {
        if !is_memory_volume_name(v) {
            return Err(DockerError::Policy(format!("공유 볼륨 이름이 올바르지 않습니다: {v:?}")));
        }
    }
    for (name, _) in &spec.env {
        validate_env_name(name)?;
        let upper = name.to_ascii_uppercase();
        if SECRET_HINTS.iter().any(|h| upper.contains(h)) {
            return Err(DockerError::Policy(format!(
                "비밀값으로 보이는 환경변수 {name}는 컨테이너 생성 설정에 넣을 수 없습니다. 실행(exec) 시점에 주입하세요"
            )));
        }
    }
    for key in spec.extra_labels.keys() {
        if key.starts_with(LABEL_PREFIX) {
            return Err(DockerError::Policy(format!("앱 전용 라벨 {key}는 덮어쓸 수 없습니다")));
        }
    }
    Ok(())
}

pub fn validate_image(image: &str, policy: &ImagePolicy) -> Result<(), DockerError> {
    if image.is_empty() || image.chars().any(char::is_whitespace) {
        return Err(DockerError::Policy(format!("이미지 이름이 올바르지 않습니다: {image:?}")));
    }
    // 앱이 프로젝트 설계도로 빌드한 이미지(oe-env-…:<내용 해시>)는 태그 자체가 내용으로 고정돼 있다
    if policy.require_digest && !has_sha256_digest(image) && !super::env::is_app_env_image(image) {
        return Err(DockerError::Policy(format!(
            "이미지는 digest로 고정해야 합니다 (예: node:22@sha256:<64자리>): {image}"
        )));
    }
    Ok(())
}

fn has_sha256_digest(image: &str) -> bool {
    match image.split_once("@sha256:") {
        Some((name, hex)) => {
            !name.is_empty() && hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())
        }
        None => false,
    }
}

/// 팀 메모리 볼륨 이름인지 (`oe-memory-` + 소문자·숫자·`-`). 다른 볼륨이나 호스트 경로를 붙이지 못하게 좁게 받는다.
pub fn is_memory_volume_name(name: &str) -> bool {
    name.len() <= 64
        && name.strip_prefix(MEMORY_VOLUME_PREFIX).is_some_and(|rest| {
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        })
}

fn validate_network(network: &NetworkPolicy) -> Result<(), DockerError> {
    if let NetworkPolicy::Named(name) = network {
        let lower = name.to_ascii_lowercase();
        if lower == "host" || lower.starts_with("container:") || lower == "none" || lower == "bridge" {
            return Err(DockerError::Policy(format!("허용되지 않는 네트워크 이름입니다: {name}")));
        }
        let ok = !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !ok {
            return Err(DockerError::Policy(format!("네트워크 이름이 올바르지 않습니다: {name}")));
        }
    }
    Ok(())
}

fn validate_limits(limits: &ResourceLimits) -> Result<(), DockerError> {
    if limits.memory_bytes < MIN_MEMORY_BYTES || limits.nano_cpus <= 0 || limits.pids <= 0 {
        return Err(DockerError::Policy(format!(
            "자원 제한이 올바르지 않습니다 (메모리 64MiB 이상, CPU·프로세스 수는 양수): {limits:?}"
        )));
    }
    Ok(())
}

pub(crate) fn validate_env_name(name: &str) -> Result<(), DockerError> {
    let mut chars = name.chars();
    let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if first_ok && chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(DockerError::Policy(format!("환경변수 이름이 올바르지 않습니다: {name:?}")))
    }
}

pub fn managed_labels(task_id: &TaskId) -> HashMap<String, String> {
    HashMap::from([
        (LABEL_MANAGED.to_string(), "true".to_string()),
        (LABEL_TASK.to_string(), task_id.as_str().to_string()),
    ])
}

/// 검증을 통과한 설정으로 컨테이너 생성 요청을 만든다. 보안 기본값은 여기서 고정된다.
pub fn build_create_body(spec: &TaskContainerSpec) -> ContainerCreateBody {
    let mut labels = managed_labels(&spec.task_id);
    for (k, v) in &spec.extra_labels {
        labels.insert(k.clone(), v.clone());
    }

    let mut env = vec![format!("HOME={AGENT_HOME_DIR}")];
    env.extend(spec.env.iter().map(|(k, v)| format!("{k}={v}")));

    let volume = |source: String, target: &str| Mount {
        source: Some(source),
        target: Some(target.to_string()),
        typ: Some(MountType::VOLUME),
        read_only: Some(false),
        ..Default::default()
    };

    let host_config = HostConfig {
        privileged: Some(false),
        cap_drop: Some(vec!["ALL".into()]),
        security_opt: Some(vec!["no-new-privileges:true".into()]),
        network_mode: Some(spec.network.mode()),
        mounts: Some({
            let mut m = vec![
                volume(spec.task_id.workspace_volume(), WORKSPACE_DIR),
                volume(spec.task_id.home_volume(), AGENT_HOME_DIR),
            ];
            if let Some(v) = &spec.shared_volume {
                m.push(volume(v.clone(), TEAM_DIR));
            }
            m
        }),
        tmpfs: Some(HashMap::from([(
            SECRETS_DIR.to_string(),
            format!("rw,noexec,nosuid,size=1m,mode=0700,uid={AGENT_UID},gid={AGENT_GID}"),
        )])),
        memory: Some(spec.limits.memory_bytes),
        memory_swap: Some(spec.limits.memory_bytes),
        nano_cpus: Some(spec.limits.nano_cpus),
        pids_limit: Some(spec.limits.pids),
        init: Some(true),
        restart_policy: Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::NO),
            maximum_retry_count: None,
        }),
        auto_remove: Some(false),
        ..Default::default()
    };

    ContainerCreateBody {
        image: Some(spec.image.clone()),
        user: Some(format!("{AGENT_UID}:{AGENT_GID}")),
        working_dir: Some(WORKSPACE_DIR.to_string()),
        env: Some(env),
        labels: Some(labels),
        // 컨테이너는 살아만 있고, 실제 작업은 exec로 실행한다.
        entrypoint: Some(vec!["sleep".into()]),
        cmd: Some(vec!["infinity".into()]),
        tty: Some(false),
        open_stdin: Some(false),
        host_config: Some(host_config),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "node:22@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn spec() -> TaskContainerSpec {
        TaskContainerSpec::new(TaskId::parse("t1").unwrap(), DIGEST)
    }

    #[test]
    fn digest_is_required_by_default() {
        let policy = ImagePolicy::default();
        assert!(validate_image(DIGEST, &policy).is_ok());
        assert!(validate_image("node:22", &policy).is_err());
        assert!(validate_image("node@sha256:short", &policy).is_err());
        assert!(validate_image("@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", &policy).is_err());
        assert!(validate_image("node:22", &ImagePolicy { require_digest: false }).is_ok());
        assert!(validate_image("oe-env-decompiler:0123456789ab", &policy).is_ok(), "앱이 빌드한 환경 이미지는 허용");
        assert!(validate_image("node 22", &ImagePolicy { require_digest: false }).is_err());
    }

    #[test]
    fn forbidden_networks_are_rejected() {
        for name in ["host", "HOST", "container:abc", "none", "bridge", "bad name"] {
            let mut s = spec();
            s.network = NetworkPolicy::Named(name.into());
            assert!(validate(&s, &ImagePolicy::default()).is_err(), "should reject {name}");
        }
        let mut s = spec();
        s.network = NetworkPolicy::Named("oe-net".into());
        assert!(validate(&s, &ImagePolicy::default()).is_ok());
    }

    #[test]
    fn secret_like_env_is_rejected_at_create_time() {
        for name in ["CLAUDE_CODE_OAUTH_TOKEN", "OPENAI_API_KEY", "db_password"] {
            let mut s = spec();
            s.env.push((name.into(), "x".into()));
            assert!(validate(&s, &ImagePolicy::default()).is_err(), "should reject {name}");
        }
        let mut s = spec();
        s.env.push(("NODE_ENV".into(), "test".into()));
        assert!(validate(&s, &ImagePolicy::default()).is_ok());
    }

    #[test]
    fn app_labels_cannot_be_overridden() {
        let mut s = spec();
        s.extra_labels.insert(LABEL_MANAGED.into(), "false".into());
        assert!(validate(&s, &ImagePolicy::default()).is_err());
    }

    #[test]
    fn limits_are_checked() {
        let mut s = spec();
        s.limits.memory_bytes = 1024;
        assert!(validate(&s, &ImagePolicy::default()).is_err());
    }

    #[test]
    fn create_body_has_fixed_security_defaults() {
        let body = build_create_body(&spec());
        let hc = body.host_config.as_ref().unwrap();
        assert_eq!(hc.privileged, Some(false));
        assert_eq!(hc.cap_drop.as_deref(), Some(&["ALL".to_string()][..]));
        assert_eq!(hc.security_opt.as_deref(), Some(&["no-new-privileges:true".to_string()][..]));
        assert_eq!(hc.network_mode.as_deref(), Some("bridge"));
        assert!(hc.binds.is_none(), "호스트 경로 마운트는 없어야 함");
        let mounts = hc.mounts.as_ref().unwrap();
        assert!(mounts.iter().all(|m| m.typ == Some(MountType::VOLUME)));
        let targets: Vec<_> = mounts.iter().filter_map(|m| m.target.as_deref()).collect();
        assert_eq!(targets, [WORKSPACE_DIR, AGENT_HOME_DIR]);
        assert!(hc.tmpfs.as_ref().unwrap().contains_key(SECRETS_DIR));
        assert_eq!(body.user.as_deref(), Some("1000:1000"));
        assert_eq!(body.working_dir.as_deref(), Some(WORKSPACE_DIR));
        let labels = body.labels.as_ref().unwrap();
        assert_eq!(labels.get(LABEL_MANAGED).map(String::as_str), Some("true"));
        assert_eq!(labels.get(LABEL_TASK).map(String::as_str), Some("t1"));
    }

    #[test]
    fn memory_volume_is_mounted_at_team_dir_only_when_valid() {
        assert!(is_memory_volume_name("oe-memory-32d751"));
        for bad in ["oe-memory-", "memory-32d751", "oe-t1-home", "oe-memory-../x", "oe-memory-A1", "C:/data"] {
            assert!(!is_memory_volume_name(bad), "{bad}");
        }
        let mut s = spec();
        s.shared_volume = Some("/var/run/docker.sock".into());
        assert!(validate(&s, &ImagePolicy::default()).is_err(), "호스트 경로는 공유 볼륨으로 붙일 수 없다");
        s.shared_volume = Some("oe-memory-32d751".into());
        let mounts = build_create_body(&s).host_config.unwrap().mounts.unwrap();
        let team = mounts.iter().find(|m| m.target.as_deref() == Some(TEAM_DIR)).expect("/team 마운트");
        assert_eq!(team.typ, Some(MountType::VOLUME));
        assert_eq!(team.source.as_deref(), Some("oe-memory-32d751"));
        assert!(build_create_body(&spec()).host_config.unwrap().mounts.unwrap().iter().all(|m| m.target.as_deref() != Some(TEAM_DIR)));
    }

    #[test]
    fn create_body_never_contains_secret_env() {
        let body = build_create_body(&spec());
        let env = body.env.unwrap();
        assert!(env.iter().all(|e| !e.to_ascii_uppercase().contains("TOKEN")));
    }
}
