//! Docker 엔진을 다루는 고정 함수 모음.
//!
//! 모든 함수는 정해진 순서와 규칙대로만 동작한다. AI가 Docker 명령을 직접 만들지 않고,
//! 오케스트레이터가 이 함수들을 호출한다.

use std::collections::HashMap;
use std::time::Duration;

use bollard::Docker;
use bollard::exec::{StartExecOptions, StartExecResults};
use bollard::models::{ExecConfig, VolumeCreateRequest};
use bollard::query_parameters::{
    CreateContainerOptionsBuilder, CreateImageOptionsBuilder, KillContainerOptionsBuilder,
    ListContainersOptionsBuilder, RemoveContainerOptionsBuilder, RemoveVolumeOptionsBuilder,
    StatsOptionsBuilder, StopContainerOptionsBuilder,
};
use futures_util::{StreamExt, TryStreamExt};
use serde::Serialize;

use super::error::{DockerError, DockerResult, api_status};
use super::naming::{LABEL_MANAGED, LABEL_TASK, LABEL_VOLUME_ROLE, TaskId};
use super::spec::{self, AGENT_HOME_DIR, ImagePolicy, TEAM_DIR, TaskContainerSpec, WORKSPACE_DIR};
use super::stats::{self, TaskStats};

#[derive(Debug, Clone, Serialize)]
pub struct EngineStatus {
    pub reachable: bool,
    /// 연결을 시도한 주소 (예: unix:///Users/me/.docker/run/docker.sock)
    pub endpoint: String,
    pub version: Option<String>,
    pub api_version: Option<String>,
    pub os: Option<String>,
    pub error: Option<String>,
}

impl EngineStatus {
    /// 엔진에 붙지 못했을 때의 상태 (소켓이 아직 없는 경우 등)
    pub fn unreachable(endpoint: String, error: String) -> Self {
        Self { reachable: false, endpoint, version: None, api_version: None, os: None, error: Some(error) }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskContainerInfo {
    pub task_id: String,
    pub container_id: String,
    pub name: String,
    pub image: String,
    /// created / running / exited ...
    pub state: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub cmd: Vec<String>,
    /// 비밀값이 아닌 환경변수
    pub env: Vec<(String, String)>,
    /// 토큰 등 비밀값. 이 실행에만 넣고, 출력에서는 가린다.
    pub secret_env: Vec<(String, String)>,
    /// 출력에서 가릴 추가 비밀값 (주입하지 않은 다른 공급자 토큰 등)
    pub redact: Vec<String>,
    pub working_dir: Option<String>,
    /// 실행 사용자. None이면 컨테이너 기본 사용자(UID 1000). 앱 내부 준비 작업에서만 "0"(root)을 쓴다
    pub user: Option<String>,
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

impl ExecRequest {
    pub fn new(cmd: Vec<String>) -> Self {
        Self {
            cmd,
            env: Vec::new(),
            secret_env: Vec::new(),
            redact: Vec::new(),
            working_dir: None,
            user: None,
            timeout: Duration::from_secs(60),
            max_output_bytes: 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecResult {
    /// 시간 초과면 None
    pub exit_code: Option<i64>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
    /// 출력에 비밀값이 나타나 가린 경우 true (유출 감시)
    pub secret_leak_detected: bool,
}

#[derive(Clone)]
pub struct DockerManager {
    docker: Docker,
    policy: ImagePolicy,
    /// 연결한 주소 (화면에 보여 주는 용도)
    endpoint: String,
}

impl DockerManager {
    /// `DOCKER_HOST`가 있으면 따르고, 없으면 이 OS의 기본 자리(Windows는 named pipe, macOS·Linux는 소켓)에 연결한다.
    /// 실제 통신은 첫 호출 때 일어난다.
    pub fn connect(policy: ImagePolicy) -> DockerResult<Self> {
        Self::connect_to(policy, "")
    }

    /// 앱 설정의 Docker 주소(`host`)가 있으면 거기에, 비어 있으면 `connect`와 같은 자리에 연결한다.
    /// macOS·Linux에서는 소켓 파일이 아직 없으면(엔진이 꺼져 있으면) 여기서 실패한다. Windows의 pipe는 첫 호출 때 실패한다.
    pub fn connect_to(policy: ImagePolicy, host: &str) -> DockerResult<Self> {
        let endpoint = super::endpoint::resolve(host).map_err(DockerError::Connect)?;
        let docker = super::endpoint::connect(&endpoint).map_err(|e| DockerError::Connect(e.to_string()))?;
        Ok(Self { docker, policy, endpoint })
    }

    pub(crate) fn docker(&self) -> &Docker {
        &self.docker
    }

    pub async fn engine_status(&self) -> EngineStatus {
        if let Err(e) = self.docker.ping().await {
            return EngineStatus {
                reachable: false,
                endpoint: self.endpoint.clone(),
                version: None,
                api_version: None,
                os: None,
                error: Some(e.to_string()),
            };
        }
        match self.docker.version().await {
            Ok(v) => EngineStatus {
                reachable: true,
                endpoint: self.endpoint.clone(),
                version: v.version,
                api_version: v.api_version,
                os: v.os,
                error: None,
            },
            Err(e) => EngineStatus {
                reachable: true,
                endpoint: self.endpoint.clone(),
                version: None,
                api_version: None,
                os: None,
                error: Some(e.to_string()),
            },
        }
    }

    /// 이미지가 없으면 받아 온다. 정책 검사를 먼저 한다.
    pub async fn ensure_image(&self, image: &str) -> DockerResult<()> {
        spec::validate_image(image, &self.policy)?;
        match self.docker.inspect_image(image).await {
            Ok(_) => return Ok(()),
            Err(e) if api_status(&e) == Some(404) => {}
            Err(e) => return Err(e.into()),
        }
        let options = CreateImageOptionsBuilder::new().from_image(image).build();
        self.docker
            .create_image(Some(options), None, None)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }

    /// 작업용 볼륨 두 개(/workspace, /home/agent)를 만든다. 이미 있으면 그대로 쓴다.
    pub async fn ensure_task_volumes(&self, task: &TaskId) -> DockerResult<()> {
        for (name, role) in [(task.workspace_volume(), "workspace"), (task.home_volume(), "home")] {
            let mut labels = spec::managed_labels(task);
            labels.insert(LABEL_VOLUME_ROLE.to_string(), role.to_string());
            self.docker
                .create_volume(VolumeCreateRequest {
                    name: Some(name),
                    labels: Some(labels),
                    ..Default::default()
                })
                .await?;
        }
        Ok(())
    }

    /// 작업 컨테이너를 만들고 시작한다. 같은 작업의 컨테이너가 이미 있으면 그것을 시작해서 돌려준다.
    pub async fn create_task(&self, spec: &TaskContainerSpec) -> DockerResult<TaskContainerInfo> {
        spec::validate(spec, &self.policy)?;

        if let Some(existing) = self.find_task(&spec.task_id).await? {
            if existing.state != "running" {
                self.docker.start_container(&existing.container_id, None).await?;
            }
            return self.require_task(&spec.task_id).await;
        }

        self.ensure_image(&spec.image).await?;
        self.ensure_task_volumes(&spec.task_id).await?;
        if let Some(v) = &spec.shared_volume {
            self.ensure_memory_volume(v).await?;
        }

        let options = CreateContainerOptionsBuilder::new()
            .name(&spec.task_id.container_name())
            .build();
        let created = self
            .docker
            .create_container(Some(options), spec::build_create_body(spec))
            .await?;
        self.docker.start_container(&created.id, None).await?;

        self.verify_workspace_writable(&spec.task_id).await?;
        if spec.shared_volume.is_some() {
            self.open_team_dir(&spec.task_id).await?;
        }
        self.require_task(&spec.task_id).await
    }

    /// 팀 메모리 볼륨을 만든다 (이미 있으면 그대로). 작업 라벨 없이 앱 관리 라벨만 붙여, 팀원 컨테이너를 지워도 남는다.
    pub async fn ensure_memory_volume(&self, name: &str) -> DockerResult<()> {
        if !spec::is_memory_volume_name(name) {
            return Err(DockerError::Policy(format!("공유 볼륨 이름이 올바르지 않습니다: {name:?}")));
        }
        let labels = HashMap::from([
            (LABEL_MANAGED.to_string(), "true".to_string()),
            (LABEL_VOLUME_ROLE.to_string(), "memory".to_string()),
        ]);
        self.docker
            .create_volume(VolumeCreateRequest { name: Some(name.to_string()), labels: Some(labels), ..Default::default() })
            .await?;
        Ok(())
    }

    /// 팀 메모리 볼륨을 지운다 (공유 산출물 비우기). 쓰는 컨테이너가 있으면 Docker가 거절한다. 없으면 그대로 성공.
    pub async fn remove_memory_volume(&self, name: &str) -> DockerResult<()> {
        if !spec::is_memory_volume_name(name) {
            return Err(DockerError::Policy(format!("공유 볼륨 이름이 올바르지 않습니다: {name:?}")));
        }
        let options = RemoveVolumeOptionsBuilder::new().force(false).build();
        match self.docker.remove_volume(name, Some(options)).await {
            Ok(()) => Ok(()),
            Err(e) if api_status(&e) == Some(404) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// 새 볼륨은 root 소유라 실행 사용자(UID 1000)가 쓸 수 없다. root로 한 번 열어 둔다 (/tmp처럼 1777).
    /// 컨테이너는 모든 권한(capability)을 뺀 상태지만, 폴더 주인(root)이 권한을 바꾸는 데는 따로 권한이 필요 없다.
    ///
    /// 예전에는 `test -w /team || chmod`로 했는데, root로 실행하면 `test -w`가 늘 참이라 chmod가 한 번도 돌지 않았다.
    /// 그래서 새로 만든 볼륨에서는 팀원이 노트(/team/notes.md)와 공유 산출물을 쓰지 못했다. 지금은 권한 숫자를 직접 본다.
    /// 이미 만들어진 컨테이너도 고쳐지도록 턴마다 부른다 (이미 열려 있으면 아무것도 하지 않는다).
    pub async fn open_team_dir(&self, task: &TaskId) -> DockerResult<()> {
        let mut req = ExecRequest::new(vec!["sh".into(), "-c".into(), format!("[ \"$(stat -c %a {TEAM_DIR})\" = 1777 ] || chmod 1777 {TEAM_DIR}")]);
        req.timeout = Duration::from_secs(15);
        req.user = Some("0".into());
        let result = self.exec(task, req).await?;
        if result.exit_code == Some(0) {
            Ok(())
        } else {
            Err(DockerError::Prepare(format!("{TEAM_DIR}을(를) 쓸 수 있게 열지 못했습니다 ({})", result.stderr.trim())))
        }
    }

    /// 실행 사용자가 /workspace와 /home/agent에 쓸 수 있는지 확인한다.
    /// 기본 템플릿 이미지가 두 폴더를 UID 1000 소유로 만들어 두지 않았으면 여기서 실패한다.
    async fn verify_workspace_writable(&self, task: &TaskId) -> DockerResult<()> {
        let check = format!("test -w {WORKSPACE_DIR} && test -w {AGENT_HOME_DIR}");
        let mut req = ExecRequest::new(vec!["sh".into(), "-c".into(), check]);
        req.timeout = Duration::from_secs(15);
        let result = self.exec(task, req).await?;
        if result.exit_code == Some(0) {
            Ok(())
        } else {
            Err(DockerError::Prepare(format!(
                "{WORKSPACE_DIR} 또는 {AGENT_HOME_DIR}에 쓸 수 없습니다. 이미지에서 두 폴더를 UID 1000 소유로 만들어야 합니다 (exit {:?}, {})",
                result.exit_code,
                result.stderr.trim()
            )))
        }
    }

    /// 작업 컨테이너 안에서 명령을 실행하고 출력을 모은다.
    ///
    /// 시간이 초과되면 출력 읽기를 멈추고 `timed_out = true`를 돌려준다.
    /// 실행 중인 프로세스까지 멈추려면 호출한 쪽에서 `stop_task`나 `kill_task`를 부른다.
    pub async fn exec(&self, task: &TaskId, req: ExecRequest) -> DockerResult<ExecResult> {
        self.exec_with(task, req, |_, _| {}).await
    }

    /// `exec`와 같지만, 출력이 나올 때마다 한 줄씩 `on_line(줄, stderr인지)`로 넘긴다 (실시간 로그용).
    /// 넘기는 줄에서도 비밀값은 가린다.
    pub async fn exec_with(
        &self,
        task: &TaskId,
        req: ExecRequest,
        mut on_line: impl FnMut(&str, bool),
    ) -> DockerResult<ExecResult> {
        if req.cmd.is_empty() {
            return Err(DockerError::Policy("실행할 명령이 비어 있습니다".into()));
        }
        for (name, _) in req.env.iter().chain(req.secret_env.iter()) {
            spec::validate_env_name(name)?;
        }
        let container = self.require_task(task).await?;
        if container.state != "running" {
            return Err(DockerError::Policy(format!("작업 컨테이너가 실행 중이 아닙니다 ({})", container.state)));
        }

        let env: Vec<String> = req
            .env
            .iter()
            .chain(req.secret_env.iter())
            .map(|(k, v)| format!("{k}={v}"))
            .collect();

        let exec = self
            .docker
            .create_exec(
                &container.container_id,
                ExecConfig {
                    cmd: Some(req.cmd.clone()),
                    env: Some(env),
                    working_dir: Some(req.working_dir.clone().unwrap_or_else(|| WORKSPACE_DIR.to_string())),
                    user: req.user.clone(),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    attach_stdin: Some(false),
                    tty: Some(false),
                    privileged: Some(false),
                    ..Default::default()
                },
            )
            .await?;

        let started = self
            .docker
            .start_exec(&exec.id, Some(StartExecOptions { detach: false, tty: false, output_capacity: None }))
            .await?;

        let mut out = CappedBuf::new(req.max_output_bytes);
        let mut err = CappedBuf::new(req.max_output_bytes);
        let mut timed_out = false;
        let secrets: Vec<String> = req
            .secret_env
            .iter()
            .map(|(_, v)| v.clone())
            .chain(req.redact.iter().cloned())
            .collect();
        let mut pending_out: Vec<u8> = Vec::new();
        let mut pending_err: Vec<u8> = Vec::new();
        let mut emit = |pending: &mut Vec<u8>, bytes: &[u8], is_err: bool, flush: bool| {
            pending.extend_from_slice(bytes);
            while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=pos).collect();
                let text = String::from_utf8_lossy(&line[..line.len() - 1]).trim_end_matches('\r').to_string();
                let (text, _) = crate::credentials::redact_secrets(&text, &secrets);
                on_line(&text, is_err);
            }
            if flush && !pending.is_empty() {
                let text = String::from_utf8_lossy(pending).to_string();
                let (text, _) = crate::credentials::redact_secrets(&text, &secrets);
                on_line(&text, is_err);
                pending.clear();
            }
        };

        if let StartExecResults::Attached { mut output, .. } = started {
            let deadline = tokio::time::Instant::now() + req.timeout;
            loop {
                match tokio::time::timeout_at(deadline, output.next()).await {
                    Err(_) => {
                        timed_out = true;
                        break;
                    }
                    Ok(None) => break,
                    Ok(Some(chunk)) => match chunk? {
                        bollard::container::LogOutput::StdOut { message }
                        | bollard::container::LogOutput::Console { message } => {
                            out.push(&message);
                            emit(&mut pending_out, &message, false, false);
                        }
                        bollard::container::LogOutput::StdErr { message } => {
                            err.push(&message);
                            emit(&mut pending_err, &message, true, false);
                        }
                        bollard::container::LogOutput::StdIn { .. } => {}
                    },
                }
            }
            emit(&mut pending_out, &[], false, true);
            emit(&mut pending_err, &[], true, true);
        }

        let exit_code = if timed_out {
            None
        } else {
            self.docker.inspect_exec(&exec.id).await?.exit_code
        };

        let (stdout, leak_out) = crate::credentials::redact_secrets(&out.into_string(), &secrets);
        let (stderr, leak_err) = crate::credentials::redact_secrets(&err.into_string(), &secrets);

        Ok(ExecResult {
            exit_code,
            stdout,
            stderr,
            timed_out,
            truncated: out.truncated || err.truncated,
            secret_leak_detected: leak_out || leak_err,
        })
    }

    /// tar 묶음을 컨테이너의 `dest` 폴더에 푼다.
    pub async fn upload_tar(&self, task: &TaskId, dest: &str, tar: Vec<u8>) -> DockerResult<()> {
        let container = self.require_task(task).await?;
        let options = bollard::query_parameters::UploadToContainerOptionsBuilder::new().path(dest).build();
        self.docker
            .upload_to_container(&container.container_id, Some(options), bollard::body_full(bytes::Bytes::from(tar)))
            .await?;
        Ok(())
    }

    /// 컨테이너 안 파일 하나를 읽는다. 없으면 None. 폴더나 특수 파일이면 오류.
    pub async fn download_file(&self, task: &TaskId, path: &str) -> DockerResult<Option<Vec<u8>>> {
        let container = self.require_task(task).await?;
        let options = bollard::query_parameters::DownloadFromContainerOptionsBuilder::new().path(path).build();
        let mut stream = self.docker.download_from_container(&container.container_id, Some(options));
        let mut tar_bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(c) => tar_bytes.extend_from_slice(&c),
                Err(e) if api_status(&e) == Some(404) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        }
        let mut archive = tar::Archive::new(&tar_bytes[..]);
        let entries = archive.entries().map_err(|e| DockerError::Prepare(format!("파일 묶음을 읽지 못했습니다: {e}")))?;
        for entry in entries {
            let mut entry = entry.map_err(|e| DockerError::Prepare(e.to_string()))?;
            if entry.header().entry_type().is_file() {
                let mut data = Vec::new();
                std::io::Read::read_to_end(&mut entry, &mut data).map_err(|e| DockerError::Prepare(e.to_string()))?;
                return Ok(Some(data));
            }
        }
        Err(DockerError::Prepare(format!("일반 파일이 아닙니다: {path}")))
    }

    /// 정상 종료 신호를 보내고 `grace_secs`초 뒤에도 안 멈추면 강제 종료한다.
    pub async fn stop_task(&self, task: &TaskId, grace_secs: i32) -> DockerResult<()> {
        let container = self.require_task(task).await?;
        let options = StopContainerOptionsBuilder::new().t(grace_secs.max(0)).build();
        match self.docker.stop_container(&container.container_id, Some(options)).await {
            Ok(()) => Ok(()),
            // 304: 이미 멈춰 있음
            Err(e) if api_status(&e) == Some(304) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// 즉시 정지 (SIGKILL).
    pub async fn kill_task(&self, task: &TaskId) -> DockerResult<()> {
        let container = self.require_task(task).await?;
        let options = KillContainerOptionsBuilder::new().signal("SIGKILL").build();
        match self.docker.kill_container(&container.container_id, Some(options)).await {
            Ok(()) => Ok(()),
            // 409: 실행 중이 아님
            Err(e) if api_status(&e) == Some(409) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// 컨테이너를 지운다. `remove_volumes`가 false면 볼륨은 남겨서 나중에 다시 띄우거나 resume할 수 있다.
    pub async fn remove_task(&self, task: &TaskId, remove_volumes: bool) -> DockerResult<()> {
        if let Some(container) = self.find_task(task).await? {
            let options = RemoveContainerOptionsBuilder::new().force(true).v(false).build();
            match self.docker.remove_container(&container.container_id, Some(options)).await {
                Ok(()) => {}
                Err(e) if api_status(&e) == Some(404) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if remove_volumes {
            for name in [task.workspace_volume(), task.home_volume()] {
                let options = RemoveVolumeOptionsBuilder::new().force(false).build();
                match self.docker.remove_volume(&name, Some(options)).await {
                    Ok(()) => {}
                    Err(e) if api_status(&e) == Some(404) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }

    /// 앱이 만든 작업 컨테이너만 돌려준다 (라벨로 구분).
    pub async fn list_tasks(&self) -> DockerResult<Vec<TaskContainerInfo>> {
        self.list_by_label(&format!("{LABEL_MANAGED}=true")).await
    }

    pub async fn find_task(&self, task: &TaskId) -> DockerResult<Option<TaskContainerInfo>> {
        let found = self.list_by_label(&format!("{LABEL_TASK}={}", task.as_str())).await?;
        Ok(found
            .into_iter()
            .find(|c| c.name == task.container_name() && c.task_id == task.as_str()))
    }

    async fn require_task(&self, task: &TaskId) -> DockerResult<TaskContainerInfo> {
        self.find_task(task)
            .await?
            .ok_or_else(|| DockerError::NotFound(task.container_name()))
    }

    async fn list_by_label(&self, label: &str) -> DockerResult<Vec<TaskContainerInfo>> {
        let filters: HashMap<&str, Vec<&str>> = HashMap::from([("label", vec![label])]);
        let options = ListContainersOptionsBuilder::new().all(true).filters(&filters).build();
        let containers = self.docker.list_containers(Some(options)).await?;
        Ok(containers
            .into_iter()
            .filter(|c| {
                c.labels
                    .as_ref()
                    .and_then(|l| l.get(LABEL_MANAGED))
                    .is_some_and(|v| v == "true")
            })
            .map(|c| {
                let labels = c.labels.unwrap_or_default();
                TaskContainerInfo {
                    task_id: labels.get(LABEL_TASK).cloned().unwrap_or_default(),
                    container_id: c.id.unwrap_or_default(),
                    name: c
                        .names
                        .and_then(|n| n.into_iter().next())
                        .map(|n| n.trim_start_matches('/').to_string())
                        .unwrap_or_default(),
                    image: c.image.unwrap_or_default(),
                    state: c.state.map(|s| s.to_string()).unwrap_or_default(),
                    status: c.status.unwrap_or_default(),
                }
            })
            .collect())
    }

    /// CPU·메모리 사용량. CPU 계산을 위해 Docker가 약 1초 동안 두 번 측정한다.
    pub async fn task_stats(&self, task: &TaskId) -> DockerResult<TaskStats> {
        let container = self.require_task(task).await?;
        let options = StatsOptionsBuilder::new().stream(false).one_shot(false).build();
        let sample = self
            .docker
            .stats(&container.container_id, Some(options))
            .next()
            .await
            .ok_or_else(|| DockerError::NotFound(task.container_name()))??;
        Ok(stats::summarize(&sample))
    }
}

/// 크기 제한이 있는 출력 버퍼. 한계를 넘으면 버리고 표시만 남긴다.
struct CappedBuf {
    buf: Vec<u8>,
    cap: usize,
    truncated: bool,
}

impl CappedBuf {
    fn new(cap: usize) -> Self {
        Self { buf: Vec::new(), cap, truncated: false }
    }

    fn push(&mut self, bytes: &[u8]) {
        let room = self.cap.saturating_sub(self.buf.len());
        if bytes.len() > room {
            self.buf.extend_from_slice(&bytes[..room]);
            self.truncated = true;
        } else {
            self.buf.extend_from_slice(bytes);
        }
    }

    /// 여러 조각으로 나뉜 UTF-8도 깨지지 않도록 마지막에 한 번만 변환한다.
    fn into_string(&self) -> String {
        String::from_utf8_lossy(&self.buf).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capped_buf_truncates_at_limit() {
        let mut b = CappedBuf::new(5);
        b.push(b"abc");
        b.push(b"defg");
        assert_eq!(b.into_string(), "abcde");
        assert!(b.truncated);
    }

    #[test]
    fn capped_buf_joins_split_utf8() {
        let mut b = CappedBuf::new(100);
        let bytes = "한글".as_bytes();
        b.push(&bytes[..2]);
        b.push(&bytes[2..]);
        assert_eq!(b.into_string(), "한글");
        assert!(!b.truncated);
    }

    /// 실제 Docker 엔진이 필요한 통합 테스트. `cargo test -- --ignored`로 실행.
    /// OE_TEST_IMAGE에 /workspace와 /home/agent를 UID 1000 소유로 가진 이미지를 지정해야 한다.
    #[tokio::test]
    #[ignore]
    async fn lifecycle_against_real_engine() {
        let image = std::env::var("OE_TEST_IMAGE").expect("OE_TEST_IMAGE를 지정하세요");
        let mgr = DockerManager::connect(ImagePolicy { require_digest: false }).unwrap();
        assert!(mgr.engine_status().await.reachable);

        let task = TaskId::parse("it-lifecycle").unwrap();
        let _ = mgr.remove_task(&task, true).await;

        let info = mgr.create_task(&TaskContainerSpec::new(task.clone(), image)).await.unwrap();
        assert_eq!(info.state, "running");

        let mut req = ExecRequest::new(vec!["sh".into(), "-c".into(), "echo hi; echo $T >&2".into()]);
        req.secret_env.push(("T".into(), "super-secret-value".into()));
        let r = mgr.exec(&task, req).await.unwrap();
        assert_eq!(r.exit_code, Some(0));
        assert_eq!(r.stdout.trim(), "hi");
        assert!(r.secret_leak_detected);
        assert!(!r.stderr.contains("super-secret-value"));

        let mut slow = ExecRequest::new(vec!["sleep".into(), "30".into()]);
        slow.timeout = Duration::from_secs(1);
        assert!(mgr.exec(&task, slow).await.unwrap().timed_out);

        mgr.stop_task(&task, 2).await.unwrap();
        mgr.remove_task(&task, true).await.unwrap();
        assert!(mgr.find_task(&task).await.unwrap().is_none());
    }
}
