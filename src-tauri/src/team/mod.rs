//! 자율 협업 팀 (사용자가 처음부터 원한 멀티에이전트 방식).
//!
//! 구조
//! - **리더는 항상 있는 고정 역할**이다. 프로젝트 설정의 역할 목록과 상관없이 팀마다 한 명 있고,
//!   파일을 고치지 않는다. 라운드마다 대화와 작업본을 보고 다음 할 일을 정해 팀원에게 맡긴다.
//! - **팀원은 미리 정하지 않는다.** 리더가 필요할 때 이름과 역할(프로젝트 설정의 역할 중 하나)을 붙여
//!   투입한다. 같은 이름을 다시 부르면 같은 팀원이 앞의 대화를 기억한 채(Claude 세션 재개) 이어서 한다.
//! - **에이전트끼리 직접 연결되지 않는다.** 각자 응답 끝의 JSON으로 메시지를 남기면 앱이 받는 사람의
//!   다음 턴에 전해 준다 (우편함). 리더는 모든 메시지를 함께 본다.
//! - 팀원은 각자의 컨테이너에서 일하고, 턴이 끝나면 고친 파일이 앱 안의 **팀 작업본(임시 사본)**에
//!   합쳐진다. 같은 라운드에 두 팀원이 같은 파일을 고치면 나중 것은 합치지 않고 리더에게 알린다.
//! - 사람은 언제든 대화에 끼어들 수 있고(리더가 다음 턴에 받는다), 리더가 사람만 정할 수 있는 일을
//!   물으면 답할 때까지 기다린다.
//! - 리더가 끝났다고 하면 읽기 전용 역할(리뷰)의 팀원이 직접 확인하고, 통과해야 끝난다.
//!   끝나면 팀 작업본과 프로젝트의 차이를 사람에게 보여 주고, 고른 파일만 프로젝트에 반영한다.
//! - **멈춘 팀은 "이어서 하기"로 다시 돌릴 수 있다** (사용량 한도, 중지, 최대 라운드 등).
//!   팀원 목록·대화·팀 작업본·Claude 세션(컨테이너의 /home/agent 볼륨)을 그대로 두고 다음 라운드부터 이어 간다.
//!   세션을 잃었으면 지금까지의 대화 요약을 주고 새 세션으로 시작한다.

pub mod protocol;
pub mod runner;

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::run::{RunEvent, Usage};
use crate::run::engine::ReviewFile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TeamPhase {
    /// 목표 입력 대기
    Idle,
    Running,
    /// 리더가 사람에게 물어 답을 기다리는 중
    WaitingUser,
    /// 끝나서 결과를 확인할 차례
    Review,
    Applied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberStatus {
    Idle,
    Working,
    Failed,
    /// 사용량 한도에 걸려 턴을 마치지 못함 (실패가 아니라 한도가 풀리면 이어서 하면 된다)
    Limited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub role: String,
    pub can_write: bool,
    /// 화면 색 번호 (리더는 0, 팀원은 투입 순서대로 1부터)
    pub color: u8,
    pub status: MemberStatus,
    /// 지금(또는 마지막으로) 맡은 일
    pub task: String,
    pub turns: u32,
    /// Claude 세션 (다음 턴에 이어 가기)
    #[serde(skip)]
    pub session: Option<String>,
    /// 받은 뒤 아직 전하지 않은 메시지
    #[serde(skip)]
    pub inbox: Vec<String>,
    /// 컨테이너 작업 ID (team-<프로젝트 해시>-m<번호>). 작업 컨테이너 탭이 팀원 이름을 붙일 때 쓴다
    #[serde(default)]
    pub container: String,
    /// 이 팀원이 지금까지 쓴 토큰 (모든 턴 합계)
    #[serde(default)]
    pub usage: Usage,
    /// 지금 턴을 시작한 시각 (일하는 중일 때만)
    #[serde(default)]
    pub turn_started: Option<u64>,
    /// Claude가 마지막으로 알려 준 세션 누적 비용 (턴 비용을 빼서 구하는 데 쓴다)
    #[serde(default)]
    pub cost_seen: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MsgKind {
    /// 리더가 팀에게 하는 말
    Say,
    /// 리더 → 팀원 지시
    Assign,
    /// 팀원 → 리더 보고
    Report,
    /// 팀원 → 다른 팀원 메시지
    Direct,
    /// 사람이 한 말
    User,
    /// 리더가 사람에게 묻는 질문
    Question,
    /// 리뷰 담당의 최종 확인 결과
    Verdict,
    /// 앱 안내 (충돌, 시간 제한 등)
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: u64,
    pub at: u64,
    pub from: String,
    pub to: Option<String>,
    pub kind: MsgKind,
    pub text: String,
    /// 이 턴에 팀 작업본에 합친 파일
    pub files: Vec<String>,
    /// 이 턴에 실행한 명령·파일 작업 요약 (화면에서는 접어 둔다)
    pub actions: Vec<String>,
    /// 몇 번째 라운드에 나온 말인지 (작업 흐름 그림에서 순서를 잡는다)
    #[serde(default)]
    pub round: u32,
    /// 팀원 보고일 때 턴을 어떻게 끝냈는지: ok, partial(중간 저장), failed, limit(사용량 한도)
    #[serde(default)]
    pub outcome: Option<String>,
    /// 이 말을 만든 턴의 토큰 사용량 (리더의 말, 팀원 보고)
    #[serde(default)]
    pub usage: Option<Usage>,
}

/// 리더가 일을 끝낼 때 반드시 적는 빌드 정보. 사람 PC(프로젝트 폴더)에서 그대로 실행할 명령이다.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BuildInfo {
    /// 빌드 명령 (빌드할 것이 없는 프로젝트면 빈 값)
    pub command: String,
    /// 테스트 명령 (없으면 빈 값)
    pub test: String,
    /// 빌드 결과물 경로 (프로젝트 폴더 기준)
    pub output: String,
}

/// 사람 PC에서 빌드·테스트를 돌려 본 결과
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PcCheck {
    pub running: bool,
    /// 돌리지 않았으면(명령이 없으면) None
    pub build_ok: Option<bool>,
    pub test_ok: Option<bool>,
    /// 결과물 파일이 PC에 실제로 있는지
    pub output_exists: Option<bool>,
    /// 실패한 단계 출력의 끝부분
    pub tail: String,
    pub at: Option<u64>,
    /// 이 결과를 리더에게 이미 전했는지
    pub reported: bool,
}

impl PcCheck {
    pub fn passed(&self) -> bool {
        !self.running && self.build_ok != Some(false) && self.test_ok != Some(false) && self.output_exists != Some(false)
    }
}

/// 리더가 토큰이 필요한 외부 도구를 붙이려 할 때 사람에게 묻는 것.
/// 사람이 할 일은 둘뿐이다: 연결을 허용할지 정하고, 없는 토큰 값을 넣는다.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingSetup {
    pub servers: Vec<PendingServer>,
    /// 앱에 아직 저장되지 않은 비밀값 이름
    pub missing_secrets: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PendingServer {
    pub name: String,
    /// 주소 또는 실행 명령 한 줄
    pub summary: String,
    pub why: String,
    /// 이 서버에 넘기는 비밀값 이름
    pub secrets: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamState {
    pub phase: TeamPhase,
    pub goal: String,
    pub round: u32,
    pub max_rounds: u32,
    pub max_parallel: u32,
    /// 리더가 지금 생각(턴 진행) 중인지
    pub leader_working: bool,
    pub members: Vec<Member>,
    pub messages: Vec<ChatMessage>,
    /// 리더가 사람에게 물은 질문 (답을 기다리는 동안)
    pub question: Option<String>,
    /// 실행 환경 이미지를 준비하는 중
    pub preparing: bool,
    pub started: Option<u64>,
    pub ended: Option<u64>,
    pub stopped: bool,
    pub review: Vec<ReviewFile>,
    pub applied: Vec<String>,
    /// 화면 맨 위 한 줄 (오류 등)
    pub message: Option<String>,
    /// 사용량 한도로 멈췄으면 그 안내 (화면에 "한도가 풀리면 이어서 하기"를 보여 준다)
    pub limit: Option<String>,
    /// 리더의 Claude 세션. 팀이 멈췄다가 "이어서 하기"로 다시 돌 때 같은 대화를 이어 간다
    #[serde(skip)]
    pub leader_session: Option<String>,
    /// 리더가 지금까지 쓴 토큰 (모든 턴 합계)
    pub leader_usage: Usage,
    /// 리더가 지금 턴을 시작한 시각 (생각하는 중일 때만)
    pub leader_started: Option<u64>,
    /// 사람의 허용을 기다리는 외부 도구 연결 (기다리는 동안만)
    pub pending_setup: Option<PendingSetup>,
    /// 리더 세션의 마지막 누적 비용 (`Member::cost_seen`과 같은 쓰임)
    pub leader_cost_seen: Option<f64>,
    /// 리더가 적은 빌드 정보 (결과 화면에 빌드 방법과 결과물 경로를 항상 보여 준다)
    pub build: Option<BuildInfo>,
    /// 사람 PC에서 빌드·테스트한 결과
    pub pc_check: Option<PcCheck>,
}

impl Default for TeamState {
    fn default() -> Self {
        Self {
            phase: TeamPhase::Idle,
            goal: String::new(),
            round: 0,
            max_rounds: 8,
            max_parallel: 2,
            leader_working: false,
            members: vec![],
            messages: vec![],
            question: None,
            preparing: false,
            started: None,
            ended: None,
            stopped: false,
            review: vec![],
            applied: vec![],
            message: None,
            limit: None,
            leader_session: None,
            leader_usage: Usage::default(),
            leader_started: None,
            pending_setup: None,
            leader_cost_seen: None,
            build: None,
            pc_check: None,
        }
    }
}

impl TeamState {
    pub fn push(&mut self, from: &str, to: Option<&str>, kind: MsgKind, text: impl Into<String>) -> u64 {
        let id = self.messages.last().map(|m| m.id + 1).unwrap_or(1);
        self.messages.push(ChatMessage {
            id,
            at: crate::run::session::now(),
            from: from.to_string(),
            to: to.map(String::from),
            kind,
            text: text.into(),
            files: vec![],
            actions: vec![],
            round: self.round,
            outcome: None,
            usage: None,
        });
        id
    }

    pub fn member_mut(&mut self, name: &str) -> Option<&mut Member> {
        self.members.iter_mut().find(|m| m.name == name)
    }

    /// 예전 기록 고치기: 턴마다 세션 누적 비용을 그대로 더해 비용이 몇 배로 부풀려져 있던 기록을
    /// 턴별 비용으로 다시 계산한다. (누적값을 기억하기 전의 기록에만 한 번 적용된다.)
    pub fn repair_costs(&mut self) {
        let leader = protocol::LEADER;
        let names: Vec<(String, bool)> = std::iter::once((leader.to_string(), self.leader_cost_seen.is_none() && !self.leader_usage.is_empty()))
            .chain(self.members.iter().map(|m| (m.name.clone(), m.cost_seen.is_none() && !m.usage.is_empty())))
            .collect();
        for (name, needs) in names {
            if !needs {
                continue;
            }
            let mut seen: Option<f64> = None;
            let mut total = 0.0;
            for msg in self.messages.iter_mut().filter(|m| m.from == name) {
                if let Some(u) = msg.usage.as_mut() {
                    u.cost_usd = turn_cost(&mut seen, true, u.cost_usd);
                    total += u.cost_usd;
                }
            }
            if name == leader {
                self.leader_usage.cost_usd = total;
                self.leader_cost_seen = seen.or(Some(0.0));
            } else if let Some(m) = self.member_mut(&name) {
                m.usage.cost_usd = total;
                m.cost_seen = seen.or(Some(0.0));
            }
        }
    }

    /// 팀 전체가 쓴 토큰 (리더 + 모든 팀원)
    pub fn total_usage(&self) -> Usage {
        let mut u = self.leader_usage;
        for m in &self.members {
            u.add(&m.usage);
        }
        u
    }
}

/// Claude는 결과 줄의 비용을 **세션 누적값**으로 알려 준다 (세션을 이어 가면 앞 턴의 비용이 계속 들어 있다).
/// 토큰 수는 그 턴의 것만 온다. 그래서 턴 비용은 지난번 누적값을 빼서 구한다.
/// 세션이 바뀌었거나 누적값이 줄었으면(새 세션) 알려 준 값을 그대로 턴 비용으로 본다.
pub fn turn_cost(seen: &mut Option<f64>, same_session: bool, reported: f64) -> f64 {
    let cost = match *seen {
        Some(prev) if same_session && reported >= prev => reported - prev,
        _ => reported,
    };
    *seen = Some(reported);
    cost
}

/// 디스크에 남기는 팀 기록. 화면용 상태에 더해, 화면에 보내지 않는 값(Claude 세션, 받은 메시지, 컨테이너 이름)도 담는다.
/// 사용량 한도가 풀리기를 기다리며 앱을 껐다 켜도 "이어서 하기"로 같은 팀을 이어 갈 수 있게 한다.
#[derive(Serialize, Deserialize)]
struct Saved {
    state: TeamState,
    leader_session: Option<String>,
    /// 팀원 이름 → (세션, 받은 메시지, 컨테이너)
    members: Vec<(String, Option<String>, Vec<String>, String)>,
}

impl TeamState {
    fn to_saved(&self) -> Saved {
        Saved {
            state: self.clone(),
            leader_session: self.leader_session.clone(),
            members: self.members.iter().map(|m| (m.name.clone(), m.session.clone(), m.inbox.clone(), m.container.clone())).collect(),
        }
    }

    fn from_saved(saved: Saved) -> Self {
        let mut s = saved.state;
        s.leader_session = saved.leader_session;
        for (name, session, inbox, container) in saved.members {
            if let Some(m) = s.member_mut(&name) {
                m.session = session;
                m.inbox = inbox;
                m.container = container;
            }
        }
        s
    }
}

/// 프로젝트 하나의 팀 실행. 메모리에 두고, 바뀔 때마다 `save_to` 파일에도 남긴다.
pub struct TeamHandle {
    pub state: Mutex<TeamState>,
    pub cancel: AtomicBool,
    /// 사람이 보낸 말 (리더의 다음 턴에 전한다)
    pub user_inbox: Mutex<Vec<String>>,
    /// 외부 도구 연결을 허용할지에 대한 사람의 답 (기다리는 루프가 꺼내 간다)
    pub setup_answer: Mutex<Option<bool>>,
    /// 사람이 말에 붙인 파일 가운데 아직 팀 공유 폴더(/team/inbox)에 넣지 않은 것 (앱 데이터 안의 사본 경로)
    pub pending_files: Mutex<Vec<std::path::PathBuf>>,
    /// 사람의 말이나 중지 요청이 오면 기다리던 루프를 깨운다
    pub wake: tokio::sync::Notify,
    /// 사람·팀원별 실시간 기록 (화면에서 팀원을 누르면 보여 준다)
    pub logs: Mutex<HashMap<String, Vec<RunEvent>>>,
    /// 팀 작업본에 쓰는 동안 다른 팀원이 읽지 않게 막는다
    pub staging_lock: tokio::sync::Mutex<()>,
    /// 팀 기록 파일 (앱 데이터/runs/<프로젝트>/team/state.json)
    save_to: Option<std::path::PathBuf>,
}

const MAX_LOG_LINES: usize = 4000;

// ---- 기록 파일 ----
//
// 앱 데이터/runs/<프로젝트>/team/
//   state.json     지금 팀 (대화·팀원·세션). 바뀔 때마다 덮어쓴다
//   logs.jsonl     지금 팀의 팀원별 기록 (한 줄 = 한 기록). 덧붙이기만 한다
//   history/<시작 시각>/state.json, logs.jsonl   지난 실행 (새로 시작하면 여기로 옮긴다)
//
// 앱을 다시 켜도, 새 목표로 다시 시작해도 "누가 무엇을 했는지"를 다시 볼 수 있게 하려는 것이다.

pub const STATE_FILE: &str = "state.json";
pub const LOGS_FILE: &str = "logs.jsonl";

/// state.json 위치 → history 폴더
pub fn history_dir(state_file: &std::path::Path) -> Option<std::path::PathBuf> {
    state_file.parent().map(|p| p.join("history"))
}

#[derive(Serialize, Deserialize)]
struct LogLine {
    task: String,
    kind: String,
    text: String,
}

fn append_log(path: &std::path::Path, e: &RunEvent) {
    use std::io::Write;
    let line = LogLine { task: e.task.clone(), kind: e.kind.to_string(), text: e.text.clone() };
    let Ok(json) = serde_json::to_string(&line) else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{json}");
    }
}

/// logs.jsonl → 팀원별 기록 (팀원마다 마지막 MAX_LOG_LINES줄)
pub fn read_logs(path: &std::path::Path) -> HashMap<String, Vec<RunEvent>> {
    let mut out: HashMap<String, Vec<RunEvent>> = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else { return out };
    for line in text.lines() {
        let Ok(l) = serde_json::from_str::<LogLine>(line) else { continue };
        let kind: &'static str = match l.kind.as_str() {
            "text" => "text",
            "tool" => "tool",
            "result" => "result",
            "error" => "error",
            _ => "info",
        };
        let v = out.entry(l.task.clone()).or_default();
        v.push(RunEvent { task: l.task, kind, text: l.text });
        if v.len() > MAX_LOG_LINES * 2 {
            v.drain(..MAX_LOG_LINES);
        }
    }
    for v in out.values_mut() {
        if v.len() > MAX_LOG_LINES {
            let cut = v.len() - MAX_LOG_LINES;
            v.drain(..cut);
        }
    }
    out
}

/// 기록 파일에서 팀 상태를 그대로 읽는다 (지난 실행 보기용, 고치지 않음)
pub fn read_state(path: &std::path::Path) -> Option<TeamState> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Saved>(&text).ok().map(TeamState::from_saved).map(|mut s| {
        s.repair_costs();
        s
    })
}

/// 지난 실행 목록의 한 줄
#[derive(Debug, Clone, Serialize)]
pub struct HistoryItem {
    pub id: String,
    pub goal: String,
    pub started: Option<u64>,
    pub ended: Option<u64>,
    pub rounds: u32,
    pub members: Vec<String>,
    pub messages: usize,
    pub stopped: bool,
    pub limit: Option<String>,
    pub applied: usize,
    /// 팀 전체가 쓴 토큰과 비용 환산값
    pub tokens: u64,
    pub cost_usd: f64,
}

/// history 폴더의 지난 실행들 (최근 것부터)
pub fn list_history(dir: &std::path::Path) -> Vec<HistoryItem> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for e in entries.flatten() {
        let id = e.file_name().to_string_lossy().to_string();
        let Some(s) = read_state(&e.path().join(STATE_FILE)) else { continue };
        out.push(HistoryItem {
            id,
            goal: s.goal.clone(),
            started: s.started,
            ended: s.ended,
            rounds: s.round,
            members: s.members.iter().map(|m| m.name.clone()).collect(),
            messages: s.messages.len(),
            stopped: s.stopped,
            limit: s.limit.clone(),
            applied: s.applied.len(),
            tokens: s.total_usage().total(),
            cost_usd: s.total_usage().cost_usd,
        });
    }
    out.sort_by(|a, b| b.started.cmp(&a.started).then(b.id.cmp(&a.id)));
    out
}

/// 지난 실행 폴더 이름이 안전한지 (숫자와 '-'만)
pub fn valid_history_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 40 && id.chars().all(|c| c.is_ascii_digit() || c == '-')
}

impl TeamHandle {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(TeamState::default()),
            cancel: AtomicBool::new(false),
            user_inbox: Mutex::new(vec![]),
            setup_answer: Mutex::new(None),
            pending_files: Mutex::new(vec![]),
            wake: tokio::sync::Notify::new(),
            logs: Mutex::new(HashMap::new()),
            staging_lock: tokio::sync::Mutex::new(()),
            save_to: None,
        }
    }

    /// 기록 파일에서 팀을 되살린다. 앱이 꺼질 때 일하던 중이었다면 "멈춤"으로 바꿔
    /// 결과 확인과 "이어서 하기"를 할 수 있게 한다 (`review`는 부르는 쪽이 채운다).
    pub fn open(save_to: std::path::PathBuf) -> Self {
        let mut h = Self::new();
        let saved = std::fs::read_to_string(&save_to).ok().and_then(|t| serde_json::from_str::<Saved>(&t).ok());
        if let Some(saved) = saved {
            let mut s = TeamState::from_saved(saved);
            s.repair_costs();
            if matches!(s.phase, TeamPhase::Running | TeamPhase::WaitingUser) {
                s.phase = TeamPhase::Review;
                s.leader_working = false;
                s.preparing = false;
                s.question = None;
                s.pending_setup = None;
                if let Some(pc) = s.pc_check.as_mut() {
                    pc.running = false;
                }
                s.stopped = true;
                s.ended = Some(crate::run::session::now());
                for m in &mut s.members {
                    if m.status == MemberStatus::Working {
                        m.status = MemberStatus::Idle;
                    }
                }
                s.push(protocol::SYSTEM, None, MsgKind::System, "앱이 다시 켜져 팀이 멈췄습니다. '이어서 하기'로 멈춘 곳부터 이어 갈 수 있습니다");
            }
            h.state = Mutex::new(s);
        }
        h.logs = Mutex::new(read_logs(&save_to.with_file_name(LOGS_FILE)));
        h.save_to = Some(save_to);
        h
    }

    /// 지금 팀의 기록(대화·팀원별 기록)을 `history/<시작 시각>/`으로 옮겨 보관한다.
    /// 새 목표로 시작하거나 "처음으로" 돌아갈 때 부른다. 기록이 없으면(목표를 준 적 없으면) 아무것도 안 한다.
    pub fn archive(&self) {
        let Some(path) = &self.save_to else { return };
        let s = self.snapshot();
        let logs = path.with_file_name(LOGS_FILE);
        if s.goal.is_empty() || s.started.is_none() {
            let _ = std::fs::remove_file(&logs);
            return;
        }
        let Some(dir) = history_dir(path) else { return };
        let base = s.started.unwrap_or_default().to_string();
        let mut dest = dir.join(&base);
        let mut n = 1;
        while dest.exists() {
            n += 1;
            dest = dir.join(format!("{base}-{n}"));
        }
        if std::fs::create_dir_all(&dest).is_err() {
            return;
        }
        // 지금 상태를 한 번 더 써서 최신으로 만든 뒤 옮긴다
        self.save(&s);
        let _ = std::fs::rename(path, dest.join(STATE_FILE));
        let _ = std::fs::rename(&logs, dest.join(LOGS_FILE));
    }

    pub fn snapshot(&self) -> TeamState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update(&self, f: impl FnOnce(&mut TeamState)) -> TeamState {
        let mut s = self.state.lock().expect("team state lock");
        f(&mut s);
        self.save(&s);
        s.clone()
    }

    /// 기록 파일에 남긴다. 실패해도 실행은 계속한다 (화면 상태가 우선).
    fn save(&self, s: &TeamState) {
        let Some(path) = &self.save_to else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string(&s.to_saved()) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, json).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            }
        }
    }

    /// 팀원별 기록에 한 줄 더한다. 메모리에 두고 `logs.jsonl`에도 덧붙여, 앱을 다시 켜도 볼 수 있게 한다.
    pub fn push_log(&self, e: &RunEvent) {
        if let Ok(mut logs) = self.logs.lock() {
            let v = logs.entry(e.task.clone()).or_default();
            v.push(e.clone());
            if v.len() > MAX_LOG_LINES {
                let cut = v.len() - MAX_LOG_LINES;
                v.drain(..cut);
            }
            // 파일 쓰기도 잠금 안에서 해 줄 순서가 섞이지 않게 한다
            if let Some(path) = &self.save_to {
                append_log(&path.with_file_name(LOGS_FILE), e);
            }
        }
    }

    pub fn logs_of(&self, who: &str) -> Vec<RunEvent> {
        self.logs.lock().ok().and_then(|l| l.get(who).cloned()).unwrap_or_default()
    }

    pub fn reset(&self) {
        if let Ok(mut l) = self.logs.lock() {
            l.clear();
        }
        if let Ok(mut u) = self.user_inbox.lock() {
            u.clear();
        }
        if let Ok(mut f) = self.pending_files.lock() {
            f.clear();
        }
    }
}

impl Default for TeamHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_is_cumulative_per_session_and_old_records_are_repaired() {
        let mut seen = None;
        assert_eq!(turn_cost(&mut seen, false, 12.0), 12.0, "처음 본 세션은 그대로");
        assert_eq!(turn_cost(&mut seen, true, 12.5), 0.5, "이어 간 세션은 늘어난 만큼만");
        assert_eq!(turn_cost(&mut seen, false, 3.0), 3.0, "새 세션");
        assert_eq!(turn_cost(&mut seen, true, 1.0), 1.0, "누적값이 줄었으면 새 세션으로 본다");

        // 누적값을 그대로 더해 둔 예전 기록
        let mut s = TeamState::default();
        let u = |cost: f64| Usage { output: 10, cost_usd: cost, ..Usage::default() };
        for (from, cost) in [("리더", 10.0), ("코어", 40.0), ("리더", 10.5), ("코어", 43.0), ("리더", 11.0)] {
            let id = s.push(from, None, MsgKind::Say, "x");
            s.messages.iter_mut().find(|m| m.id == id).unwrap().usage = Some(u(cost));
        }
        s.leader_usage = u(31.5);
        s.members.push(Member { name: "코어".into(), role: "worker".into(), can_write: true, color: 1, status: MemberStatus::Idle, task: String::new(), turns: 2, session: None, inbox: vec![], container: String::new(), usage: u(83.0), turn_started: None, cost_seen: None });
        s.repair_costs();
        assert_eq!((s.leader_usage.cost_usd, s.leader_cost_seen), (11.0, Some(11.0)));
        assert_eq!((s.members[0].usage.cost_usd, s.members[0].cost_seen), (43.0, Some(43.0)));
        assert_eq!(s.messages.iter().map(|m| m.usage.unwrap().cost_usd).collect::<Vec<_>>(), [10.0, 40.0, 0.5, 3.0, 0.5]);
        assert_eq!(s.total_usage().cost_usd, 54.0);
        s.repair_costs();
        assert_eq!(s.total_usage().cost_usd, 54.0, "두 번 고치지 않는다");
    }

    #[test]
    fn message_ids_increase() {
        let mut s = TeamState::default();
        assert_eq!(s.push("리더", None, MsgKind::Say, "a"), 1);
        assert_eq!(s.push("나", Some("리더"), MsgKind::User, "b"), 2);
        assert_eq!(s.messages[1].to.as_deref(), Some("리더"));
    }

    #[test]
    fn logs_survive_restart_and_runs_are_archived() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team").join(STATE_FILE);
        let h = TeamHandle::open(path.clone());
        h.update(|s| {
            s.phase = TeamPhase::Review;
            s.goal = "첫 목표".into();
            s.started = Some(100);
            s.round = 2;
            s.push("나", Some("리더"), MsgKind::User, "첫 목표");
        });
        h.push_log(&RunEvent { task: "로더 담당".into(), kind: "tool", text: "$ cargo test".into() });
        h.push_log(&RunEvent { task: "로더 담당".into(), kind: "text", text: "테스트 통과".into() });

        // 다시 켜도 팀원별 기록이 남는다
        let h2 = TeamHandle::open(path.clone());
        let log = h2.logs_of("로더 담당");
        assert_eq!(log.len(), 2);
        assert_eq!((log[0].kind, log[1].text.as_str()), ("tool", "테스트 통과"));

        // 새로 시작하면 지난 실행으로 옮겨지고 목록에서 다시 열 수 있다
        h2.archive();
        assert!(!path.exists());
        let hist = list_history(&history_dir(&path).unwrap());
        assert_eq!(hist.len(), 1);
        assert_eq!((hist[0].id.as_str(), hist[0].goal.as_str(), hist[0].rounds), ("100", "첫 목표", 2));
        let old = history_dir(&path).unwrap().join("100");
        assert_eq!(read_state(&old.join(STATE_FILE)).unwrap().messages.len(), 1);
        assert_eq!(read_logs(&old.join(LOGS_FILE))["로더 담당"].len(), 2);
        assert!(valid_history_id("100") && valid_history_id("100-2") && !valid_history_id("../x"));
    }

    #[test]
    fn saved_team_reopens_as_stopped_with_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team").join("state.json");
        let h = TeamHandle::open(path.clone());
        h.update(|s| {
            s.phase = TeamPhase::Running;
            s.goal = "디컴파일러".into();
            s.round = 3;
            s.leader_session = Some("lead-1".into());
            s.members.push(Member {
                name: "로더 담당".into(),
                role: "developer".into(),
                can_write: true,
                color: 1,
                status: MemberStatus::Working,
                task: "loader".into(),
                turns: 2,
                session: Some("m-1".into()),
                inbox: vec!["IR 담당: 타입 바꿈".into()],
                container: "team-abc-m1".into(),
                usage: Usage { output: 10, ..Usage::default() },
                turn_started: None,
                cost_seen: None,
            });
        });
        // 앱이 다시 켜진 것처럼 파일에서 되살린다
        let s = TeamHandle::open(path).snapshot();
        assert_eq!(s.phase, TeamPhase::Review, "일하던 팀은 멈춤으로 돌아온다");
        assert_eq!(s.round, 3);
        assert_eq!(s.leader_session.as_deref(), Some("lead-1"));
        let m = &s.members[0];
        assert_eq!((m.session.as_deref(), m.container.as_str(), m.status), (Some("m-1"), "team-abc-m1", MemberStatus::Idle));
        assert_eq!(m.inbox.len(), 1);
        assert!(s.messages.last().unwrap().text.contains("이어서 하기"));
    }

    #[test]
    fn member_session_and_inbox_not_serialized() {
        let m = Member {
            name: "로더 담당".into(),
            role: "developer".into(),
            can_write: true,
            color: 1,
            status: MemberStatus::Idle,
            task: String::new(),
            turns: 0,
            session: Some("secret-session".into()),
            inbox: vec!["x".into()],
            container: "team-1-m1".into(),
            usage: Usage::default(),
            turn_started: None,
            cost_seen: None,
        };
        let json = serde_json::to_string(&m).unwrap();
        assert!(!json.contains("secret-session") && !json.contains("\"x\""));
        // 컨테이너 ID는 비밀이 아니고, 작업 컨테이너 탭이 팀원 이름을 붙이는 데 쓴다
        assert!(json.contains("team-1-m1"));
        // 컨테이너 ID가 없던 예전 기록도 읽힌다
        let old: Member = serde_json::from_str(r#"{"name":"a","role":"worker","can_write":true,"color":1,"status":"limited","task":"","turns":0}"#).unwrap();
        assert_eq!((old.container.as_str(), old.status), ("", MemberStatus::Limited));
    }
}
