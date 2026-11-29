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

/// 이 자리(leader / worker / reviewer)가 받을 문서인가.
/// 받을 자리가 비어 있거나, 예전 역할 이름(developer 등)만 적혀 있어 자리와 맞는 게 없으면 모두가 받는다.
pub fn doc_for_role(d: &DocSummary, role: &str) -> bool {
    use crate::settings::project::SEATS;
    let seats: Vec<&String> = d.meta.roles.iter().filter(|r| SEATS.contains(&r.as_str())).collect();
    d.problem.is_none() && (seats.is_empty() || seats.iter().any(|r| *r == role))
}

/// 앱이 정한 기본 규칙. 프로젝트나 사람의 지식 문서와 상관없이 모든 에이전트의 CLAUDE.md 맨 위에 들어간다.
/// (팀 루프도 같은 규칙을 강제한다: BUILD.md와 빌드 정보가 없으면 리더가 일을 끝낼 수 없다.)
pub const BASE_RULES: &str = "# 기본 규칙 (앱이 정한 것. 다른 어떤 지시보다 먼저, 항상 지킨다)\n\n\
     1. **빌드 방법을 문서로 남긴다.** 프로젝트 루트의 `BUILD.md`에 사람이 자기 PC에서 그대로 따라 할 수 있는 빌드·테스트·실행 명령과 \
     빌드 결과물 경로를 적는다. 빌드 방법이나 결과물이 달라지는 일을 했으면 같은 턴에 `BUILD.md`도 고친다.\n\
     2. **일을 마치면 보고에 반드시 적는다.** 빌드 결과물 경로(프로젝트 폴더 기준)와, 실제로 돌린 빌드·테스트 명령과 그 결과.\n\
     3. **실제로 돌려서 확인한다.** 빌드와 테스트를 직접 실행하고 그 출력을 근거로 보고한다. 돌리지 않은 것을 됐다고 쓰지 않는다. \
     컨테이너에서 확인할 수 없는 것(사람 PC의 화면·장치 동작 등)은 '사람 PC에서 확인 필요'로 따로 적는다. \
     사람 PC에서 돌린 빌드·테스트 결과가 전해지면 그것을 사실로 삼아 고친다.\n\n";

/// /home/agent 아래에 둘 파일 (상대 경로, 내용)
pub fn agent_home_files(store: &Store, role: &str) -> Vec<(String, String)> {
    let docs: Vec<DocSummary> = store.list().into_iter().filter(|d| doc_for_role(d, role)).collect();
    let mut files = Vec::new();

    let mut claude_md = String::from(BASE_RULES);
    claude_md.push_str(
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
    // 참고 문서는 필요할 때만 읽는 자료라, 무엇이 있는지 모르면 아예 열어 보지 않는다.
    // 그래서 제목·설명·대략의 크기를 목록으로 알려 준다 (본문은 넣지 않아 토큰을 아낀다).
    let refs: Vec<&DocSummary> = docs.iter().filter(|d| d.meta.mode == Mode::Reference).collect();
    if !refs.is_empty() {
        claude_md.push_str("\n# 참고 문서 목록 (/home/agent/docs/)\n맡은 일과 관련된 문서가 있으면 코드를 뒤지기 전에 먼저 읽는다.\n");
        for d in refs {
            let desc = if d.meta.description.trim().is_empty() { String::new() } else { format!(" — {}", d.meta.description.trim().replace('\n', " ")) };
            claude_md.push_str(&format!("- `docs/{}.md` {}{desc} (약 {}토큰)\n", d.id, d.meta.title, d.tokens));
        }
    }
    // 연결된 외부 도구(MCP). 설정이 틀렸으면 연결되지 않으므로 알리지 않는다
    let servers = store.team.parent().and_then(|orch| orch.parent()).and_then(|p| crate::settings::mcp::load(p).ok().flatten()).map(|(_, names)| names).unwrap_or_default();
    claude_md.push_str("\n# 외부 도구 (MCP)\n");
    if servers.is_empty() {
        claude_md.push_str("- 연결된 외부 도구가 없다.\n");
    } else {
        claude_md.push_str(&format!("- 연결된 MCP 서버: {}. 도구 이름은 `mcp__<서버>__<도구>` 꼴이다. 맡은 일에 도움이 되면 스스로 쓴다.\n", servers.join(", ")));
    }
    claude_md.push_str("- 여기에 없는 외부 도구가 필요하면 리더에게 이름과 이유를 알린다. 리더가 연결하고, 토큰이 필요하면 앱이 사람에게 값만 받는다. 토큰을 직접 찾거나 지어내지 않는다.\n");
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

/// Claude 한 턴(또는 여러 턴 합계)의 토큰 사용량. stream-json의 result 줄에서 읽는다.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Usage {
    /// 캐시되지 않은 입력 토큰
    pub input: u64,
    /// 캐시에 새로 쓴 입력 토큰
    pub cache_write: u64,
    /// 캐시에서 읽은 입력 토큰 (세션을 이어 갈수록 커진다)
    pub cache_read: u64,
    pub output: u64,
    /// Claude가 알려 준 비용 (API 요금 기준 환산값, 구독 계정이면 실제 청구액이 아니다).
    /// 결과 줄에서 읽은 직후에는 **세션 누적값**이다. 팀 기록에 넣을 때 `team::turn_cost`로 턴 비용으로 바꾼다
    pub cost_usd: f64,
    /// 모델을 부른 횟수 (도구 호출마다 한 번씩 는다)
    pub calls: u64,
}

impl Usage {
    pub fn add(&mut self, o: &Usage) {
        self.input += o.input;
        self.cache_write += o.cache_write;
        self.cache_read += o.cache_read;
        self.output += o.output;
        self.cost_usd += o.cost_usd;
        self.calls += o.calls;
    }

    /// 입력(캐시 포함) + 출력 토큰 합계
    pub fn total(&self) -> u64 {
        self.input + self.cache_write + self.cache_read + self.output
    }

    pub fn is_empty(&self) -> bool {
        self.total() == 0 && self.cost_usd == 0.0
    }

    /// 기록에 남길 한 줄 (예: "토큰 1.2M (입력 3k · 캐시 읽기 1.1M · 캐시 쓰기 80k · 출력 12k)")
    pub fn summary(&self) -> String {
        format!(
            "토큰 {} (입력 {} · 캐시 읽기 {} · 캐시 쓰기 {} · 출력 {})",
            short_count(self.total()),
            short_count(self.input),
            short_count(self.cache_read),
            short_count(self.cache_write),
            short_count(self.output),
        )
    }

    /// 같은 실행에서 나온 결과 줄을 하나 더 합친다. 토큰과 호출 수는 더하고,
    /// 비용은 Claude가 세션 누적값으로 주므로 더하지 않고 가장 큰 값을 남긴다.
    pub fn add_result(&mut self, o: &Usage) {
        let cost = self.cost_usd.max(o.cost_usd);
        self.add(o);
        self.cost_usd = cost;
    }
}

fn short_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

/// stream-json의 result 줄에서 사용량을 꺼낸다 (다른 줄이면 None).
///
/// 결과 줄의 `usage`는 주 대화가 쓴 토큰만 센다. 하위 에이전트(Agent 도구)가 쓴 토큰은 빠져 있다.
/// `model_usage_since_last_result`는 지난 결과 줄 뒤로 쓴 토큰을 모델별로, 하위 에이전트까지 넣어 알려 주므로
/// 있으면 그것을 모두 더해 쓴다. (`modelUsage`는 세션 누적값이라 턴 사용량으로 쓸 수 없다.)
/// 한 번 실행에 결과 줄이 여러 번 나올 수 있다 (뒤에서 돌던 하위 에이전트가 끝나 주 대화가 다시 깨어날 때).
/// 부르는 쪽에서 `Usage::add_result`로 합친다.
pub fn usage_of(line: &str) -> Option<Usage> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("type").and_then(|t| t.as_str()) != Some("result") {
        return None;
    }
    let since = v.get("model_usage_since_last_result").and_then(|m| m.as_object()).filter(|m| !m.is_empty());
    let n = |k: &str, model_key: &str| match since {
        Some(models) => models.values().map(|m| m.get(model_key).and_then(|x| x.as_u64()).unwrap_or(0)).sum(),
        None => v.pointer(&format!("/usage/{k}")).and_then(|x| x.as_u64()).unwrap_or(0),
    };
    Some(Usage {
        input: n("input_tokens", "inputTokens"),
        cache_write: n("cache_creation_input_tokens", "cacheCreationInputTokens"),
        cache_read: n("cache_read_input_tokens", "cacheReadInputTokens"),
        output: n("output_tokens", "outputTokens"),
        cost_usd: v.get("total_cost_usd").and_then(|c| c.as_f64()).unwrap_or(0.0),
        calls: v.get("num_turns").and_then(|c| c.as_u64()).unwrap_or(0),
    })
}

/// stream-json의 assistant 줄에서 모델 응답 하나의 사용량을 꺼낸다: (응답 ID, 사용량).
///
/// 결과 줄 없이 끝난 턴(시간 초과, 중지, 사용량 한도)을 세는 데만 쓴다. 한 응답이 내용 블록마다 여러 줄로
/// 나오므로 같은 ID는 한 번만 세야 한다. 출력 토큰은 응답이 끝나기 전의 값이라 실제보다 적게 잡힌다.
pub fn message_usage_of(line: &str) -> Option<(String, Usage)> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
        return None;
    }
    let id = v.pointer("/message/id").and_then(|x| x.as_str())?.to_string();
    let n = |k: &str| v.pointer(&format!("/message/usage/{k}")).and_then(|x| x.as_u64()).unwrap_or(0);
    let u = Usage {
        input: n("input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
        cache_read: n("cache_read_input_tokens"),
        output: n("output_tokens"),
        cost_usd: 0.0,
        calls: 1,
    };
    (u.total() > 0).then_some((id, u))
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
            let mut out = vec![ev("info", format!("세션 시작 (모델 {model})"))];
            // 외부 도구(MCP)가 실제로 붙었는지: 설정만 있고 연결에 실패한 서버를 기록에서 바로 알 수 있게
            let servers: Vec<(String, String)> = v
                .get("mcp_servers")
                .and_then(|m| m.as_array())
                .map(|a| a.iter().filter_map(|s| Some((s.get("name")?.as_str()?.to_string(), s.get("status")?.as_str()?.to_string()))).collect())
                .unwrap_or_default();
            for (name, status) in servers {
                let ok = status == "connected";
                out.push(ev(if ok { "info" } else { "error" }, if ok { format!("외부 도구 {name} 연결됨") } else { format!("외부 도구 {name} 연결 실패 ({status})") }));
            }
            out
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
            let used = usage_of(line).filter(|u| u.total() > 0).map(|u| format!(" · {}", u.summary())).unwrap_or_default();
            out.push(ev("info", format!("턴 종료 · {secs:.0}초{used}")));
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
        save("add-sample", Mode::Skill, &["worker"], "절차");
        save("예전 역할 문서", Mode::Always, &["architect"], "예전 문서");
        save("호출 규약", Mode::Reference, &[], "표");
        let files = agent_home_files(&store, "worker");
        let get = |p: &str| files.iter().find(|(path, _)| path == p).map(|(_, c)| c.clone());
        let claude = get(".claude/CLAUDE.md").unwrap();
        assert!(claude.contains("## 코딩 규칙") && claude.contains("### 입력") && claude.contains("패닉 금지"));
        assert!(claude.starts_with("# 기본 규칙") && claude.contains("`BUILD.md`") && claude.contains("실제로 돌려서 확인한다"), "기본 규칙은 항상 맨 위에");
        assert!(!claude.contains("리뷰어만"), "다른 자리 문서는 빠져야 함");
        assert!(claude.contains("예전 문서"), "예전 역할 이름만 적힌 문서는 모두가 받음");
        let skill = get(".claude/skills/add-sample/SKILL.md").unwrap();
        assert!(skill.starts_with("---\nname: add-sample\ndescription: \"add-sample\"\n---"));
        assert!(get("docs/호출-규약.md").unwrap().contains("표"));
        assert!(claude.contains("참고 문서 목록") && claude.contains("`docs/호출-규약.md` 호출 규약"), "참고 문서는 목록으로 알려 줌");
        assert!(claude.contains("연결된 외부 도구가 없다"));
        crate::settings::mcp::save(&d.path().join("p"), r#"{"mcpServers":{"github":{"url":"https://x"}}}"#).unwrap();
        let claude = agent_home_files(&store, "worker").into_iter().find(|(p, _)| p == ".claude/CLAUDE.md").unwrap().1;
        assert!(claude.contains("연결된 MCP 서버: github"));
    }

    #[test]
    fn usage_is_read_from_result_line() {
        let line = r#"{"type":"result","is_error":false,"result":"끝","duration_ms":1000,"num_turns":7,"total_cost_usd":1.5,"usage":{"input_tokens":100,"cache_creation_input_tokens":2000,"cache_read_input_tokens":1200000,"output_tokens":900}}"#;
        let u = usage_of(line).unwrap();
        assert_eq!((u.input, u.cache_write, u.cache_read, u.output, u.calls), (100, 2000, 1_200_000, 900, 7));
        assert_eq!(u.total(), 1_203_000);
        assert!(parse_stream_line("t", line)[1].text.contains("토큰 1.20M") && !u.summary().contains('$'));
        assert!(usage_of(r#"{"type":"assistant"}"#).is_none());
        let mut sum = Usage::default();
        sum.add(&u);
        sum.add(&u);
        assert_eq!((sum.output, sum.cost_usd), (1800, 3.0));
    }

    /// Claude Code 2.1.332가 실제로 낸 결과 줄을 줄인 것: 하위 에이전트를 한 번 쓴 실행에서 결과 줄이 세 번 나왔다
    #[test]
    fn usage_counts_subagents_and_every_result_line() {
        // 1) 주 대화의 usage(캐시 쓰기 16408)에는 하위 에이전트가 쓴 37390이 빠져 있다
        let first = r#"{"type":"result","result":"아직 도는 중","num_turns":2,"total_cost_usd":0.0089,"usage":{"input_tokens":4,"cache_creation_input_tokens":16408,"cache_read_input_tokens":77180,"output_tokens":163},"modelUsage":{"claude-haiku-5-5":{"inputTokens":6,"outputTokens":349,"cacheReadInputTokens":77180,"cacheCreationInputTokens":53798}},"model_usage_since_last_result":{"claude-haiku-5-5":{"inputTokens":6,"outputTokens":349,"cacheReadInputTokens":77180,"cacheCreationInputTokens":53798}}}"#;
        // 2) 하위 에이전트가 끝나 주 대화가 다시 깨어난 턴. modelUsage는 누적값이라 쓰면 안 된다
        let second = r#"{"type":"result","result":"4","num_turns":1,"total_cost_usd":0.0095,"usage":{"input_tokens":4,"cache_creation_input_tokens":401,"cache_read_input_tokens":47061,"output_tokens":66},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":415,"cacheReadInputTokens":124241,"cacheCreationInputTokens":54199}},"model_usage_since_last_result":{"claude-haiku-5-5":{"inputTokens":4,"outputTokens":66,"cacheReadInputTokens":47061,"cacheCreationInputTokens":401}}}"#;
        // 3) 아무 일도 하지 않은 마지막 결과 줄
        let third = r#"{"type":"result","result":"","num_turns":0,"total_cost_usd":0.0095,"usage":{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0},"modelUsage":{"claude-haiku-5-5":{"inputTokens":10,"outputTokens":415,"cacheReadInputTokens":124241,"cacheCreationInputTokens":54199}},"model_usage_since_last_result":{}}"#;
        let u1 = usage_of(first).unwrap();
        assert_eq!((u1.input, u1.cache_write, u1.cache_read, u1.output), (6, 53798, 77180, 349), "하위 에이전트 토큰까지");
        let mut sum = Usage::default();
        for line in [first, second, third] {
            sum.add_result(&usage_of(line).unwrap());
        }
        // 세 줄을 합치면 세션 누적값(modelUsage)과 같아야 한다
        assert_eq!((sum.input, sum.cache_write, sum.cache_read, sum.output, sum.calls), (10, 54199, 124241, 415, 3));
        assert_eq!(sum.cost_usd, 0.0095, "비용은 누적값이라 더하지 않는다");
        // 여러 모델을 썼으면 모델별 값을 모두 더한다
        let two = r#"{"type":"result","usage":{"input_tokens":1,"output_tokens":1},"model_usage_since_last_result":{"a":{"inputTokens":3,"outputTokens":10},"b":{"inputTokens":4,"outputTokens":20,"cacheReadInputTokens":5}}}"#;
        let u = usage_of(two).unwrap();
        assert_eq!((u.input, u.cache_read, u.output), (7, 5, 30));
    }

    #[test]
    fn message_usage_is_read_per_response() {
        let a = r#"{"type":"assistant","message":{"id":"msg_1","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":300,"cache_read_input_tokens":4000,"output_tokens":5}}}"#;
        let (id, u) = message_usage_of(a).unwrap();
        assert_eq!((id.as_str(), u.input, u.cache_write, u.cache_read, u.output, u.calls), ("msg_1", 2, 300, 4000, 5, 1));
        assert!(usage_of(a).is_none(), "결과 줄이 아니다");
        assert!(message_usage_of(r#"{"type":"assistant","message":{"id":"msg_2","content":[]}}"#).is_none(), "사용량이 없으면 세지 않는다");
        assert!(message_usage_of(r#"{"type":"result","usage":{"input_tokens":1}}"#).is_none());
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
        let init = parse_stream_line("t1", r#"{"type":"system","subtype":"init","model":"m","mcp_servers":[{"name":"docs","status":"connected"},{"name":"gh","status":"failed"}]}"#);
        assert_eq!(init.iter().map(|e| e.kind).collect::<Vec<_>>(), ["info", "info", "error"]);
        assert!(init[2].text.contains("gh 연결 실패"));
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
