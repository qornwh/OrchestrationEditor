//! 팀 대화 규약: 리더·팀원에게 주는 지시문과, 그들의 응답에서 행동을 꺼내는 규칙.
//!
//! 에이전트끼리 직접 연결되지 않는다. 각자의 응답 끝에 붙은 JSON 블록을 앱이 읽어
//! 받는 사람의 다음 턴에 전해 준다 (우편함 방식, 기획서 5.2).

use serde::{Deserialize, Serialize};

/// 리더의 이름. 리더는 앱에 고정으로 늘 있는 역할이며 프로젝트 설정의 역할 목록과 상관없다.
pub const LEADER: &str = "리더";
/// 사람(사용자)을 대화에 표시할 이름
pub const USER: &str = "나";
/// 앱이 남기는 안내(충돌, 시간 제한 등)의 이름
pub const SYSTEM: &str = "앱";

/// 리더가 한 턴에 내리는 결정
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LeaderDecision {
    /// 팀에게 하는 말 (대화에 그대로 보인다)
    pub say: String,
    /// 이번 라운드에 맡길 일
    pub assign: Vec<Assignment>,
    /// 사람만 정할 수 있는 결정이 필요할 때의 질문
    pub ask_user: Option<String>,
    /// 목표를 이뤘다고 판단하면 true (리뷰 담당이 최종 확인한다)
    pub finish: bool,
    /// 팀이 스스로 갖추는 외부 도구와 절차 (앱이 대신 설정 파일에 적는다)
    pub setup: Setup,
    /// 사람 PC에서 실행할 빌드·테스트 명령과 결과물 경로. finish를 true로 할 때는 반드시 적는다
    pub build: Option<super::BuildInfo>,
}

/// 리더가 정한 준비물. 사람이 설정 화면에서 넣지 않아도 팀이 필요할 때 스스로 갖춘다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Setup {
    /// 붙일 MCP 서버
    pub mcp: Vec<McpRequest>,
    /// 만들 절차(스킬)
    pub skills: Vec<SkillDraft>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct McpRequest {
    pub name: String,
    /// Claude Code의 MCP 서버 설정 그대로 ({"command": …} 또는 {"type": "http", "url": …})
    pub config: serde_json::Value,
    /// 왜 필요한지 (사람에게 토큰을 물을 때 함께 보여 준다)
    pub why: String,
}

/// 팀이 쓴 절차 하나. 지식베이스의 '절차(skill)' 문서로 저장돼 다음 턴부터 팀 모두가 쓴다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SkillDraft {
    /// 영문 소문자·숫자·- (예: add-test-sample)
    pub name: String,
    /// 언제 쓰는 절차인지 한 줄
    pub description: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Assignment {
    /// 팀원 이름 (예: "로더 담당"). 처음 보는 이름이면 새 팀원을 투입한다
    pub member: String,
    /// 자리: "worker"(기본, 코드를 고침) 또는 "reviewer"(읽기 전용 검토). 새 팀원일 때만 쓰인다.
    /// 예전 역할 이름(developer 등)이 오면 작업자로 본다
    pub role: String,
    /// 구체적인 지시
    pub task: String,
}

/// 팀원 응답 끝의 JSON 블록 (선택)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MemberActions {
    /// 다른 팀원(또는 리더)에게 보내는 메시지
    pub messages: Vec<Outgoing>,
    /// 리뷰 담당의 최종 확인 결과 ("pass" 또는 "fail")
    pub verdict: Option<String>,
    /// 다시 쓸 절차를 스킬로 남긴다
    pub skills: Vec<SkillDraft>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Outgoing {
    pub to: String,
    pub text: String,
}

/// 응답 텍스트에서 마지막 ```json 블록을 꺼내고, 블록을 뺀 본문을 함께 돌려준다.
pub fn split_json(text: &str) -> (String, Option<&str>) {
    let Some(start) = text.rfind("```json") else {
        return (text.trim().to_string(), None);
    };
    let rest = &text[start + 7..];
    let Some(end) = rest.find("```") else {
        return (text.trim().to_string(), None);
    };
    let body = format!("{}{}", &text[..start], &rest[end + 3..]);
    (body.trim().to_string(), Some(rest[..end].trim()))
}

/// 리더 응답 → (대화에 보일 말, 결정). JSON을 못 읽으면 결정 없이 말만 돌려준다.
pub fn parse_leader(text: &str) -> (String, Option<LeaderDecision>) {
    let (body, json) = split_json(text);
    let decision = json.and_then(|j| serde_json::from_str::<LeaderDecision>(j).ok());
    let said = match &decision {
        Some(d) if !d.say.trim().is_empty() => d.say.trim().to_string(),
        _ => body,
    };
    (said, decision)
}

/// 팀원 응답 → (보고 본문, 행동)
pub fn parse_member(text: &str) -> (String, MemberActions) {
    let (body, json) = split_json(text);
    let actions = json.and_then(|j| serde_json::from_str::<MemberActions>(j).ok()).unwrap_or_default();
    (body, actions)
}

/// 리더에게 보여줄 팀 구성 한 줄씩
pub struct RosterLine<'a> {
    pub name: &'a str,
    pub role: &'a str,
    pub status: &'a str,
}

pub struct LeaderTurn<'a> {
    pub goal: &'a str,
    pub roster: &'a [RosterLine<'a>],
    /// 리더가 지난 턴 뒤로 받은 메시지 ("보낸 사람: 내용")
    pub inbox: &'a [String],
    /// 이번 라운드에 팀 작업 폴더에서 바뀐 파일
    pub changed: &'a [String],
    pub round: u32,
    pub max_rounds: u32,
    pub max_parallel: u32,
    /// 지금 일하는 중인 팀원 수 (리더 차례에도 다른 팀원은 계속 일한다)
    pub working: u32,
    /// 라운드를 다 쓴 뒤의 마무리 판단 턴인지 (새 일은 맡길 수 없고, 끝낼지만 정한다)
    pub wrap_up: bool,
    /// 첫 턴이면 규칙 전체를, 이어지는 턴이면 새 소식만 준다 (세션이 이어지므로)
    pub first: bool,
    /// 프로젝트 메모리의 팀 노트 (/team/notes.md). 첫 턴에 붙인다
    pub notes: &'a str,
}

/// 사람 PC의 운영체제 이름 (팀은 Linux 컨테이너에서 일하지만 결과물은 사람 PC에서 빌드·실행된다)
pub fn host_os() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        _ => "Linux",
    }
}

/// 프로젝트 메모리 규칙 (리더·팀원 공통 앞부분)
const MEMORY_RULES: &str = "# 프로젝트 메모리 (/team, 팀 전체가 함께 보고 실행이 끝나도 남는다)\n\
     - /team/notes.md: 이 프로젝트에서 팀이 알아낸 사실 모음. 지난 실행에서 적은 것도 남아 있다.\n\
     - /team/cache/: 기준 빌드·기준 출력·비교 스크립트처럼 다시 만들기 비싼 산출물을 두는 공유 폴더.\n\
     - /team/inbox/: 사람이 말에 붙인 이미지·파일이 들어오는 폴더. 메시지에 경로가 적혀 있으면 Read 도구로 열어 본다 (이미지도 된다).\n\
     - /tmp와 /home은 컨테이너마다 따로라 다른 팀원이 볼 수 없다. 함께 쓸 것은 /team에 둔다.\n\
     - 노트에 토큰·비밀번호 같은 비밀값은 적지 않는다.\n";

/// 지금 노트를 프롬프트에 붙이는 부분
fn notes_block(notes: &str) -> String {
    let notes = notes.trim();
    if notes.is_empty() {
        "\n# 지금 노트 (/team/notes.md)\n(아직 비어 있음)\n".to_string()
    } else {
        format!("\n# 지금 노트 (/team/notes.md)\n{notes}\n")
    }
}

/// 자리를 사람이 읽는 이름으로. 예전 실행의 역할 이름(developer 등)은 그대로 둔다
pub fn seat_label(seat: &str) -> &str {
    match seat {
        "worker" => "작업자",
        "reviewer" => "리뷰 담당 · 읽기 전용",
        "leader" => "리더",
        other => other,
    }
}

/// 리더 지시문. 리더는 고정 역할: 직접 코드를 고치지 않고 팀을 이끈다.
pub fn leader_prompt(t: &LeaderTurn) -> String {
    let mut p = String::new();
    if t.first {
        p.push_str(&format!(
            "당신은 이 개발 팀의 **리더**입니다. 리더는 항상 있는 고정 역할입니다.\n\
             직접 파일을 고치지 않습니다. 상황을 보고 팀원에게 일을 맡기고, 팀원끼리의 대화를 이끌고, 목표를 이뤘는지 판단합니다.\n\n\
             # 목표\n{goal}\n\n\
             # 팀 구성 (자리는 셋으로 고정)\n\
             - 리더(당신): 읽기 전용. 판단하고 지시한다.\n\
             - 작업자(role \"worker\"): 코드를 고친다. 필요한 만큼 투입하고, 맡길 때 하는 일로 이름을 붙인다.\n\
             - 리뷰 담당(role \"reviewer\"): 읽기 전용. finish를 true로 하면 최종 확인을 맡는다. 중간 검토를 맡길 수도 있다.\n\n\
             # 일하는 방식\n\
             - 계획을 미리 다 정하지 말고, 지금 필요한 일만 맡긴다. 결과를 보고 다음 일을 정한다.\n\
             - 팀원 한 명이 끝날 때마다 당신의 차례(라운드)가 온다. 다른 팀원은 그동안 멈추지 않고 계속 일한다.\n\
             \u{20} 일하는 중인 팀원은 그대로 두고(끝나면 보고가 온다), 빈자리에 다음 일을 맡겨 동시에 {par}명이 일하도록 채운다.\n\
             \u{20} 한 사람이 끝나기를 기다릴 일이 아니면 기다리지 않는다. 앞 일의 결과가 꼭 필요한 일만 그 보고 뒤로 미룬다.\n\
             - 팀원 이름은 하는 일로 짓는다 (예: \"로더 담당\", \"샘플 담당\"). 같은 이름을 다시 쓰면 같은 팀원이 앞의 대화를 기억한 채 이어서 한다.\n\
             - 동시에 일하는 팀원에게는 서로 기대지 않는 일을 맡긴다 (동시에 최대 {par}명). 같은 파일을 두 팀원이 동시에 고치게 하지 않는다.\n\
             - 팀원끼리는 서로 메시지를 보낼 수 있다. 의견이 갈리면 정리해서 결정한다.\n\
             - /workspace는 팀의 최신 작업본이다. 필요하면 직접 읽거나 명령을 실행해 확인한다 (고치지는 않는다).\n\
             - 목표를 이뤘다고 판단하면 finish를 true로 한다. 리뷰 담당이 최종 확인한다. 일하는 중인 팀원이 있으면 그 보고를 받을 때까지 finish는 미뤄진다.\n\
             - ask_user는 사람만 정할 수 있을 때만 쓴다 (되돌리기 어려운 결정, 목표가 서로 모순될 때). 나머지는 스스로 정하고 이유를 say에 적는다.\n\n\
             # 끝내기 전에 반드시 갖출 것 (없으면 앱이 finish를 받아 주지 않는다)\n\
             - 프로젝트 루트에 BUILD.md가 있어야 한다: 사람이 자기 PC에서 그대로 따라 할 빌드·테스트·실행 명령과 결과물 경로. 없으면 작업자에게 쓰게 한다.\n\
             - finish를 true로 할 때 JSON에 build를 적는다: {{\"command\": \"빌드 명령\", \"test\": \"테스트 명령\", \"output\": \"결과물 경로\"}}.\n\
             \u{20} 이 명령은 컨테이너가 아니라 **사람 PC({os})의 프로젝트 폴더**에서 실행된다. 그 PC에서 통하는 명령을 한 줄로 적는다 (컨테이너 전용 교차 빌드 옵션은 빼고). output은 프로젝트 폴더 기준 경로다. 빌드나 테스트가 없는 프로젝트면 그 값을 비운다.\n\
             - 사람 PC에서 빌드·테스트한 결과가 새 소식으로 오면 그것이 최종 사실이다. 실패했으면 원인을 고치게 하고 다시 끝낸다.\n\n\
             {memory}\
             - 일을 맡길 때 노트에 이미 있는 것은 다시 조사하지 말고 쓰라고 하고, 여럿이 쓸 산출물은 /team/cache에 한 번만 만들게 한다.\n\
             - 노트 정리는 당신 몫이다. 라운드 사이에 틀리거나 낡은 항목을 고치고 중복을 합친다 (셸로 /team/notes.md를 다시 쓴다. /workspace는 고치지 않는다).\n\n\
             # 외부 도구와 절차는 팀이 스스로 갖춘다 (사람에게 설정을 시키지 않는다)\n\
             - 외부 서비스(이슈 트래커, 라이브러리 문서 검색, 브라우저 자동화 등)를 MCP 서버로 붙이면 일이 뚜렷이 줄 때 JSON의 setup.mcp에 적는다. 셸의 curl이나 CLI로 충분하면 그것을 쓴다.\n\
             \u{20} config는 Claude Code의 MCP 서버 설정 그대로다: {{\"command\": \"npx\", \"args\": [\"-y\", \"패키지\"]}} 또는 {{\"type\": \"http\", \"url\": \"https://…\"}}.\n\
             \u{20} 토큰이 필요하면 값 자리에 ${{GITHUB_TOKEN}}처럼 이름만 적는다 (영문 대문자·숫자·_). 앱이 사람에게 그 값만 받아 넣는다. 토큰을 직접 찾거나 지어내지 않는다.\n\
             \u{20} 붙인 서버는 다음 턴부터 팀 모두가 mcp__<이름>__… 도구로 쓴다. 이미 연결된 서버는 다시 적지 않는다.\n\
             - 같은 절차를 두 번 이상 하게 되면(샘플 추가, 검사 순서, 릴리스 빌드 등) setup.skills에 스킬로 적는다. 다음 턴부터 팀 모두가 그 스킬을 쓴다.\n\
             \u{20} name은 영문 소문자·숫자·-, description은 언제 쓰는지 한 줄, body는 순서대로 적은 절차(실행할 명령 포함).\n\
             - 일을 맡길 때 쓸 만한 도구나 스킬이 있으면 지시에 이름을 적어 준다.\n\n\
             # 응답 형식\n\
             응답 맨 끝에 아래 JSON을 ```json 코드 블록으로 붙인다.\n\
             ```json\n\
             {{\"say\": \"팀에게 하는 말\", \"assign\": [{{\"member\": \"이름\", \"role\": \"worker\", \"task\": \"구체적 지시\"}}], \"ask_user\": null, \"finish\": false}}\n\
             ```\n\
             setup은 필요할 때만 덧붙인다: \"setup\": {{\"mcp\": [{{\"name\": \"이름\", \"config\": {{…}}, \"why\": \"이유\"}}], \"skills\": [{{\"name\": \"이름\", \"description\": \"언제 쓰는지\", \"body\": \"절차\"}}]}}\n\n",
            goal = t.goal,
            par = t.max_parallel,
            memory = MEMORY_RULES,
            os = host_os(),
        ));
        p.push_str(&notes_block(t.notes));
        p.push('\n');
    }
    if t.wrap_up {
        p.push_str(&format!("# 마무리 판단 (라운드 {}개를 다 씀)\n", t.max_rounds));
    } else {
        p.push_str(&format!("# 라운드 {} / {}\n", t.round, t.max_rounds));
    }
    if !t.roster.is_empty() {
        p.push_str("\n# 지금 팀\n");
        for m in t.roster {
            p.push_str(&format!("- {} ({}) — {}\n", m.name, seat_label(m.role), m.status));
        }
    }
    if !t.wrap_up {
        let free = t.max_parallel.saturating_sub(t.working);
        p.push_str(&format!(
            "\n지금 {}명이 일하는 중이고 빈자리는 {free}개입니다 (동시에 최대 {}명). 일하는 중인 팀원에게는 새 일을 맡기지 않습니다. 빈자리에 서로 기대지 않는 일을 맡기세요.\n",
            t.working, t.max_parallel
        ));
    }
    if t.inbox.is_empty() {
        if !t.first {
            p.push_str("\n# 새 소식\n(없음)\n");
        }
    } else {
        p.push_str("\n# 새 소식\n");
        for m in t.inbox {
            p.push_str(&format!("- {m}\n"));
        }
    }
    if !t.changed.is_empty() {
        p.push_str(&format!("\n# 지난 차례 뒤로 팀 작업본에서 바뀐 파일\n{}\n", t.changed.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n")));
    }
    if t.wrap_up {
        // 마지막 라운드 팀원 결과를 리더가 보지도 못하고 끝나는 일을 막는 턴
        p.push_str(
            "\n라운드를 다 썼습니다. 이번 턴에는 새 일을 맡길 수 없습니다 (assign은 무시됩니다).\n\
             목표를 이뤘으면 finish를 true로 해서 리뷰 담당의 최종 확인을 받으세요.\n\
             아직이면 finish를 false로 두고, 남은 일과 다음에 맡길 일을 say에 정리하세요. 사람이 '이어서 하기'를 누르면 거기서 이어 갑니다.\n",
        );
    } else if !t.first {
        p.push_str("\n다음에 할 일을 정하고 JSON으로 답하세요.\n");
    }
    p
}

pub struct MemberTurn<'a> {
    pub name: &'a str,
    pub role: &'a str,
    pub can_write: bool,
    pub goal: &'a str,
    pub task: &'a str,
    /// 팀원 이름 목록 (메시지 보낼 대상)
    pub team: &'a [String],
    pub inbox: &'a [String],
    pub first: bool,
    /// 리뷰 담당의 최종 확인 턴인지
    pub final_check: bool,
    /// 프로젝트 메모리의 팀 노트 (/team/notes.md). 첫 턴에 붙인다
    pub notes: &'a str,
}

/// 팀원 지시문
pub fn member_prompt(t: &MemberTurn) -> String {
    let mut p = String::new();
    if t.first {
        p.push_str(&format!(
            "당신은 개발 팀의 **{name}**입니다 (자리: {role}). 팀은 리더가 이끕니다.\n\n\
             # 팀 목표\n{goal}\n\n\
             # 일하는 방식\n\
             - /workspace는 팀의 최신 작업본입니다. 다른 팀원의 결과도 여기에 합쳐져 있습니다.\n\
             {write_rule}\
             - git commit은 하지 않습니다. 앱이 결과를 모아 합칩니다.\n\
             - 분석 대상 바이너리는 실행하지 않습니다.\n\
             - 마칠 때 한 일, 실행해 본 명령과 결과, 남은 문제를 짧게 보고합니다. 이 보고는 리더에게 갑니다.\n\
             - 다른 팀원이나 리더에게 따로 할 말이 있으면 응답 맨 끝에 JSON을 붙입니다:\n\
             ```json\n{{\"messages\": [{{\"to\": \"받는 사람 이름\", \"text\": \"내용\"}}]}}\n```\n\
             - 다시 하게 될 절차(샘플 추가, 검사 순서 등)를 알아냈으면 같은 JSON에 \"skills\": [{{\"name\": \"영문-소문자-이름\", \"description\": \"언제 쓰는지\", \"body\": \"순서대로 적은 절차\"}}]로 남깁니다. 다음 턴부터 팀 모두가 스킬로 씁니다.\n\
             - 연결된 스킬과 외부 도구(MCP)는 맡은 일에 맞으면 스스로 씁니다. 없는 외부 도구가 필요하면 리더에게 메시지로 이름과 이유를 보냅니다. 리더가 연결합니다.\n\n\
             {memory}\
             - 먼저 아래 노트를 보고, 이미 적힌 것은 다시 조사하지 않는다. 미심쩍으면 적힌 출처만 확인한다.\n\
             - 다른 팀원이나 다음 실행에도 쓸모 있는 사실을 알아내면 노트 끝에 덧붙인다. 한 항목에 한두 줄, 출처(파일 경로나 명령)를 함께 적는다.\n\
             \u{20} 예: `cat >> /team/notes.md <<'EOF'` … `EOF`. 기존 줄은 고치거나 지우지 않는다 (정리는 리더가 한다).\n\
             - 기준 빌드처럼 다시 만들기 비싼 산출물은 /team/cache/ 아래에 만들고 노트에 위치와 만든 방법을 적는다. 이미 있으면 다시 만들지 않고 쓴다.\n",
            memory = MEMORY_RULES,
            name = t.name,
            role = seat_label(t.role),
            goal = t.goal,
            write_rule = if t.can_write {
                "- 맡은 일에 필요한 파일만 고칩니다. 다른 팀원이 맡은 부분을 고쳐야 하면 고치지 말고 그 팀원에게 메시지로 부탁합니다.\n"
            } else {
                "- 당신은 읽기 전용입니다. 파일을 고치지 않고 읽고, 빌드·테스트를 돌려 확인만 합니다.\n"
            },
        ));
        if !t.team.is_empty() {
            p.push_str(&format!("\n# 팀원\n{}, {}\n", LEADER, t.team.join(", ")));
        }
        p.push_str(&notes_block(t.notes));
    }
    if !t.inbox.is_empty() {
        p.push_str("\n# 받은 메시지\n");
        for m in t.inbox {
            p.push_str(&format!("- {m}\n"));
        }
    }
    p.push_str(&format!("\n# 리더의 지시\n{}\n", t.task));
    if t.final_check {
        p.push_str(
            "\n리더가 목표를 이뤘다고 판단했습니다. 정말 이뤘는지 직접 빌드·테스트해서 확인하고, \
             응답 맨 끝에 ```json {\"verdict\": \"pass\" 또는 \"fail\", \"messages\": [{\"to\": \"리더\", \"text\": \"근거와 남은 문제\"}]} ``` 를 붙이세요.\n",
        );
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_json_takes_last_block_and_strips_it() {
        let t = "먼저 이렇게\n```json\n{\"a\":1}\n```\n중간\n```json\n{\"say\":\"x\"}\n```";
        let (body, json) = split_json(t);
        assert_eq!(json, Some("{\"say\":\"x\"}"));
        assert!(body.contains("먼저 이렇게") && body.contains("중간") && !body.contains("say"));
        assert_eq!(split_json("그냥 말"), ("그냥 말".to_string(), None));
    }

    #[test]
    fn leader_decision_parsing() {
        let t = "생각...\n```json\n{\"say\":\"뼈대부터\",\"assign\":[{\"member\":\"설계 담당\",\"role\":\"architect\",\"task\":\"워크스페이스\"}],\"finish\":false}\n```";
        let (said, d) = parse_leader(t);
        let d = d.unwrap();
        assert_eq!(said, "뼈대부터");
        assert_eq!(d.assign[0].member, "설계 담당");
        assert!(d.ask_user.is_none());
        assert!(d.setup.mcp.is_empty() && d.setup.skills.is_empty(), "setup이 없으면 빈 값");
        let t = "```json\n{\"say\":\"문서 검색을 붙입니다\",\"setup\":{\"mcp\":[{\"name\":\"docs\",\"config\":{\"command\":\"npx\",\"args\":[\"-y\",\"docs-mcp\"]},\"why\":\"API 확인\"}],\"skills\":[{\"name\":\"add-sample\",\"description\":\"샘플 추가\",\"body\":\"1. …\"}]}}\n```";
        let d = parse_leader(t).1.unwrap();
        assert_eq!((d.setup.mcp[0].name.as_str(), d.setup.mcp[0].config["command"].as_str(), d.setup.skills[0].name.as_str()), ("docs", Some("npx"), "add-sample"));
        let (said, d) = parse_leader("JSON을 깜빡함");
        assert_eq!(said, "JSON을 깜빡함");
        assert!(d.is_none());
    }

    #[test]
    fn member_actions_parsing() {
        let t = "로더를 만들었습니다.\n```json\n{\"messages\":[{\"to\":\"설계 담당\",\"text\":\"Vec로 바꿔도 될까요?\"}]}\n```";
        let (body, a) = parse_member(t);
        assert_eq!(body, "로더를 만들었습니다.");
        assert_eq!(a.messages[0].to, "설계 담당");
        let (_, a) = parse_member("```json\n{\"verdict\":\"fail\"}\n```");
        assert_eq!(a.verdict.as_deref(), Some("fail"));
        let (body, a) = parse_member("보고만");
        assert_eq!(body, "보고만");
        assert!(a.messages.is_empty());
    }

    #[test]
    fn leader_prompt_first_and_followup() {
        let roster = [RosterLine { name: "로더 담당", role: "worker", status: "쉬는 중" }];
        let first = leader_prompt(&LeaderTurn { goal: "CLI", roster: &[], inbox: &[], changed: &[], round: 1, max_rounds: 5, max_parallel: 2, working: 0, wrap_up: false, first: true, notes: "- 로더는 crates/dc-loader" });
        assert!(first.contains("고정 역할") && first.contains("role \"reviewer\"") && first.contains("최대 2명") && first.contains("라운드 1 / 5"));
        assert!(first.contains("/team/cache") && first.contains("- 로더는 crates/dc-loader"), "첫 턴에 메모리 규칙과 노트");
        assert!(first.contains("setup.mcp") && first.contains("${GITHUB_TOKEN}") && first.contains("setup.skills"), "도구·스킬을 스스로 갖추는 규칙");
        assert!(first.contains("BUILD.md") && first.contains("\"output\"") && first.contains(host_os()), "끝내기 전에 갖출 것");
        let d = parse_leader("```json\n{\"finish\":true,\"build\":{\"command\":\"cargo build --release\",\"output\":\"target/release/app.exe\"}}\n```").1.unwrap();
        assert_eq!(d.build.unwrap().output, "target/release/app.exe");
        let next = leader_prompt(&LeaderTurn {
            goal: "CLI",
            roster: &roster,
            inbox: &["로더 담당: 끝났습니다".into()],
            changed: &["crates/dc-loader/src/lib.rs".into()],
            round: 2,
            max_rounds: 5,
            wrap_up: false,
            max_parallel: 2,
            working: 1,
            first: false,
            notes: "- 로더는 crates/dc-loader",
        });
        assert!(!next.contains("일하는 방식") && !next.contains("지금 노트"), "이어지는 턴은 규칙·노트를 반복하지 않음");
        assert!(next.contains("로더 담당 (작업자) — 쉬는 중") && next.contains("로더 담당: 끝났습니다") && next.contains("crates/dc-loader/src/lib.rs"));
        assert!(next.contains("지금 1명이 일하는 중이고 빈자리는 1개"), "리더 차례마다 일하는 팀원 수와 빈자리를 알린다");
        assert!(first.contains("끝날 때마다 당신의 차례"), "한 명이 끝날 때마다 리더 차례가 온다는 규칙");
        // 마무리 턴: 새 일은 못 맡기고 끝낼지만 정한다
        let wrap = leader_prompt(&LeaderTurn { goal: "CLI", roster: &roster, inbox: &[], changed: &[], round: 6, max_rounds: 5, max_parallel: 2, working: 0, wrap_up: true, first: false, notes: "" });
        assert!(wrap.contains("마무리 판단") && wrap.contains("assign은 무시") && !wrap.contains("라운드 6 / 5"));
    }

    #[test]
    fn member_prompt_variants() {
        let team = vec!["설계 담당".to_string()];
        let w = member_prompt(&MemberTurn { name: "로더 담당", role: "worker", can_write: true, goal: "CLI", task: "로더", team: &team, inbox: &[], first: true, final_check: false, notes: "" });
        assert!(w.contains("**로더 담당**") && w.contains("자리: 작업자") && w.contains("필요한 파일만 고칩니다") && w.contains("리더, 설계 담당"));
        assert!(w.contains("cat >> /team/notes.md") && w.contains("(아직 비어 있음)"), "작업자에게 노트 덧붙이기 규칙과 빈 노트 표시");
        assert!(w.contains("\"skills\"") && w.contains("리더가 연결합니다"));
        assert_eq!(parse_member("끝\n```json\n{\"skills\":[{\"name\":\"run-checks\",\"body\":\"cargo test\"}]}\n```").1.skills[0].name, "run-checks");
        let r = member_prompt(&MemberTurn { name: "리뷰 담당", role: "reviewer", can_write: false, goal: "CLI", task: "확인", team: &team, inbox: &[], first: false, final_check: true, notes: "" });
        assert!(r.contains("verdict") && !r.contains("일하는 방식"));
    }
}
