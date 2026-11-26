//! 실행 전 점검 (기획서 20.4). 막힘(block)이 하나라도 있으면 실행하지 않는다.

use std::collections::HashSet;

use serde::Serialize;

use super::project::{ALWAYS_PROTECTED, ProjectSettings, is_model_name, parse_memory};
use crate::credentials::Provider;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// 고치기 전에는 실행할 수 없음
    Block,
    /// 실행은 되지만 확인을 권함
    Warn,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Issue {
    pub level: Level,
    /// 화면에서 해당 입력란으로 이동할 때 쓰는 항목 이름 (예: "environment.image", "app.docker")
    pub field: String,
    pub message: String,
}

/// 점검에 필요한 바깥 상태. 화면 없이 테스트할 수 있게 값으로 받는다.
pub struct Context<'a> {
    pub project: &'a ProjectSettings,
    pub docker_reachable: bool,
    pub saved_providers: &'a HashSet<Provider>,
    /// 토큰 폴더가 프로젝트 안에 있으면 Some(설명)
    pub credentials_inside_project: Option<String>,
    /// 실행 환경 설계도(.orchestration/environment/Dockerfile)가 있는지
    pub has_dockerfile: bool,
}

/// MVP에서 실제로 실행할 수 있는 공급자 (기획서 14장)
const SUPPORTED: [Provider; 1] = [Provider::Claude];

pub fn check(ctx: &Context) -> Vec<Issue> {
    let mut out = Vec::new();
    let mut block = |field: &str, message: String| out.push(Issue { level: Level::Block, field: field.into(), message });
    let p = ctx.project;

    if !ctx.docker_reachable {
        block("app.docker", "Docker에 연결할 수 없습니다. Docker Desktop을 실행하세요".into());
    }
    if let Some(why) = &ctx.credentials_inside_project {
        block("app.credentials", why.clone());
    }

    if p.project.name.trim().is_empty() {
        block("project.name", "프로젝트 이름이 비어 있습니다".into());
    }
    // 작업 컨테이너 이미지는 이 설계도로만 만든다. 없으면 팀을 시작할 때 기본 설계도를 만든다 (engine::ensure_project_files)
    let no_dockerfile = !ctx.has_dockerfile;
    match parse_memory(&p.environment.memory) {
        Some(b) if b >= 64 * 1024 * 1024 => {}
        _ => block("environment.memory", format!("메모리 값이 올바르지 않습니다: {:?} (예: 4GiB, 64MiB 이상)", p.environment.memory)),
    }
    if !(p.environment.cpus > 0.0 && p.environment.cpus <= 64.0) {
        block("environment.cpus", "CPU 수는 0보다 크고 64 이하여야 합니다".into());
    }
    for host in &p.environment.network {
        if !is_host_name(host) {
            block("environment.network", format!("허용 목록에는 호스트 이름만 씁니다: {host:?} (예: registry.npmjs.org)"));
        }
    }

    // 팀은 고정 자리(리더·작업자·리뷰)로 돌고 모두 Claude를 쓴다
    for (seat, model) in p.team.models() {
        if !is_model_name(model.trim()) {
            block("team", format!("{seat} 모델 이름이 올바르지 않습니다: {model:?} (예: opus, sonnet, claude-opus-5-5)"));
        }
    }
    if !p.team.effort.trim().is_empty() && p.team.effort().is_none() {
        block("team", format!("작업 강도 값이 올바르지 않습니다: {:?} (low, medium, high, xhigh, max 중 하나)", p.team.effort));
    }
    if !SUPPORTED.iter().all(|p| ctx.saved_providers.contains(p)) {
        block("app.credentials", "Claude 토큰이 저장되어 있지 않습니다".into());
    }

    let mut warn = |field: &str, message: String| out.push(Issue { level: Level::Warn, field: field.into(), message });
    // environment.image는 화면에서 뺀 칸이라 확인할 방법이 없다 (예전 감지 결과에 남아 있을 수 있음)
    for field in p.meta.unconfirmed.iter().filter(|f| *f != "environment.image") {
        warn(field, format!("자동으로 채운 값을 아직 확인하지 않았습니다: {}", label(field)));
    }
    if !p.policy.protected.iter().any(|x| x == ALWAYS_PROTECTED) {
        warn("policy.protected", format!("{ALWAYS_PROTECTED}가 보호 경로에 없습니다. 저장하면 자동으로 추가됩니다"));
    }
    if no_dockerfile {
        warn(
            "environment.dockerfile",
            "실행 환경 설계도(.orchestration/environment/Dockerfile)가 없습니다. 팀을 시작하면 프로젝트 언어에 맞는 기본 설계도를 만들어 드립니다".into(),
        );
    }
    if !p.environment.image.trim().is_empty() {
        warn(
            "environment.image",
            "project.toml의 environment.image 값은 쓰지 않습니다. 작업 컨테이너는 .orchestration/environment/Dockerfile로 만듭니다".into(),
        );
    }

    // 막힘을 먼저, 같은 수준은 넣은 순서대로
    out.sort_by_key(|i| i.level != Level::Block);
    dedupe(out)
}

fn dedupe(issues: Vec<Issue>) -> Vec<Issue> {
    let mut seen = HashSet::new();
    issues.into_iter().filter(|i| seen.insert((i.field.clone(), i.message.clone()))).collect()
}

fn is_host_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 253
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '*')
        && !s.starts_with('.')
        && !s.ends_with('.')
}

/// 화면에 보여줄 항목 이름
pub fn label(field: &str) -> &str {
    match field {
        "project.name" => "프로젝트 이름",
        "environment.image" => "실행 환경 이미지",
        "environment.dockerfile" => "실행 환경 설계도",
        "environment.network" => "네트워크 허용 목록",
        "environment.memory" => "메모리",
        "environment.cpus" => "CPU",
        "team" => "팀 자리별 모델",
        "policy.protected" => "보호 경로",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> ProjectSettings {
        let mut p = ProjectSettings::default();
        p.project.name = "shop".into();
        p.environment.network = vec!["registry.npmjs.org".into()];
        p
    }

    fn run(p: &ProjectSettings, docker: bool, claude_token: bool) -> Vec<Issue> {
        run_with(p, docker, claude_token, true)
    }

    fn run_with(p: &ProjectSettings, docker: bool, claude_token: bool, has_dockerfile: bool) -> Vec<Issue> {
        let providers: HashSet<Provider> = if claude_token { [Provider::Claude].into() } else { HashSet::new() };
        check(&Context { project: p, docker_reachable: docker, saved_providers: &providers, credentials_inside_project: None, has_dockerfile })
    }

    fn blocks(issues: &[Issue]) -> Vec<&str> {
        issues.iter().filter(|i| i.level == Level::Block).map(|i| i.field.as_str()).collect()
    }

    #[test]
    fn ready_project_has_no_issues() {
        assert!(run(&ready(), true, true).is_empty(), "{:?}", run(&ready(), true, true));
    }

    #[test]
    fn missing_docker_and_token_block() {
        let b = run(&ready(), false, false);
        let fields = blocks(&b);
        assert_eq!(fields[0], "app.docker");
        assert!(fields.contains(&"app.credentials"));
        assert!(fields.iter().all(|f| *f == "app.docker" || *f == "app.credentials"), "{b:?}");
    }

    #[test]
    fn missing_dockerfile_only_warns() {
        // 없으면 팀을 시작할 때 기본 설계도를 만든다. 막지 않고 알리기만 한다
        let issues = run_with(&ready(), true, true, false);
        assert!(blocks(&issues).is_empty(), "{issues:?}");
        assert!(issues.iter().any(|i| i.field == "environment.dockerfile" && i.level == Level::Warn));
    }

    #[test]
    fn image_field_is_ignored_with_a_warning() {
        let mut p = ready();
        p.environment.image = "node:22".into();
        let issues = run(&p, true, true);
        assert!(blocks(&issues).is_empty(), "{issues:?}");
        assert!(issues.iter().any(|i| i.field == "environment.image" && i.level == Level::Warn));
        p.meta.unconfirmed = vec!["environment.image".into()];
        p.environment.image.clear();
        assert!(run(&p, true, true).is_empty(), "예전 감지 결과의 이미지 확인 요청은 무시");
    }

    #[test]
    fn bad_values_block() {
        let mut p = ready();
        p.environment.memory = "lots".into();
        p.environment.network.push("https://evil.example/x".into());
        p.team.worker_model = "sonnet --dangerously".into();
        let b = run(&p, true, true);
        let fields = blocks(&b);
        for f in ["environment.memory", "environment.network", "team"] {
            assert!(fields.contains(&f), "missing {f}: {b:?}");
        }
    }

    #[test]
    fn unconfirmed_warns_only() {
        let mut p = ready();
        p.meta.unconfirmed = vec!["environment.network".into()];
        let issues = run(&p, true, true);
        assert!(blocks(&issues).is_empty());
        assert!(issues.iter().any(|i| i.field == "environment.network" && i.level == Level::Warn));
    }

    #[test]
    fn blocks_come_first() {
        let mut p = ready();
        p.meta.unconfirmed = vec!["environment.network".into()];
        let issues = run_with(&p, false, true, false);
        assert_eq!(issues[0].level, Level::Block);
        assert!(issues.len() > 1 && issues[1..].iter().all(|i| i.level == Level::Warn), "{issues:?}");
    }
}
