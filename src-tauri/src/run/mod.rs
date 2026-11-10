//! 작업 실행 (기획서 4장 5~7단계, 6장).
//!
//! 계획의 작업 하나를 그 작업의 컨테이너에서 Claude로 실행한다.
//! 1. 프로젝트 사본을 /workspace에 넣고, 컨테이너 안에 git 기준점(base)을 만든다 (호스트 프로젝트에는 git을 쓰지 않는다)
//! 2. 역할에 맞는 지식 문서를 /home/agent에 넣는다 (규칙 → CLAUDE.md, 절차 → skills, 참고 → docs)
//! 3. `claude -p`를 실행하고 출력을 실시간 이벤트로 넘긴다
//! 4. 턴이 끝나면 컨테이너 안에서 커밋하고 base와의 차이를 돌려준다
//! 5. 사용자가 승인한 파일만 호스트 프로젝트에 반영한다

pub mod engine;
pub mod plan;
pub mod planner;
pub mod session;

use std::path::Path;

use serde::{Serialize, Serializer};

use crate::knowledge::{DocSummary, Mode, Store};
use plan::{Plan, PlanTask};

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Docker(#[from] crate::docker::DockerError),
    #[error(transparent)]
    Credential(#[from] crate::credentials::CredentialError),
    #[error(transparent)]
    Knowledge(#[from] crate::knowledge::KbError),
    #[error(transparent)]
    Settings(#[from] crate::settings::SettingsError),
}

impl Serialize for RunError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

/// 화면에 한 줄씩 보내는 실행 기록
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunEvent {
    pub task: String,
    /// info / text / tool / result / error
    pub kind: &'static str,
    pub text: String,
}

/// 역할이 받을 문서인가 (역할이 비어 있으면 모두가 받는다)
pub fn doc_for_role(d: &DocSummary, role: &str) -> bool {
    d.problem.is_none() && (d.meta.roles.is_empty() || d.meta.roles.iter().any(|r| r == role))
}

/// /home/agent 아래에 둘 파일 (상대 경로, 내용)
pub fn agent_home_files(store: &Store, role: &str) -> Vec<(String, String)> {
    let docs: Vec<DocSummary> = store.list().into_iter().filter(|d| doc_for_role(d, role)).collect();
    let mut files = Vec::new();

    let mut claude_md = String::from(
        "# 작업 환경 (OrchestrationEditor가 만든 파일)\n\n\
         - 작업 폴더는 /workspace 이다. 프로젝트의 사본이며, 결과는 사람이 확인한 뒤 원본에 반영된다.\n\
         - git commit은 하지 않는다. 턴이 끝나면 앱이 커밋한다.\n\
         - 참고 자료는 /home/agent/docs/ 에 있다. 필요하면 `rg 검색어 /home/agent/docs` 로 찾아 읽는다.\n\
         - 다른 에이전트와 직접 대화할 수 없다. 범위 밖 요청은 마지막 보고에 적는다.\n",
    );
    let always: Vec<&DocSummary> = docs.iter().filter(|d| d.meta.mode == Mode::Always).collect();
    if !always.is_empty() {
        claude_md.push_str("\n# 항상 지킬 규칙\n");
        for d in always {
            if let Ok(doc) = store.get(d.scope, &d.id) {
                claude_md.push_str(&format!("\n## {}\n\n{}\n", doc.meta.title, demote_headings(&doc.body)));
            }
        }
    }
    files.push((".claude/CLAUDE.md".to_string(), claude_md));

    for d in docs.iter().filter(|d| d.meta.mode == Mode::Skill) {
        if let Ok(doc) = store.get(d.scope, &d.id) {
            let name = skill_name(&d.id);
            let description = if doc.meta.description.is_empty() { doc.meta.title.clone() } else { doc.meta.description.clone() };
            files.push((
                format!(".claude/skills/{name}/SKILL.md"),
                format!("---\nname: {name}\ndescription: {}\n---\n\n# {}\n\n{}\n", yaml_line(&description), doc.meta.title, doc.body),
            ));
        }
    }
    for d in docs.iter().filter(|d| d.meta.mode == Mode::Reference) {
        if let Ok(doc) = store.get(d.scope, &d.id) {
            files.push((format!("docs/{}.md", d.id), format!("# {}\n\n{}\n", doc.meta.title, doc.body)));
        }
    }
    files
}

/// 문서 본문의 제목을 한 단계씩 낮춘다 (CLAUDE.md 안에서 문서 제목이 ##가 되도록)
fn demote_headings(body: &str) -> String {
    let mut in_code = false;
    body.lines()
        .map(|l| {
            if l.trim_start().starts_with("```") {
                in_code = !in_code;
            }
            if !in_code && l.starts_with('#') { format!("##{l}") } else { l.to_string() }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// skill 이름: 영문 소문자·숫자·-만 (Claude Code 규칙). 한글 id는 해시로 바꾼다.
fn skill_name(id: &str) -> String {
    let ascii: String = id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect::<String>().to_ascii_lowercase();
    if ascii.len() >= 3 && ascii.len() == id.len() {
        ascii
    } else {
        let h = id.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        format!("doc-{:08x}", h as u32)
    }
}

fn yaml_line(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " "))
}

/// 에이전트에게 줄 작업 지시
pub fn task_prompt(plan: &Plan, task: &PlanTask) -> String {
    let list = |items: &[String]| items.iter().map(|i| format!("- {i}")).collect::<Vec<_>>().join("\n");
    let mut p = format!(
        "당신은 '{role}' 역할입니다.\n\n\
         # 전체 목표\n{goal}\n\n\
         # 이번 작업: {id} {title}\n{brief}\n\n\
         # 고칠 수 있는 경로\n{owns}\n\
         이 경로 밖의 파일은 고치지 마세요. 꼭 필요하면 고치지 말고 마지막 보고에 '범위 밖 요청'으로 적으세요.\n\n\
         # 완료 조건\n{done}\n",
        role = task.role,
        goal = plan.goal,
        id = task.id,
        title = task.title,
        brief = task.brief,
        owns = if task.owns.is_empty() { "- (지정 없음)".to_string() } else { list(&task.owns) },
        done = list(&task.done),
    );
    if !task.deps.is_empty() {
        p.push_str(&format!("\n# 선행 작업\n{} — 반영된 결과가 이미 /workspace에 있습니다.\n", task.deps.join(", ")));
    }
    if !plan.assumptions.is_empty() {
        p.push_str(&format!("\n# 계획의 가정\n{}\n", list(&plan.assumptions)));
    }
    p.push_str(
        "\n# 마칠 때\n\
         완료 조건마다 '충족/미충족'과 근거(실행한 명령과 결과 요약)를 한국어로 보고하세요. \
         git commit은 하지 마세요. 분석 대상 바이너리는 실행하지 마세요.\n",
    );
    p
}

/// stream-json 한 줄에 세션 ID가 있으면 꺼낸다 (system init, result 줄에 들어 있다).
pub fn session_id_of(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    v.get("session_id").and_then(|s| s.as_str()).map(String::from)
}

/// Claude가 사용량 한도(구독 한도, Agent SDK 크레딧 소진, 요청 속도 제한)에 걸려 끝났는지 본다.
/// 걸렸으면 화면에 보여 줄 한 줄(리셋 시각 등 Claude가 준 문장)을 돌려준다.
///
/// 한도로 멈춘 것은 실패가 아니다 (기획서 10장). 팀 루프는 이 경우 바로 멈추고,
/// 사람이 한도가 풀린 뒤 "이어서 하기"로 같은 팀·같은 세션을 이어 간다.
pub fn usage_limit(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let hit = lower.contains("usage limit")
        || lower.contains("limit reached")
        || lower.contains("hit your")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("credit balance")
        || lower.contains("out of credits")
        || lower.contains("quota")
        || (lower.contains("limit") && lower.contains("reset"));
    if !hit {
        return None;
    }
    // "Claude AI usage limit reached|1736000000" 형태면 뒤의 숫자(리셋 시각)는 떼고 보여 준다
    let line = text.lines().map(str::trim).find(|l| l.to_lowercase().contains("limit") || l.to_lowercase().contains("credit")).unwrap_or(text.trim());
    let line = line.split('|').next().unwrap_or(line).trim();
    Some(line.chars().take(200).collect())
}

/// `--resume`으로 넘긴 세션을 Claude가 찾지 못했는지 (세션 볼륨이 지워진 경우 등)
pub fn resume_missing(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("no conversation found") || (lower.contains("session") && lower.contains("not found"))
}

#[cfg(test)]
mod limit_tests {
    use super::*;

    #[test]
    fn detects_usage_limits() {
        assert_eq!(usage_limit("Claude AI usage limit reached|1736000000").as_deref(), Some("Claude AI usage limit reached"));
        assert!(usage_limit("You've hit your session limit · resets 3pm (Asia/Seoul)").is_some());
        assert!(usage_limit("Credit balance is too low").is_some());
        assert!(usage_limit("API Error: 429 rate_limit_error").is_some());
        assert!(usage_limit("cargo test 통과, 12개").is_none());
        assert!(usage_limit("").is_none());
    }

    #[test]
    fn detects_missing_session() {
        assert!(resume_missing("No conversation found with session ID: abc"));
        assert!(!resume_missing("ok"));
    }
}

/// `claude --output-format stream-json` 한 줄을 화면용 기록으로 바꾼다.
pub fn parse_stream_line(task: &str, line: &str) -> Vec<RunEvent> {
    let ev = |kind: &'static str, text: String| RunEvent { task: task.to_string(), kind, text };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return if line.trim().is_empty() { vec![] } else { vec![ev("info", line.to_string())] };
    };
    match v.get("type").and_then(|t| t.as_str()) {
        Some("system") if v.get("subtype").and_then(|s| s.as_str()) == Some("init") => {
            let model = v.get("model").and_then(|m| m.as_str()).unwrap_or("?");
            vec![ev("info", format!("세션 시작 (모델 {model})"))]
        }
        Some("assistant") => {
            let content = v.pointer("/message/content").and_then(|c| c.as_array()).cloned().unwrap_or_default();
            content
                .iter()
                .filter_map(|c| match c.get("type").and_then(|t| t.as_str()) {
                    Some("text") => c.get("text").and_then(|t| t.as_str()).map(|t| ev("text", t.trim().to_string())),
                    Some("tool_use") => Some(ev("tool", describe_tool(c))),
                    _ => None,
                })
                .filter(|e| !e.text.is_empty())
                .collect()
        }
        Some("result") => {
            let is_error = v.get("is_error").and_then(|b| b.as_bool()).unwrap_or(false);
            let text = v.get("result").and_then(|r| r.as_str()).unwrap_or("").to_string();
            let secs = v.get("duration_ms").and_then(|d| d.as_f64()).unwrap_or(0.0) / 1000.0;
            let mut out = vec![ev(if is_error { "error" } else { "result" }, text)];
            out.push(ev("info", format!("턴 종료 · {secs:.0}초")));
            out
        }
        _ => vec![],
    }
}

fn describe_tool(c: &serde_json::Value) -> String {
    let name = c.get("name").and_then(|n| n.as_str()).unwrap_or("?");
    let input = c.get("input").cloned().unwrap_or_default();
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    match name {
        "Bash" => format!("$ {}", s("command")),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => format!("{name} {}", s("file_path").trim_start_matches("/workspace/")),
        "Glob" | "Grep" => format!("{name} {}", s("pattern")),
        "TodoWrite" => "할 일 목록 갱신".to_string(),
        other => other.to_string(),
    }
}

/// 변경 파일 하나와 반영 가능 여부
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChangedFile {
    /// A(추가) M(수정) D(삭제)
    pub status: String,
    pub path: String,
    /// 작업의 소유 경로 안인지
    pub owned: bool,
    /// 보호 경로(예: .orchestration/**)인지 — 반영할 수 없음
    pub protected: bool,
}

/// `git diff --name-status` 출력 → 변경 목록. 이름 바꾸기(R)는 삭제 + 추가로 나눈다.
pub fn parse_name_status(text: &str, task: &PlanTask, protected: &[String]) -> Vec<ChangedFile> {
    let mut out = Vec::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let (status, paths): (&str, Vec<&str>) = match parts.as_slice() {
            [s, p] => (s, vec![p]),
            [s, old, new] if s.starts_with('R') || s.starts_with('C') => {
                if s.starts_with('R') {
                    out.push(changed("D", old, task, protected));
                }
                ("A", vec![new])
            }
            _ => continue,
        };
        let st = &status[..1];
        let st = if st == "T" { "M" } else { st };
        for p in paths {
            out.push(changed(st, p, task, protected));
        }
    }
    out
}

fn changed(status: &str, path: &str, task: &PlanTask, protected: &[String]) -> ChangedFile {
    ChangedFile {
        status: status.to_string(),
        path: path.to_string(),
        owned: plan::owned_by(task, path),
        protected: protected.iter().any(|p| plan::glob_match(p, path)),
    }
}

/// 호스트 경로가 프로젝트 폴더 안인지 확인하고 돌려준다 (`..` 등으로 빠져나가지 못하게).
pub fn host_path(project_dir: &Path, rel: &str) -> Result<std::path::PathBuf, RunError> {
    let bad = rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.split('/').any(|seg| seg == ".." || seg == "." || seg.is_empty());
    if bad {
        return Err(RunError::Invalid(format!("반영할 수 없는 경로입니다: {rel}")));
    }
    Ok(project_dir.join(rel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::{DocMeta, Scope};

    fn task() -> PlanTask {
        PlanTask {
            id: "T3".into(),
            title: "로더".into(),
            role: "developer".into(),
            owns: vec!["crates/dc-loader/**".into()],
            deps: vec!["T1".into()],
            brief: "goblin으로 읽기".into(),
            done: vec!["cargo test 통과".into()],
        }
    }

    #[test]
    fn prompt_contains_scope_and_done() {
        let plan = Plan { goal: "디컴파일러".into(), assumptions: vec!["x86-64만".into()], tasks: vec![task()], ..Default::default() };
        let p = task_prompt(&plan, &plan.tasks[0]);
        for needle in ["'developer' 역할", "T3 로더", "- crates/dc-loader/**", "- cargo test 통과", "T1", "x86-64만", "git commit은 하지 마세요"] {
            assert!(p.contains(needle), "missing {needle}");
        }
    }

    #[test]
    fn home_files_follow_modes_and_roles() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(&d.path().join("p"), &d.path().join("a"));
        let save = |title: &str, mode: Mode, roles: &[&str], body: &str| {
            store
                .save(Scope::Team, None, DocMeta { title: title.into(), mode, roles: roles.iter().map(|r| r.to_string()).collect(), ..Default::default() }, body)
                .unwrap()
        };
        save("코딩 규칙", Mode::Always, &[], "# 입력\n- 패닉 금지");
        save("리뷰 전용", Mode::Always, &["reviewer"], "리뷰어만");
        save("add-sample", Mode::Skill, &["developer"], "절차");
        save("호출 규약", Mode::Reference, &[], "표");
        let files = agent_home_files(&store, "developer");
        let get = |p: &str| files.iter().find(|(path, _)| path == p).map(|(_, c)| c.clone());
        let claude = get(".claude/CLAUDE.md").unwrap();
        assert!(claude.contains("## 코딩 규칙") && claude.contains("### 입력") && claude.contains("패닉 금지"));
        assert!(!claude.contains("리뷰어만"), "다른 역할 문서는 빠져야 함");
        let skill = get(".claude/skills/add-sample/SKILL.md").unwrap();
        assert!(skill.starts_with("---\nname: add-sample\ndescription: \"add-sample\"\n---"));
        assert!(get("docs/호출-규약.md").unwrap().contains("표"));
    }

    #[test]
    fn skill_names_are_ascii() {
        assert_eq!(skill_name("add-test-sample"), "add-test-sample");
        assert!(skill_name("테스트-샘플").starts_with("doc-"));
    }

    #[test]
    fn stream_json_lines() {
        let a = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"시작합니다"},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}},{"type":"tool_use","name":"Edit","input":{"file_path":"/workspace/src/lib.rs"}}]}}"#;
        let ev = parse_stream_line("t1", a);
        assert_eq!(ev.iter().map(|e| (e.kind, e.text.as_str())).collect::<Vec<_>>(), vec![("text", "시작합니다"), ("tool", "$ cargo test"), ("tool", "Edit src/lib.rs")]);
        let r = parse_stream_line("t1", r#"{"type":"result","subtype":"success","is_error":false,"result":"끝","duration_ms":61000}"#);
        assert_eq!(r[0].kind, "result");
        assert!(r[1].text.contains("61초"));
        assert_eq!(parse_stream_line("t1", "plain")[0].kind, "info");
        assert!(parse_stream_line("t1", r#"{"type":"user"}"#).is_empty());
    }

    #[test]
    fn name_status_classification() {
        let text = "A\tcrates/dc-loader/src/lib.rs\nM\tCargo.toml\nD\t.orchestration/docs/x.md\nR100\tcrates/dc-loader/a.rs\tcrates/dc-loader/b.rs\n";
        let files = parse_name_status(text, &task(), &[".orchestration/**".into()]);
        let view: Vec<_> = files.iter().map(|f| (f.status.as_str(), f.path.as_str(), f.owned, f.protected)).collect();
        assert_eq!(
            view,
            vec![
                ("A", "crates/dc-loader/src/lib.rs", true, false),
                ("M", "Cargo.toml", false, false),
                ("D", ".orchestration/docs/x.md", false, true),
                ("D", "crates/dc-loader/a.rs", true, false),
                ("A", "crates/dc-loader/b.rs", true, false),
            ]
        );
    }

    #[test]
    fn host_path_rejects_escape() {
        let base = Path::new("D:/p");
        assert!(host_path(base, "src/lib.rs").is_ok());
        for bad in ["../x", "/etc/passwd", "a/../../b", "C:/x", "a\\b", "", "a//b"] {
            assert!(host_path(base, bad).is_err(), "{bad}");
        }
    }
}
