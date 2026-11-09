//! 실행 전 점검 (기획서 20.4). 막힘(block)이 하나라도 있으면 실행하지 않는다.

use std::collections::HashSet;

use serde::Serialize;

use super::project::{ALWAYS_PROTECTED, ProjectSettings, parse_memory};
use crate::credentials::Provider;
use crate::docker::ImagePolicy;
use crate::docker::spec::validate_image;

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
    // 이미지를 비워 두면 앱 기본 개발 이미지를 쓴다 (아래 warn). 적었다면 digest로 고정해야 한다.
    let image = p.environment.image.trim();
    if !image.is_empty()
        && let Err(e) = validate_image(image, &ImagePolicy { require_digest: true })
    {
        block("environment.image", e.to_string().trim_start_matches("정책 위반: ").to_string());
    }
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

    if p.roles.is_empty() {
        block("roles", "역할이 하나도 없습니다".into());
    }
    let mut seen = HashSet::new();
    for role in &p.roles {
        let name = role.name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            block("roles", format!("역할 이름이 올바르지 않습니다: {name:?} (영문·숫자·-·_)"));
        } else if !seen.insert(name.to_ascii_lowercase()) {
            block("roles", format!("역할 이름이 겹칩니다: {name}"));
        }
        if !SUPPORTED.contains(&role.provider) {
            block("roles", format!("{name}: {:?}는 아직 지원하지 않는 공급자입니다 (지금은 Claude만)", role.provider));
        } else if !ctx.saved_providers.contains(&role.provider) {
            block("app.credentials", format!("{name} 역할이 쓰는 {:?} 토큰이 저장되어 있지 않습니다", role.provider));
        }
    }

    let mut warn = |field: &str, message: String| out.push(Issue { level: Level::Warn, field: field.into(), message });
    for field in &p.meta.unconfirmed {
        warn(field, format!("자동으로 채운 값을 아직 확인하지 않았습니다: {}", label(field)));
    }
    if !p.roles.is_empty() && p.roles.iter().all(|r| r.can_write) {
        warn("roles", "쓰기 금지 역할(리뷰어)이 없습니다. 작업한 에이전트가 스스로 완료를 판단하게 됩니다".into());
    }
    if !p.policy.protected.iter().any(|x| x == ALWAYS_PROTECTED) {
        warn("policy.protected", format!("{ALWAYS_PROTECTED}가 보호 경로에 없습니다. 저장하면 자동으로 추가됩니다"));
    }
    if p.environment.image.trim().is_empty() {
        warn(
            "environment.image",
            "실행 환경 이미지를 비워 두었습니다. 언어가 정해지기 전에는 앱 기본 개발 이미지를 씁니다".into(),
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
        "environment.network" => "네트워크 허용 목록",
        "environment.memory" => "메모리",
        "environment.cpus" => "CPU",
        "roles" => "역할",
        "policy.protected" => "보호 경로",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::project::Role;

    const DIGEST: &str = "node:22@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn ready() -> ProjectSettings {
        let mut p = ProjectSettings::default();
        p.project.name = "shop".into();
        p.environment.image = DIGEST.into();
        p.environment.network = vec!["registry.npmjs.org".into()];
        p.roles = vec![
            Role { name: "dev".into(), ..Role::default() },
            Role { name: "reviewer".into(), can_write: false, ..Role::default() },
        ];
        p
    }

    fn run(p: &ProjectSettings, docker: bool, claude_token: bool) -> Vec<Issue> {
        let providers: HashSet<Provider> = if claude_token { [Provider::Claude].into() } else { HashSet::new() };
        check(&Context { project: p, docker_reachable: docker, saved_providers: &providers, credentials_inside_project: None })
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
    fn image_without_digest_blocks() {
        let mut p = ready();
        p.environment.image = "node:22".into();
        assert_eq!(blocks(&run(&p, true, true)), ["environment.image"]);
    }

    #[test]
    fn bad_values_block() {
        let mut p = ready();
        p.environment.memory = "lots".into();
        p.environment.network.push("https://evil.example/x".into());
        p.roles.push(Role { name: "dev".into(), ..Role::default() });
        p.roles.push(Role { name: "g".into(), provider: Provider::Gemini, ..Role::default() });
        let b = run(&p, true, true);
        let fields = blocks(&b);
        for f in ["environment.memory", "environment.network", "roles"] {
            assert!(fields.contains(&f), "missing {f}: {b:?}");
        }
        assert!(b.iter().any(|i| i.message.contains("겹칩니다")));
        assert!(b.iter().any(|i| i.message.contains("아직 지원하지 않는")));
    }

    #[test]
    fn unconfirmed_and_no_reviewer_warn_only() {
        let mut p = ready();
        p.meta.unconfirmed = vec!["environment.network".into()];
        p.roles[1].can_write = true;
        let issues = run(&p, true, true);
        assert!(blocks(&issues).is_empty());
        assert!(issues.iter().any(|i| i.field == "environment.network" && i.level == Level::Warn));
        assert!(issues.iter().any(|i| i.message.contains("리뷰어")));
    }

    #[test]
    fn new_project_without_image_is_not_blocked() {
        let mut p = ready();
        p.environment.image.clear();
        let issues = run(&p, true, true);
        assert!(blocks(&issues).is_empty(), "{issues:?}");
        assert!(issues.iter().any(|i| i.field == "environment.image" && i.level == Level::Warn));
    }

    #[test]
    fn blocks_come_first() {
        let mut p = ready();
        p.meta.unconfirmed = vec!["environment.network".into()];
        p.environment.image = "node".into();
        let issues = run(&p, true, true);
        assert_eq!(issues[0].level, Level::Block);
    }
}
