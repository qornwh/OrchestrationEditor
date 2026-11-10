//! 팀 실행 루프. 한 라운드 = 리더 턴 → (리더가 맡긴) 팀원 턴들.
//!
//! ```text
//! 실행 환경 준비 → 라운드 1: 리더가 상황 판단·지시 → 팀원들이 동시에 작업·보고·메시지
//!                → 라운드 2: 리더가 보고와 메시지를 보고 다음 지시 → …
//!                → 리더가 끝났다고 판단 → 리뷰 담당이 확인 → 통과하면 결과 확인 단계
//! ```
//! 팀원이 고친 파일은 턴이 끝날 때 팀 작업본(임시 사본)에 합친다. 다음 턴에는 모두가 그 작업본에서 시작한다.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::protocol::{self, LEADER, LeaderTurn, MemberTurn, RosterLine, SYSTEM, USER};
use super::{Member, MemberStatus, MsgKind, TeamHandle, TeamPhase, TeamState};
use crate::credentials::CredentialStore;
use crate::docker::spec::{AGENT_HOME_DIR, WORKSPACE_DIR};
use crate::docker::{DockerManager, ResourceLimits, TaskContainerSpec, TaskId};
use crate::knowledge::Store;
use crate::run::engine::{self, ClaudeOptions, RunContext};
use crate::run::plan::PlanTask;
use crate::run::{RunError, RunEvent, agent_home_files, parse_name_status};
use crate::settings::project::{ProjectSettings, parse_memory};

/// 한 번에 투입할 수 있는 팀원 수 상한 (컨테이너·비용 보호)
const MAX_MEMBERS: usize = 10;
/// 리더 한 턴의 시간 제한(분)
const LEADER_MINUTES: u32 = 15;
/// 보고를 리더에게 전할 때 자르는 길이
const REPORT_CHARS: usize = 2000;
const GIT: &str = "git -c user.name=OrchestrationEditor -c user.email=agent@orchestration.local -c core.quotepath=off";

/// 백그라운드 루프가 가질 수 있게 모두 소유한 실행 재료
#[derive(Clone)]
pub struct TeamDriver {
    pub project_dir: PathBuf,
    pub data_dir: PathBuf,
    pub staging: PathBuf,
    pub credentials: CredentialStore,
    pub docker: DockerManager,
    pub goal: String,
    pub max_rounds: u32,
    pub max_parallel: u32,
    pub member_minutes: u32,
    pub notify: Arc<dyn Fn(&TeamState) + Send + Sync>,
    pub log: Arc<dyn Fn(RunEvent) + Send + Sync>,
}

impl TeamDriver {
    fn ctx(&self) -> RunContext<'_> {
        RunContext { project_dir: &self.project_dir, data_dir: &self.data_dir, credentials: &self.credentials, docker: &self.docker }
    }
}

/// 프로젝트 경로로 만든 짧은 해시 (두 프로젝트가 동시에 돌아도 컨테이너 이름이 겹치지 않게)
pub fn project_key(project_dir: &Path) -> String {
    let key = project_dir.to_string_lossy().to_lowercase();
    let h = key.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{:06x}", (h as u32) & 0xff_ffff)
}

pub fn leader_container(project_dir: &Path) -> String {
    format!("team-{}-lead", project_key(project_dir))
}

pub fn member_container(project_dir: &Path, index: usize) -> String {
    format!("team-{}-m{index}", project_key(project_dir))
}

/// 팀 작업본 위치: 앱 데이터/runs/<프로젝트 해시>/team/workspace
pub fn staging_dir(data_dir: &Path, project_dir: &Path) -> PathBuf {
    data_dir.join("runs").join(project_key(project_dir)).join("team").join("workspace")
}

// ---- 컨테이너 ----

/// 팀원(또는 리더) 컨테이너를 처음 한 번 만들고, 역할에 맞는 지식 문서를 넣는다.
/// Claude 세션 기록은 /home/agent 볼륨에 남으므로 다음 턴에 `--resume`으로 이어 갈 수 있다.
/// 컨테이너가 멈춰 있으면(중지·앱 재시작·반영 후) **볼륨은 남기고** 컨테이너만 다시 만든다.
/// 그래야 "이어서 하기"에서 같은 세션을 이어 갈 수 있다.
async fn ensure_container(d: &TeamDriver, tid: &TaskId, settings: &ProjectSettings, image: &str, role: &str) -> Result<(), RunError> {
    if let Some(c) = d.docker.find_task(tid).await? {
        if c.state == "running" {
            return Ok(());
        }
    }
    d.docker.remove_task(tid, false).await?;
    let mut spec = TaskContainerSpec::new(tid.clone(), image.to_string());
    spec.limits = ResourceLimits {
        memory_bytes: parse_memory(&settings.environment.memory).unwrap_or(4 * 1024 * 1024 * 1024),
        nano_cpus: (settings.environment.cpus.max(0.5) * 1e9) as i64,
        ..ResourceLimits::default()
    };
    d.docker.create_task(&spec).await?;
    let store = Store::new(&d.project_dir, &d.data_dir);
    d.docker.upload_tar(tid, AGENT_HOME_DIR, engine::files_tar(&agent_home_files(&store, role))?).await?;
    Ok(())
}

/// 턴 시작: 컨테이너 작업 폴더를 팀 작업본과 똑같이 맞추고, 비교 기준점(turnbase)을 찍는다.
async fn sync_workspace(d: &TeamDriver, tid: &TaskId, tar: Vec<u8>) -> Result<(), RunError> {
    engine::sh(&d.docker, tid, &format!("cd {WORKSPACE_DIR} && find . -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {{}} +"), 120).await?;
    d.docker.upload_tar(tid, WORKSPACE_DIR, tar).await?;
    let r = engine::sh(
        &d.docker,
        tid,
        &format!("cd {WORKSPACE_DIR} && (test -d .git || git init -q) && {GIT} add -A && {GIT} commit -q --allow-empty -m sync && git tag -f turnbase >/dev/null"),
        120,
    )
    .await?;
    if r.exit_code != Some(0) {
        return Err(RunError::Invalid(format!("작업 폴더를 맞추지 못했습니다: {}", r.stderr.trim())));
    }
    Ok(())
}

/// 팀 작업본의 파일별 해시 (같은 라운드의 충돌을 알아내려고 턴 시작 때 찍어 둔다)
fn snapshot_hashes(staging: &Path) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for rel in engine::list_files(staging).unwrap_or_default() {
        if let Ok(data) = std::fs::read(staging.join(&rel)) {
            out.insert(rel, hash_bytes(&data));
        }
    }
    out
}

fn hash_bytes(data: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    h.finish()
}

// ---- 팀원 한 턴 ----

struct MemberJob {
    name: String,
    role: String,
    can_write: bool,
    task: String,
    inbox: Vec<String>,
    first: bool,
    final_check: bool,
    session: Option<String>,
    container: String,
    team: Vec<String>,
}

struct MemberOutcome {
    name: String,
    body: String,
    actions: protocol::MemberActions,
    merged: Vec<String>,
    conflicts: Vec<String>,
    tools: Vec<String>,
    session: Option<String>,
    error: Option<String>,
    /// 사용량 한도에 걸렸으면 그 안내 (팀 전체를 멈춘다)
    limit: Option<String>,
    /// 턴이 중간에 끊겼는데 거기까지의 변경을 합쳤는지
    partial: bool,
    /// 다른 팀원이 먼저 바꿨지만 이 팀원 것으로 덮어쓴 잠금 파일
    lock_overwritten: Vec<String>,
}

/// 의존성 잠금 파일인지. 여러 팀원이 같은 라운드에 고쳐도 빌드 도구가 다시 만들 수 있어 충돌로 빼지 않는다.
fn is_lock_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "poetry.lock" | "uv.lock" | "Pipfile.lock" | "go.sum" | "composer.lock" | "Gemfile.lock"
    )
}

/// Claude 한 턴. 이어 가려던 세션을 찾지 못하면(볼륨이 지워진 경우) 처음 턴용 프롬프트로 새 세션을 연다.
/// `prompt(first)`: first가 true면 처음 턴용(목표·규칙 전체), false면 이어 가는 턴용 프롬프트.
#[allow(clippy::too_many_arguments)]
async fn claude_turn(
    d: &TeamDriver,
    tid: &TaskId,
    prompt: impl Fn(bool) -> String,
    session: Option<&str>,
    minutes: u32,
    label: &str,
    read_only: bool,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Result<engine::ClaudeResult, RunError> {
    let r = engine::run_claude_with(&d.ctx(), tid, prompt(session.is_none()), minutes, label, ClaudeOptions { resume: session, read_only }, emit).await?;
    if session.is_some() && r.exit_code != Some(0) && crate::run::resume_missing(&r.errors) {
        emit(RunEvent { task: label.to_string(), kind: "info", text: "이전 대화를 찾지 못해 새 세션으로 시작합니다".into() });
        return engine::run_claude_with(&d.ctx(), tid, prompt(true), minutes, label, ClaudeOptions { resume: None, read_only }, emit).await;
    }
    Ok(r)
}

async fn member_turn(h: &TeamHandle, d: &TeamDriver, job: MemberJob, settings: &ProjectSettings, image: &str) -> MemberOutcome {
    let mut out = MemberOutcome {
        name: job.name.clone(),
        body: String::new(),
        actions: Default::default(),
        merged: vec![],
        conflicts: vec![],
        tools: vec![],
        session: job.session.clone(),
        error: None,
        limit: None,
        partial: false,
        lock_overwritten: vec![],
    };
    let result: Result<(), RunError> = async {
        let tid = TaskId::parse(&job.container)?;
        ensure_container(d, &tid, settings, image, &job.role).await?;
        let (tar, before) = {
            let _g = h.staging_lock.lock().await;
            (engine::project_tar(&d.staging)?, snapshot_hashes(&d.staging))
        };
        sync_workspace(d, &tid, tar).await?;

        let prompt = |first: bool| {
            protocol::member_prompt(&MemberTurn {
                name: &job.name,
                role: &job.role,
                can_write: job.can_write,
                goal: &d.goal,
                task: &job.task,
                team: &job.team,
                inbox: &job.inbox,
                first: first || job.first,
                final_check: job.final_check,
            })
        };
        let log = d.log.clone();
        let label = job.name.clone();
        let mut tools = Vec::new();
        let mut emit = |e: RunEvent| {
            if e.kind == "tool" && tools.len() < 40 {
                tools.push(e.text.clone());
            }
            h.push_log(&e);
            log(e);
        };
        let r = claude_turn(d, &tid, prompt, job.session.as_deref(), d.member_minutes, &label, !job.can_write || job.final_check, &mut emit).await?;
        out.tools = tools;
        out.session = r.session_id.clone().or(job.session.clone());
        // 시간 초과면 컨테이너는 살려 두고 Claude 프로세스만 끈다 (거기까지 고친 파일을 꺼내 중간 저장하려고).
        // 프로세스를 끄지 못하면 컨테이너째 멈추고 중간 저장은 건너뛴다.
        let mut container_alive = true;
        if r.timed_out {
            let killed = engine::sh(&d.docker, &tid, "pkill -f '[c]laude' ; sleep 1 ; true", 30).await.map(|x| x.exit_code == Some(0)).unwrap_or(false);
            if !killed {
                let _ = d.docker.kill_task(&tid).await;
                container_alive = false;
            }
            out.error = Some(format!("{}분 안에 끝나지 않아 멈췄습니다", d.member_minutes));
        } else if let Some(l) = r.usage_limit() {
            out.error = Some(format!("사용량 한도에 걸려 일을 마치지 못했습니다 ({l})"));
            out.limit = Some(l);
        } else if r.exit_code != Some(0) {
            out.error = Some(format!("Claude가 오류로 끝났습니다 ({})", r.error_summary()));
        }
        let (body, actions) = protocol::parse_member(&r.report);
        out.body = body;
        out.actions = actions;

        // 고친 파일을 팀 작업본에 합친다 (쓰기 가능한 팀원).
        // 한도·시간 초과·오류로 중간에 끊긴 턴도 거기까지 고친 파일은 **중간 저장**으로 합친다.
        // 그러지 않으면 다음 턴 시작 때 작업 폴더를 작업본으로 다시 맞추면서 그 작업이 사라진다.
        // 덜 된 코드일 수 있다는 것은 리더에게 알리고(record_outcome), 마무리는 리더가 다시 맡긴다.
        out.partial = out.error.is_some();
        if job.can_write && !job.final_check && container_alive {
            let names = engine::sh(&d.docker, &tid, &format!("cd {WORKSPACE_DIR} && {GIT} add -A && {GIT} diff --cached --name-status turnbase"), 60).await?;
            let any = PlanTask { owns: vec!["**".into()], ..Default::default() };
            let changed = parse_name_status(&names.stdout, &any, &settings.policy.protected);
            let _g = h.staging_lock.lock().await;
            let now = snapshot_hashes(&d.staging);
            let mut mergeable = Vec::new();
            for f in &changed {
                if f.protected {
                    out.conflicts.push(format!("{} (보호 경로라 합치지 않음)", f.path));
                } else if now.get(&f.path) != before.get(&f.path) && is_lock_file(&f.path) {
                    // 잠금 파일(Cargo.lock 등)은 의존성을 바꾼 팀원마다 같이 바뀐다. 건너뛰면 새 의존성이
                    // 빠진 채 남으므로 나중 것으로 덮어쓰고, 빌드 도구가 다음 빌드 때 다시 맞추게 한다.
                    out.lock_overwritten.push(f.path.clone());
                    mergeable.push(f);
                } else if now.get(&f.path) != before.get(&f.path) {
                    // 이 팀원이 일하는 동안 다른 팀원이 같은 파일을 먼저 합쳤다
                    out.conflicts.push(format!("{} (같은 라운드에 다른 팀원도 고침)", f.path));
                } else {
                    mergeable.push(f);
                }
            }
            out.merged = engine::copy_out(&d.ctx(), &tid, &mergeable, &d.staging).await?;
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        out.error = Some(e.to_string());
    }
    out
}

// ---- 루프 ----

fn notify(h: &TeamHandle, d: &TeamDriver, f: impl FnOnce(&mut TeamState)) {
    let s = h.update(f);
    (d.notify)(&s);
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// 사람의 말을 꺼내 대화와 리더 우편함에 넣는다.
fn take_user_messages(h: &TeamHandle) -> Vec<String> {
    h.user_inbox.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

/// 멈췄던 팀을 다시 시작할 때 리더에게 주는 요약.
/// 리더 세션이 살아 있으면 앞의 대화를 기억하지만, 세션을 잃었을 수도 있으니 늘 함께 준다.
fn resume_brief(s: &TeamState) -> String {
    let mut b = String::from("팀이 멈췄다가 다시 시작합니다.");
    if let Some(l) = &s.limit {
        b.push_str(&format!(" 멈춘 이유: 사용량 한도 ({l})."));
    } else if let Some(m) = s.messages.iter().rev().find(|m| m.kind == MsgKind::System) {
        b.push_str(&format!(" 마지막 안내: {}.", truncate(&m.text, 200)));
    }
    b.push_str(" 팀 작업본에는 지금까지 합친 결과가 그대로 있습니다. 마치지 못한 일은 다시 맡기세요.\n지금까지의 대화 (최근 것부터 거꾸로가 아니라 순서대로):");
    let skip = s.messages.len().saturating_sub(30);
    for m in &s.messages[skip..] {
        let to = m.to.as_deref().map(|t| format!(" → {t}")).unwrap_or_default();
        b.push_str(&format!("\n- {}{to}: {}", m.from, truncate(&m.text.replace('\n', " "), 300)));
    }
    if !s.members.is_empty() {
        b.push_str("\n팀원 마지막 상태:");
        for m in &s.members {
            let st = match m.status {
                MemberStatus::Failed => "지난 턴 실패",
                MemberStatus::Working => "일하다 멈춤",
                MemberStatus::Idle => "쉬는 중",
            };
            b.push_str(&format!("\n- {}({}) {st}, 마지막 일: {}", m.name, m.role, truncate(&m.task, 200)));
        }
    }
    b
}

/// 팀 루프. `resume`이 true면 멈췄던 팀을 그대로(팀원·대화·작업본·세션) 다음 라운드부터 이어 간다.
pub async fn drive(h: Arc<TeamHandle>, d: TeamDriver, resume: bool) {
    let finish_with = |h: &TeamHandle, d: &TeamDriver, note: Option<String>, limit: Option<String>| {
        let review = engine::compare(&d.staging, &d.project_dir, &engine::load_settings(&d.project_dir).map(|s| s.policy.protected).unwrap_or_default());
        notify(h, d, |s| {
            if let Some(n) = note {
                s.push(SYSTEM, None, MsgKind::System, n);
            }
            if let Some(l) = limit {
                s.push(SYSTEM, None, MsgKind::System, format!("사용량 한도에 걸려 멈췄습니다 ({l}). 한도가 풀리면 '이어서 하기'를 누르세요"));
                s.limit = Some(l);
            }
            s.preparing = false;
            s.leader_working = false;
            for m in &mut s.members {
                if m.status == MemberStatus::Working {
                    m.status = MemberStatus::Idle;
                }
            }
            s.ended = Some(crate::run::session::now());
            s.stopped = h.cancel.load(Ordering::SeqCst);
            s.question = None;
            s.phase = TeamPhase::Review;
            match review {
                Ok(r) => s.review = r,
                Err(e) => s.message = Some(format!("결과를 비교하지 못했습니다: {e}")),
            }
        });
    };

    // 처음 시작이면 준비 실패 때 목표 입력으로 돌아가고, 이어서 하던 중이면 결과 확인 단계로 돌아간다
    let bail = |h: &TeamHandle, d: &TeamDriver, msg: String| {
        if resume { finish_with(h, d, Some(msg), None) } else { fail(h, d, msg) }
    };

    // 0. 실행 환경
    notify(&h, &d, |s| s.preparing = true);
    let settings = match engine::load_settings(&d.project_dir) {
        Ok(s) => s,
        Err(e) => return bail(&h, &d, e.to_string()),
    };
    let image = {
        let log = d.log.clone();
        let hh = h.clone();
        let mut emit = move |text: String| {
            let e = RunEvent { task: "환경".into(), kind: "info", text };
            hh.push_log(&e);
            log(e);
        };
        match engine::ensure_env(&d.ctx(), &settings, &mut emit).await {
            Ok(i) => i,
            Err(e) => return bail(&h, &d, format!("실행 환경을 준비하지 못했습니다: {e}")),
        }
    };

    let roles: Vec<(String, bool)> = settings.roles.iter().map(|r| (r.name.clone(), r.can_write)).collect();
    let reviewer_role = roles.iter().find(|(_, w)| !*w).map(|(r, _)| r.clone());
    let leader_tid = match TaskId::parse(&leader_container(&d.project_dir)) {
        Ok(t) => t,
        Err(e) => return bail(&h, &d, e.to_string()),
    };

    // 이어서 하기: 멈춘 라운드 다음부터, 앱 설정의 라운드 수만큼 더 돈다
    let before = h.snapshot();
    let start_round = if resume { before.round } else { 0 };
    let last_round = start_round + d.max_rounds;
    let mut leader_session: Option<String> = if resume { before.leader_session.clone() } else { None };
    let mut leader_inbox: Vec<String> = if resume { vec![format!("{SYSTEM}: {}", resume_brief(&before))] } else { vec![] };
    notify(&h, &d, |s| {
        s.preparing = false;
        s.max_rounds = last_round;
        s.limit = None;
    });
    let mut changed_this_round: Vec<String> = vec![];
    let mut idle_rounds = 0;

    // 마지막 라운드 다음에 리더 턴을 한 번 더 둔다 (마무리 판단). 이 턴이 없으면 마지막 라운드의
    // 팀원 결과를 리더가 보지 못하고, 끝내기·최종 확인 없이 라운드 한도로만 멈춘다.
    let mut wrapped = false;
    for round in start_round + 1..=last_round + 1 {
        if h.cancel.load(Ordering::SeqCst) {
            break;
        }
        let wrap_up = round > last_round;
        wrapped = wrap_up;
        for u in take_user_messages(&h) {
            leader_inbox.push(format!("{USER}: {u}"));
        }

        // 1. 리더 턴 (읽기 전용, 세션을 이어 가며 앞의 대화를 기억한다)
        notify(&h, &d, |s| {
            s.round = round;
            s.leader_working = true;
        });
        let snapshot = h.snapshot();
        let roster: Vec<RosterLine> = snapshot
            .members
            .iter()
            .map(|m| RosterLine { name: &m.name, role: &m.role, status: if m.status == MemberStatus::Failed { "지난 턴 실패" } else { "쉬는 중" } })
            .collect();
        let inbox_now = std::mem::take(&mut leader_inbox);
        let changed_now = std::mem::take(&mut changed_this_round);
        let prompt = |first: bool| {
            protocol::leader_prompt(&LeaderTurn {
                goal: &d.goal,
                roles: &roles,
                roster: &roster,
                inbox: &inbox_now,
                changed: &changed_now,
                round,
                max_rounds: last_round,
                max_parallel: d.max_parallel,
                wrap_up,
                first,
            })
        };
        let leader_result = async {
            ensure_container(&d, &leader_tid, &settings, &image, "leader").await?;
            let tar = {
                let _g = h.staging_lock.lock().await;
                engine::project_tar(&d.staging)?
            };
            sync_workspace(&d, &leader_tid, tar).await?;
            let log = d.log.clone();
            let hh = h.clone();
            let mut emit = move |e: RunEvent| {
                hh.push_log(&e);
                log(e);
            };
            claude_turn(&d, &leader_tid, prompt, leader_session.as_deref(), LEADER_MINUTES, LEADER, true, &mut emit).await
        }
        .await;
        notify(&h, &d, |s| s.leader_working = false);
        let leader_out = match leader_result {
            Ok(r) if !r.timed_out => r,
            Ok(_) => return finish_with(&h, &d, Some(format!("리더가 {LEADER_MINUTES}분 안에 답하지 않아 멈췄습니다")), None),
            Err(e) => return finish_with(&h, &d, Some(format!("리더 턴이 실패했습니다: {e}")), None),
        };
        leader_session = leader_out.session_id.clone().or(leader_session);
        let kept = leader_session.clone();
        notify(&h, &d, |s| s.leader_session = kept);
        if h.cancel.load(Ordering::SeqCst) {
            break;
        }
        // 한도·오류로 끝난 턴은 "JSON 없음"으로 세지 않고 바로 멈춘다. 이어서 하면 리더가 대화 요약을 다시 받는다
        if let Some(l) = leader_out.usage_limit() {
            return finish_with(&h, &d, None, Some(l));
        }
        if leader_out.exit_code != Some(0) {
            return finish_with(&h, &d, Some(format!("리더의 Claude가 오류로 끝났습니다 ({}). '이어서 하기'로 다시 시도할 수 있습니다", leader_out.error_summary())), None);
        }
        let (said, decision) = protocol::parse_leader(&leader_out.report);
        notify(&h, &d, |s| {
            if !said.is_empty() {
                s.push(LEADER, None, MsgKind::Say, said.clone());
            }
        });
        let Some(decision) = decision else {
            leader_inbox.push(format!("{SYSTEM}: 응답 끝에 정해진 JSON 블록이 없어 지시를 읽지 못했습니다. 형식에 맞춰 다시 답하세요."));
            idle_rounds += 1;
            if idle_rounds >= 2 {
                return finish_with(&h, &d, Some("리더의 지시를 두 번 연속 읽지 못해 멈췄습니다".into()), None);
            }
            continue;
        };

        // 2. 사람에게 물을 것이 있으면 답을 기다린다 (마무리 턴에서는 기다리지 않고 질문만 남긴다)
        let ask = decision.ask_user.filter(|q| !q.trim().is_empty());
        if wrap_up {
            if let Some(q) = &ask {
                notify(&h, &d, |s| {
                    s.push(LEADER, Some(USER), MsgKind::Say, format!("(이어서 하기 전에 정해 주세요) {q}"));
                });
            }
        } else if let Some(q) = ask {
            notify(&h, &d, |s| {
                s.push(LEADER, Some(USER), MsgKind::Question, q.clone());
                s.question = Some(q.clone());
                s.phase = TeamPhase::WaitingUser;
            });
            loop {
                if h.cancel.load(Ordering::SeqCst) {
                    break;
                }
                if h.user_inbox.lock().map(|v| !v.is_empty()).unwrap_or(false) {
                    break;
                }
                h.wake.notified().await;
            }
            notify(&h, &d, |s| {
                s.question = None;
                s.phase = TeamPhase::Running;
            });
            continue;
        }

        // 3. 끝났다고 하면 리뷰 담당이 직접 확인한다
        if decision.finish {
            let Some(rrole) = reviewer_role.clone() else {
                return finish_with(&h, &d, Some("읽기 전용(리뷰) 역할이 없어 리더 판단으로 끝냅니다".into()), None);
            };
            let name = h
                .snapshot()
                .members
                .iter()
                .find(|m| m.role == rrole)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| "리뷰 담당".to_string());
            let job = match make_job(&h, &d, &name, &rrole, &roles, "목표를 이뤘는지 최종 확인", true) {
                Ok(j) => j,
                Err(e) => return finish_with(&h, &d, Some(e), None),
            };
            notify(&h, &d, |s| {
                s.push(LEADER, Some(&name), MsgKind::Assign, "목표를 이뤘는지 최종 확인해 주세요");
            });
            let out = member_turn(&h, &d, job, &settings, &image).await;
            let passed = out.actions.verdict.as_deref() == Some("pass") && out.error.is_none();
            record_outcome(&h, &d, &out, &mut leader_inbox);
            if let Some(l) = out.limit.clone() {
                // 한도 때문에 확인을 못 한 것이지 실패가 아니다. 이어서 하면 리더가 다시 확인을 맡긴다
                return finish_with(&h, &d, None, Some(l));
            }
            notify(&h, &d, |s| {
                s.push(&name, Some(LEADER), MsgKind::Verdict, if passed { "최종 확인 통과" } else { "최종 확인 통과하지 못함" });
            });
            if passed {
                return finish_with(&h, &d, None, None);
            }
            if wrap_up {
                return finish_with(&h, &d, Some("최종 확인을 통과하지 못해 멈췄습니다. 리뷰 보고를 보고 '이어서 하기'로 고치게 하세요".into()), None);
            }
            leader_inbox.push(format!("{name}: 최종 확인을 통과하지 못했습니다. 위 보고를 보고 남은 일을 정하세요."));
            continue;
        }

        if wrap_up {
            return finish_with(&h, &d, Some(format!("{last_round} 라운드를 다 썼고, 리더는 아직 끝나지 않았다고 판단했습니다. 결과를 확인하거나 '이어서 하기'로 더 진행하세요")), None);
        }
        if decision.assign.is_empty() {
            idle_rounds += 1;
            if idle_rounds >= 2 {
                return finish_with(&h, &d, Some("리더가 두 라운드 연속 아무 일도 맡기지 않아 멈췄습니다".into()), None);
            }
            leader_inbox.push(format!("{SYSTEM}: 맡긴 일이 없습니다. 다음에 할 일을 맡기거나, 끝났으면 finish를 true로 하세요."));
            continue;
        }
        idle_rounds = 0;

        // 4. 팀원에게 맡긴다 (한 라운드 최대 max_parallel명씩 동시에)
        let mut jobs = Vec::new();
        for a in &decision.assign {
            match make_job(&h, &d, a.member.trim(), a.role.trim(), &roles, &a.task, false) {
                Ok(job) => {
                    notify(&h, &d, |s| {
                        s.push(LEADER, Some(&job.name), MsgKind::Assign, a.task.clone());
                        if let Some(m) = s.member_mut(&job.name) {
                            m.status = MemberStatus::Working;
                            m.task = a.task.clone();
                        }
                    });
                    jobs.push(job);
                }
                Err(e) => {
                    notify(&h, &d, |s| {
                        s.push(SYSTEM, Some(LEADER), MsgKind::System, e.clone());
                    });
                    leader_inbox.push(format!("{SYSTEM}: {e}"));
                }
            }
        }
        let mut limit: Option<String> = None;
        let mut pending = jobs.into_iter();
        loop {
            let batch: Vec<MemberJob> = pending.by_ref().take(d.max_parallel.max(1) as usize).collect();
            if batch.is_empty() {
                break;
            }
            let mut set = tokio::task::JoinSet::new();
            for job in batch {
                let (hh, dd, ss, ii) = (h.clone(), d.clone(), settings.clone(), image.clone());
                set.spawn(async move { member_turn(&hh, &dd, job, &ss, &ii).await });
            }
            while let Some(res) = set.join_next().await {
                let Ok(out) = res else { continue };
                changed_this_round.extend(out.merged.iter().cloned());
                record_outcome(&h, &d, &out, &mut leader_inbox);
                limit = limit.or(out.limit.clone());
            }
            // 한도에 걸리면 같은 계정의 다른 팀원도 곧 걸리므로 다음 묶음은 띄우지 않는다
            if h.cancel.load(Ordering::SeqCst) || limit.is_some() {
                break;
            }
        }
        // 아직 시작하지 못한 일은 "대기"로 돌려놓는다 (이어서 하면 리더가 다시 맡긴다)
        let not_started: Vec<MemberJob> = pending.collect();
        if !not_started.is_empty() {
            notify(&h, &d, |s| {
                for j in not_started {
                    if let Some(m) = s.member_mut(&j.name) {
                        m.status = MemberStatus::Idle;
                        m.turns = m.turns.saturating_sub(1);
                        // 꺼내 두었던 받은 메시지를 되돌린다
                        let mut inbox = j.inbox;
                        inbox.append(&mut m.inbox);
                        m.inbox = inbox;
                    }
                }
            });
        }
        if let Some(l) = limit {
            return finish_with(&h, &d, None, Some(l));
        }
    }

    let note = if h.cancel.load(Ordering::SeqCst) {
        Some("사람이 중지했습니다".to_string())
    } else if wrapped || h.snapshot().round >= last_round {
        Some(format!("{last_round} 라운드까지 돌아 멈췄습니다. 결과를 확인하거나 '이어서 하기'로 더 진행하세요"))
    } else {
        None
    };
    finish_with(&h, &d, note, None);
}

fn fail(h: &TeamHandle, d: &TeamDriver, message: String) {
    notify(h, d, |s| {
        s.preparing = false;
        s.phase = TeamPhase::Idle;
        s.message = Some(message);
    });
}

/// 리더가 부른 팀원을 찾거나 새로 투입하고, 이번 턴의 일거리를 만든다.
fn make_job(h: &TeamHandle, d: &TeamDriver, name: &str, role: &str, roles: &[(String, bool)], task: &str, final_check: bool) -> Result<MemberJob, String> {
    if name.is_empty() || name == LEADER || name == USER || name == SYSTEM {
        return Err(format!("팀원 이름 '{name}'은(는) 쓸 수 없습니다"));
    }
    let mut result = Err(String::new());
    h.update(|s| {
        if s.member_mut(name).is_none() {
            let Some((r, w)) = roles.iter().find(|(r, _)| r == role) else {
                result = Err(format!("'{name}'의 역할 '{role}'이(가) 프로젝트 설정에 없어 투입하지 못했습니다"));
                return;
            };
            if s.members.len() >= MAX_MEMBERS {
                result = Err(format!("팀원은 최대 {MAX_MEMBERS}명까지입니다. 기존 팀원에게 맡기세요"));
                return;
            }
            let index = s.members.len() + 1;
            s.members.push(Member {
                name: name.to_string(),
                role: r.clone(),
                can_write: *w,
                color: index as u8,
                status: MemberStatus::Idle,
                task: String::new(),
                turns: 0,
                session: None,
                inbox: vec![],
                container: member_container(&d.project_dir, index),
            });
            s.push(SYSTEM, None, MsgKind::System, format!("{name}({r})이(가) 팀에 들어왔습니다"));
        }
        let team: Vec<String> = s.members.iter().map(|m| m.name.clone()).filter(|n| n != name).collect();
        let m = s.member_mut(name).expect("just ensured");
        m.turns += 1;
        result = Ok(MemberJob {
            name: m.name.clone(),
            role: m.role.clone(),
            can_write: m.can_write,
            task: task.to_string(),
            inbox: std::mem::take(&mut m.inbox),
            first: m.session.is_none(),
            final_check,
            session: m.session.clone(),
            container: m.container.clone(),
            team,
        });
    });
    (d.notify)(&h.snapshot());
    result
}

/// 팀원 턴의 결과를 대화·우편함·팀원 상태에 남긴다.
fn record_outcome(h: &TeamHandle, d: &TeamDriver, out: &MemberOutcome, leader_inbox: &mut Vec<String>) {
    let report = if out.body.is_empty() { "(보고 없음)".to_string() } else { out.body.clone() };
    leader_inbox.push(format!("{} 보고: {}", out.name, truncate(&report, REPORT_CHARS)));
    if let Some(e) = &out.error {
        leader_inbox.push(format!("{SYSTEM}: {}의 턴에 문제가 있었습니다 — {e}", out.name));
    }
    let partial_note = (out.partial && !out.merged.is_empty())
        .then(|| format!("{}의 턴이 중간에 끊겼지만 거기까지 고친 파일 {}개는 작업본에 중간 저장했습니다 (덜 된 코드일 수 있음): {}", out.name, out.merged.len(), out.merged.join(", ")));
    if let Some(n) = &partial_note {
        leader_inbox.push(format!("{SYSTEM}: {n}. 이어서 마무리하도록 다시 맡기세요."));
    }
    if !out.conflicts.is_empty() {
        leader_inbox.push(format!("{SYSTEM}: {}의 변경 중 합치지 못한 파일: {}", out.name, out.conflicts.join(", ")));
    }
    let lock_note = (!out.lock_overwritten.is_empty())
        .then(|| format!("같은 라운드에 여러 팀원이 바꾼 잠금 파일은 {}의 것으로 덮어썼습니다: {}", out.name, out.lock_overwritten.join(", ")));
    if let Some(n) = &lock_note {
        leader_inbox.push(format!("{SYSTEM}: {n}. 다음 빌드 때 빌드 도구가 다시 맞추는지 확인하게 하세요."));
    }
    // 작업 흐름 그림(DAG)에서 이 턴을 어떻게 끝냈는지 색으로 보여 준다
    let outcome = if out.limit.is_some() {
        "limit"
    } else if out.error.is_some() && !out.merged.is_empty() {
        "partial"
    } else if out.error.is_some() {
        "failed"
    } else {
        "ok"
    };
    let mut deliveries: Vec<(String, String)> = vec![];
    notify(h, d, |s| {
        let id = s.push(&out.name, Some(LEADER), MsgKind::Report, report.clone());
        if let Some(msg) = s.messages.iter_mut().find(|m| m.id == id) {
            msg.files = out.merged.clone();
            msg.actions = out.tools.clone();
            msg.outcome = Some(outcome.to_string());
        }
        if let Some(e) = &out.error {
            s.push(SYSTEM, None, MsgKind::System, format!("{}: {e}", out.name));
        }
        if let Some(n) = &partial_note {
            s.push(SYSTEM, None, MsgKind::System, n.clone());
        }
        if !out.conflicts.is_empty() {
            s.push(SYSTEM, None, MsgKind::System, format!("{}의 변경 중 합치지 못한 파일: {}", out.name, out.conflicts.join(", ")));
        }
        if let Some(n) = &lock_note {
            s.push(SYSTEM, None, MsgKind::System, n.clone());
        }
        for m in &out.actions.messages {
            let to = m.to.trim();
            if to.is_empty() || m.text.trim().is_empty() {
                continue;
            }
            s.push(&out.name, Some(to), MsgKind::Direct, m.text.clone());
            deliveries.push((to.to_string(), m.text.clone()));
        }
        if let Some(me) = s.member_mut(&out.name) {
            me.status = if out.error.is_some() { MemberStatus::Failed } else { MemberStatus::Idle };
            me.session = out.session.clone();
        }
        // 팀원끼리의 메시지는 받는 사람의 다음 턴에 전하고, 리더도 함께 본다
        for (to, text) in &deliveries {
            if to != LEADER {
                if let Some(rcv) = s.member_mut(to) {
                    rcv.inbox.push(format!("{}: {text}", out.name));
                }
            }
        }
    });
    for (to, text) in deliveries {
        leader_inbox.push(if to == LEADER { format!("{}: {text}", out.name) } else { format!("{} → {to}: {text}", out.name) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_names_are_valid_and_per_project() {
        let a = leader_container(Path::new("D:/P1"));
        let b = member_container(Path::new("D:/P1"), 3);
        let c = leader_container(Path::new("D:/P2"));
        assert!(TaskId::parse(&a).is_ok() && TaskId::parse(&b).is_ok());
        assert!(a.ends_with("-lead") && b.ends_with("-m3"));
        assert_ne!(a, c);
        assert_eq!(leader_container(Path::new("d:/p1")), a, "대소문자만 다른 경로는 같은 프로젝트");
    }

    #[test]
    fn snapshot_detects_changes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "1").unwrap();
        let before = snapshot_hashes(d.path());
        std::fs::write(d.path().join("a.rs"), "2").unwrap();
        let after = snapshot_hashes(d.path());
        assert_ne!(before.get("a.rs"), after.get("a.rs"));
        assert_eq!(before.get("missing.rs"), after.get("missing.rs"));
    }

    #[test]
    fn lock_files_are_recognized() {
        assert!(is_lock_file("Cargo.lock") && is_lock_file("web/package-lock.json") && is_lock_file("go.sum"));
        assert!(!is_lock_file("src/lock.rs") && !is_lock_file("Cargo.toml"));
    }

    #[test]
    fn truncate_counts_chars() {
        assert_eq!(truncate("가나다라", 2), "가나…");
        assert_eq!(truncate("ab", 5), "ab");
    }
}
