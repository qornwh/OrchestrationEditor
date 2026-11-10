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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Assignment {
    /// 팀원 이름 (예: "로더 담당"). 처음 보는 이름이면 새 팀원을 투입한다
    pub member: String,
    /// 프로젝트 설정의 역할 중 하나 (새 팀원일 때만 쓰인다)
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
    /// 쓸 수 있는 역할 (이름, 파일 수정 가능 여부)
    pub roles: &'a [(String, bool)],
    pub roster: &'a [RosterLine<'a>],
    /// 리더가 지난 턴 뒤로 받은 메시지 ("보낸 사람: 내용")
    pub inbox: &'a [String],
    /// 이번 라운드에 팀 작업 폴더에서 바뀐 파일
    pub changed: &'a [String],
    pub round: u32,
    pub max_rounds: u32,
    pub max_parallel: u32,
    /// 라운드를 다 쓴 뒤의 마무리 판단 턴인지 (새 일은 맡길 수 없고, 끝낼지만 정한다)
    pub wrap_up: bool,
    /// 첫 턴이면 규칙 전체를, 이어지는 턴이면 새 소식만 준다 (세션이 이어지므로)
    pub first: bool,
}

/// 리더 지시문. 리더는 고정 역할: 직접 코드를 고치지 않고 팀을 이끈다.
pub fn leader_prompt(t: &LeaderTurn) -> String {
    let mut p = String::new();
    if t.first {
        let roles = t
            .roles
            .iter()
            .map(|(r, w)| format!("- {r}{}", if *w { "" } else { " (읽기 전용: 확인·리뷰만)" }))
            .collect::<Vec<_>>()
            .join("\n");
        p.push_str(&format!(
            "당신은 이 개발 팀의 **리더**입니다. 리더는 항상 있는 고정 역할입니다.\n\
             직접 파일을 고치지 않습니다. 상황을 보고 팀원에게 일을 맡기고, 팀원끼리의 대화를 이끌고, 목표를 이뤘는지 판단합니다.\n\n\
             # 목표\n{goal}\n\n\
             # 팀원에게 줄 수 있는 역할\n{roles}\n\n\
             # 일하는 방식\n\
             - 계획을 미리 다 정하지 말고, 라운드마다 지금 필요한 일만 맡긴다. 결과를 보고 다음 일을 정한다.\n\
             - 팀원 이름은 하는 일로 짓는다 (예: \"로더 담당\", \"샘플 담당\"). 같은 이름을 다시 쓰면 같은 팀원이 앞의 대화를 기억한 채 이어서 한다.\n\
             - 서로 기대지 않는 일만 같은 라운드에 맡긴다 (한 라운드 최대 {par}명). 같은 파일을 두 팀원이 동시에 고치게 하지 않는다.\n\
             - 팀원끼리는 서로 메시지를 보낼 수 있다. 의견이 갈리면 정리해서 결정한다.\n\
             - /workspace는 팀의 최신 작업본이다. 필요하면 직접 읽거나 명령을 실행해 확인한다 (고치지는 않는다).\n\
             - 목표를 이뤘다고 판단하면 finish를 true로 한다. 읽기 전용 역할의 팀원이 최종 확인한다.\n\
             - ask_user는 사람만 정할 수 있을 때만 쓴다 (되돌리기 어려운 결정, 목표가 서로 모순될 때). 나머지는 스스로 정하고 이유를 say에 적는다.\n\n\
             # 응답 형식\n\
             응답 맨 끝에 아래 JSON을 ```json 코드 블록으로 붙인다.\n\
             ```json\n\
             {{\"say\": \"팀에게 하는 말\", \"assign\": [{{\"member\": \"이름\", \"role\": \"역할\", \"task\": \"구체적 지시\"}}], \"ask_user\": null, \"finish\": false}}\n\
             ```\n\n",
            goal = t.goal,
            par = t.max_parallel
        ));
    }
    if t.wrap_up {
        p.push_str(&format!("# 마무리 판단 (라운드 {}개를 다 씀)\n", t.max_rounds));
    } else {
        p.push_str(&format!("# 라운드 {} / {}\n", t.round, t.max_rounds));
    }
    if !t.roster.is_empty() {
        p.push_str("\n# 지금 팀\n");
        for m in t.roster {
            p.push_str(&format!("- {} ({}) — {}\n", m.name, m.role, m.status));
        }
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
        p.push_str(&format!("\n# 이번 라운드에 바뀐 파일\n{}\n", t.changed.iter().map(|f| format!("- {f}")).collect::<Vec<_>>().join("\n")));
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
}

/// 팀원 지시문
pub fn member_prompt(t: &MemberTurn) -> String {
    let mut p = String::new();
    if t.first {
        p.push_str(&format!(
            "당신은 개발 팀의 **{name}**입니다 (역할: {role}). 팀은 리더가 이끕니다.\n\n\
             # 팀 목표\n{goal}\n\n\
             # 일하는 방식\n\
             - /workspace는 팀의 최신 작업본입니다. 다른 팀원의 결과도 여기에 합쳐져 있습니다.\n\
             {write_rule}\
             - git commit은 하지 않습니다. 앱이 결과를 모아 합칩니다.\n\
             - 분석 대상 바이너리는 실행하지 않습니다.\n\
             - 마칠 때 한 일, 실행해 본 명령과 결과, 남은 문제를 짧게 보고합니다. 이 보고는 리더에게 갑니다.\n\
             - 다른 팀원이나 리더에게 따로 할 말이 있으면 응답 맨 끝에 JSON을 붙입니다:\n\
             ```json\n{{\"messages\": [{{\"to\": \"받는 사람 이름\", \"text\": \"내용\"}}]}}\n```\n",
            name = t.name,
            role = t.role,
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
        let roles = vec![("developer".to_string(), true), ("reviewer".to_string(), false)];
        let roster = [RosterLine { name: "로더 담당", role: "developer", status: "쉬는 중" }];
        let first = leader_prompt(&LeaderTurn { goal: "CLI", roles: &roles, roster: &[], inbox: &[], changed: &[], round: 1, max_rounds: 5, max_parallel: 2, wrap_up: false, first: true });
        assert!(first.contains("고정 역할") && first.contains("- reviewer (읽기 전용") && first.contains("최대 2명") && first.contains("라운드 1 / 5"));
        let next = leader_prompt(&LeaderTurn {
            goal: "CLI",
            roles: &roles,
            roster: &roster,
            inbox: &["로더 담당: 끝났습니다".into()],
            changed: &["crates/dc-loader/src/lib.rs".into()],
            round: 2,
            max_rounds: 5,
            wrap_up: false,
            max_parallel: 2,
            first: false,
        });
        assert!(!next.contains("일하는 방식"), "이어지는 턴은 규칙을 반복하지 않음");
        assert!(next.contains("로더 담당 (developer) — 쉬는 중") && next.contains("로더 담당: 끝났습니다") && next.contains("crates/dc-loader/src/lib.rs"));
        // 마무리 턴: 새 일은 못 맡기고 끝낼지만 정한다
        let wrap = leader_prompt(&LeaderTurn { goal: "CLI", roles: &roles, roster: &roster, inbox: &[], changed: &[], round: 6, max_rounds: 5, max_parallel: 2, wrap_up: true, first: false });
        assert!(wrap.contains("마무리 판단") && wrap.contains("assign은 무시") && !wrap.contains("라운드 6 / 5"));
    }

    #[test]
    fn member_prompt_variants() {
        let team = vec!["설계 담당".to_string()];
        let w = member_prompt(&MemberTurn { name: "로더 담당", role: "developer", can_write: true, goal: "CLI", task: "로더", team: &team, inbox: &[], first: true, final_check: false });
        assert!(w.contains("**로더 담당**") && w.contains("필요한 파일만 고칩니다") && w.contains("리더, 설계 담당"));
        let r = member_prompt(&MemberTurn { name: "리뷰 담당", role: "reviewer", can_write: false, goal: "CLI", task: "확인", team: &team, inbox: &[], first: false, final_check: true });
        assert!(r.contains("verdict") && !r.contains("일하는 방식"));
    }
}
