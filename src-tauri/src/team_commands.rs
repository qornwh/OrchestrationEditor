//! 팀 실행 명령 (실행 탭). 상태가 바뀔 때마다 `team-state`, 기록이 나올 때마다 `team-event`를 보낸다.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppState, CmdResult, manager};
use crate::docker::{DockerManager, TaskId};
use crate::run::engine;
use crate::run::{RunError, RunEvent};
use crate::settings::app::AppSettings;
use crate::team::protocol::{LEADER, SYSTEM, USER};
use crate::team::runner::{self, TeamDriver};
use crate::team::{MsgKind, TeamHandle, TeamPhase, TeamState};

fn project_dir(path: &str) -> CmdResult<PathBuf> {
    let dir = PathBuf::from(path.trim());
    if !dir.is_dir() {
        return Err(RunError::Invalid(format!("프로젝트 폴더를 찾을 수 없습니다: {path}")).into());
    }
    Ok(dir)
}

/// 팀 기록 폴더: 앱 데이터/runs/<프로젝트>/team (state.json, logs.jsonl, history/)
fn team_dir(data_dir: &Path, project_dir: &Path) -> PathBuf {
    let staging = runner::staging_dir(data_dir, project_dir);
    staging.parent().map(Path::to_path_buf).unwrap_or_else(|| data_dir.join("team"))
}

/// 프로젝트의 팀. 앱을 켠 뒤 처음 찾을 때는 기록 파일(runs/<프로젝트>/team/state.json)에서 되살린다.
fn handle(state: &AppState, project: &str) -> Arc<TeamHandle> {
    let mut teams = state.teams.lock().expect("teams lock");
    teams
        .entry(project.trim().to_lowercase())
        .or_insert_with(|| {
            let dir = PathBuf::from(project.trim());
            let staging = runner::staging_dir(&state.data_dir, &dir);
            let save_to = team_dir(&state.data_dir, &dir).join(crate::team::STATE_FILE);
            let h = TeamHandle::open(save_to);
            // 앱이 꺼질 때 일하던 팀이면 결과 비교를 다시 계산해 둔다
            let s = h.snapshot();
            if s.phase == TeamPhase::Review && s.review.is_empty() && staging.is_dir() && dir.is_dir() {
                let protected = engine::load_settings(&dir).map(|p| p.policy.protected).unwrap_or_default();
                if let Ok(review) = engine::compare(&staging, &dir, &protected) {
                    h.update(|s| s.review = review);
                }
            }
            Arc::new(h)
        })
        .clone()
}

#[derive(Clone, Serialize)]
struct StatePayload {
    project: String,
    state: TeamState,
}

#[derive(Clone, Serialize)]
struct EventPayload {
    project: String,
    event: RunEvent,
}

fn notifier(app: &AppHandle, project: &str) -> Arc<dyn Fn(&TeamState) + Send + Sync> {
    let (app, project) = (app.clone(), project.to_string());
    Arc::new(move |s: &TeamState| {
        let _ = app.emit("team-state", StatePayload { project: project.clone(), state: s.clone() });
    })
}

fn logger(app: &AppHandle, project: &str) -> Arc<dyn Fn(RunEvent) + Send + Sync> {
    let (app, project) = (app.clone(), project.to_string());
    Arc::new(move |e: RunEvent| {
        let _ = app.emit("team-event", EventPayload { project: project.clone(), event: e });
    })
}

/// 이 프로젝트의 팀 컨테이너(리더, 팀원)를 모두 지운다.
/// `keep_sessions`가 true면 볼륨(/home/agent의 Claude 세션)은 남겨 "이어서 하기"에서 같은 대화를 이어 간다.
async fn remove_team_containers(docker: &DockerManager, project_dir: &Path, keep_sessions: bool) {
    let mut names = vec![runner::leader_container(project_dir)];
    names.extend((1..=10).map(|i| runner::member_container(project_dir, i)));
    for n in names {
        if let Ok(tid) = TaskId::parse(&n) {
            let _ = docker.remove_task(&tid, !keep_sessions).await;
        }
    }
}

/// 팀 루프에 넘길 실행 재료를 만든다 (시작·이어서 하기 공통).
fn driver(app: &AppHandle, state: &AppState, project: &str, dir: PathBuf, goal: String, docker: DockerManager) -> TeamDriver {
    let app_settings = AppSettings::load(&state.settings_path).unwrap_or_default();
    TeamDriver {
        staging: runner::staging_dir(&state.data_dir, &dir),
        project_dir: dir,
        data_dir: state.data_dir.clone(),
        credentials: state.credentials.clone(),
        docker,
        goal,
        max_rounds: app_settings.run.max_rounds.max(1),
        max_parallel: app_settings.run.max_parallel.max(1),
        member_minutes: app_settings.run.budget_minutes.clamp(5, 240),
        notify: notifier(app, project),
        log: logger(app, project),
    }
}

/// 시작 전에 꼭 필요한 것(Docker 연결, Claude 토큰)을 확인한다.
async fn check_ready(state: &AppState) -> CmdResult<DockerManager> {
    let docker = manager(state)?;
    if !docker.engine_status().await.reachable {
        return Err(RunError::Invalid("Docker에 연결할 수 없습니다. Docker Desktop을 실행하세요".into()).into());
    }
    state.credentials.exec_env(crate::credentials::Provider::Claude)?;
    Ok(docker)
}

fn busy(s: &TeamState) -> bool {
    matches!(s.phase, TeamPhase::Running | TeamPhase::WaitingUser)
}

#[tauri::command]
pub fn team_state(state: State<'_, AppState>, project: String) -> TeamState {
    handle(&state, &project).snapshot()
}

/// 목표를 주고 팀을 시작한다. 실행 환경은 루프 안에서 자동으로 준비한다.
#[tauri::command]
pub async fn team_start(app: AppHandle, state: State<'_, AppState>, project: String, goal: String) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let goal = goal.trim().to_string();
    if goal.is_empty() {
        return Err(RunError::Invalid("무엇을 할지 한 줄 적어 주세요".into()).into());
    }
    let h = handle(&state, &project);
    if busy(&h.snapshot()) {
        return Err(RunError::Invalid("팀이 이미 일하는 중입니다".into()).into());
    }
    let settings = engine::load_settings(&dir)?;
    let docker = check_ready(&state).await?;
    if !settings.roles.iter().any(|r| r.can_write) {
        return Err(RunError::Invalid("파일을 고칠 수 있는 역할이 없습니다. 프로젝트 설정에서 역할을 추가하세요".into()).into());
    }

    // 지난 실행의 컨테이너와 세션을 정리하고, 프로젝트를 팀 작업본으로 새로 복사한다
    remove_team_containers(&docker, &dir, false).await;
    let staging = runner::staging_dir(&state.data_dir, &dir);
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|e| RunError::Invalid(format!("이전 작업본을 지우지 못했습니다: {e}")))?;
    }
    engine::copy_tree(&dir, &staging)?;

    let app_settings = AppSettings::load(&state.settings_path).unwrap_or_default();
    h.cancel.store(false, Ordering::SeqCst);
    // 지난 실행의 대화·기록은 지우지 않고 history로 옮겨 둔다 (실행 탭의 "지난 실행"에서 다시 볼 수 있다)
    h.archive();
    h.reset();
    let s = h.update(|s| {
        *s = TeamState {
            phase: TeamPhase::Running,
            goal: goal.clone(),
            max_rounds: app_settings.run.max_rounds.max(1),
            max_parallel: app_settings.run.max_parallel.max(1),
            started: Some(crate::run::session::now()),
            ..TeamState::default()
        };
        s.push(USER, Some(LEADER), MsgKind::User, goal.clone());
    });
    notifier(&app, &project)(&s);
    let d = driver(&app, &state, &project, dir, goal, docker);
    tauri::async_runtime::spawn(runner::drive(h.clone(), d, false));
    Ok(s)
}

/// 멈춘 팀을 이어서 돌린다 (사용량 한도, 중지, 최대 라운드, 오류 뒤).
/// 팀원·대화·팀 작업본·Claude 세션을 그대로 두고, 리더가 지금까지의 요약을 받아 다음 라운드부터 이어 간다.
/// 결과를 일부 반영한 뒤에도 이어 갈 수 있다 (팀 작업본이 기준이다).
#[tauri::command]
pub async fn team_resume(app: AppHandle, state: State<'_, AppState>, project: String, note: Option<String>) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    let before = h.snapshot();
    if !matches!(before.phase, TeamPhase::Review | TeamPhase::Applied) || before.goal.is_empty() {
        return Err(RunError::Invalid("이어서 할 팀이 없습니다. 목표를 적고 새로 시작하세요".into()).into());
    }
    let staging = runner::staging_dir(&state.data_dir, &dir);
    if !staging.is_dir() {
        return Err(RunError::Invalid("팀 작업본이 없어 이어서 할 수 없습니다. 새로 시작하세요".into()).into());
    }
    engine::load_settings(&dir)?;
    let docker = check_ready(&state).await?;

    let note = note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
    if let (Some(n), Ok(mut inbox)) = (&note, h.user_inbox.lock()) {
        inbox.push(n.clone());
    }
    h.cancel.store(false, Ordering::SeqCst);
    let s = h.update(|s| {
        s.phase = TeamPhase::Running;
        s.stopped = false;
        s.ended = None;
        s.question = None;
        s.message = None;
        s.review.clear();
        s.applied.clear();
        s.push(SYSTEM, None, MsgKind::System, format!("{} 라운드 다음부터 이어서 합니다", s.round));
        if let Some(n) = &note {
            s.push(USER, Some(LEADER), MsgKind::User, n.clone());
        }
    });
    notifier(&app, &project)(&s);
    let d = driver(&app, &state, &project, dir, before.goal.clone(), docker);
    tauri::async_runtime::spawn(runner::drive(h.clone(), d, true));
    Ok(s)
}

/// 사람이 대화에 끼어든다. 리더가 다음 턴에 받는다 (질문을 기다리던 중이면 바로 이어 간다).
#[tauri::command]
pub fn team_say(app: AppHandle, state: State<'_, AppState>, project: String, text: String) -> CmdResult<TeamState> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err(RunError::Invalid("보낼 말을 적어 주세요".into()).into());
    }
    let h = handle(&state, &project);
    if !busy(&h.snapshot()) {
        return Err(RunError::Invalid("팀이 일하는 중일 때만 말을 보낼 수 있습니다".into()).into());
    }
    if let Ok(mut inbox) = h.user_inbox.lock() {
        inbox.push(text.clone());
    }
    let s = h.update(|s| {
        s.push(USER, Some(LEADER), MsgKind::User, text.clone());
    });
    notifier(&app, &project)(&s);
    h.wake.notify_waiters();
    Ok(s)
}

/// 멈춘다. 일하던 컨테이너는 바로 정지하고, 지금까지 합친 결과로 확인 단계로 간다.
#[tauri::command]
pub async fn team_stop(state: State<'_, AppState>, project: String) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    h.cancel.store(true, Ordering::SeqCst);
    h.wake.notify_waiters();
    if let Ok(docker) = manager(&state) {
        let mut names = vec![runner::leader_container(&dir)];
        names.extend((1..=10).map(|i| runner::member_container(&dir, i)));
        for n in names {
            if let Ok(tid) = TaskId::parse(&n) {
                let _ = docker.kill_task(&tid).await;
            }
        }
    }
    Ok(h.snapshot())
}

#[tauri::command]
pub fn team_logs(state: State<'_, AppState>, project: String, who: String) -> Vec<RunEvent> {
    handle(&state, &project).logs_of(&who)
}

#[tauri::command]
pub fn team_file_diff(state: State<'_, AppState>, project: String, path: String) -> CmdResult<String> {
    let dir = project_dir(&project)?;
    Ok(engine::file_diff(&runner::staging_dir(&state.data_dir, &dir), &dir, &path)?)
}

/// 고른 파일만 프로젝트에 반영하고, 팀 컨테이너를 정리한다 (세션 볼륨은 남겨 이어서 할 수 있게).
#[tauri::command]
pub async fn team_apply(app: AppHandle, state: State<'_, AppState>, project: String, paths: Vec<String>) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    let s = h.snapshot();
    if s.phase != TeamPhase::Review {
        return Err(RunError::Invalid("반영할 결과가 없습니다".into()).into());
    }
    let done = engine::apply_review(&runner::staging_dir(&state.data_dir, &dir), &dir, &s.review, &paths)?;
    if let Ok(docker) = manager(&state) {
        remove_team_containers(&docker, &dir, true).await;
    }
    let s = h.update(|s| {
        s.applied = done;
        s.phase = TeamPhase::Applied;
    });
    notifier(&app, &project)(&s);
    Ok(s)
}

/// 처음(목표 입력)으로 돌아간다. 팀 컨테이너도 정리한다.
#[tauri::command]
pub async fn team_reset(app: AppHandle, state: State<'_, AppState>, project: String) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    if busy(&h.snapshot()) {
        return Err(RunError::Invalid("팀이 일하는 중입니다. 먼저 중지하세요".into()).into());
    }
    if let Ok(docker) = manager(&state) {
        remove_team_containers(&docker, &dir, false).await;
    }
    h.archive();
    h.reset();
    let s = h.update(|s| *s = TeamState::default());
    notifier(&app, &project)(&s);
    Ok(s)
}

// ---- 지난 실행 ----

/// 지난 실행 목록 (최근 것부터). 새 목표로 시작하거나 "처음으로" 돌아갈 때 보관한 것들이다.
#[tauri::command]
pub fn team_history(state: State<'_, AppState>, project: String) -> Vec<crate::team::HistoryItem> {
    crate::team::list_history(&team_dir(&state.data_dir, Path::new(project.trim())).join("history"))
}

fn history_path(state: &AppState, project: &str, id: &str) -> CmdResult<PathBuf> {
    if !crate::team::valid_history_id(id) {
        return Err(RunError::Invalid(format!("지난 실행을 찾을 수 없습니다: {id}")).into());
    }
    Ok(team_dir(&state.data_dir, Path::new(project.trim())).join("history").join(id))
}

/// 지난 실행 하나의 대화·팀원·결과 (읽기 전용)
#[tauri::command]
pub fn team_history_get(state: State<'_, AppState>, project: String, id: String) -> CmdResult<TeamState> {
    let dir = history_path(&state, &project, &id)?;
    crate::team::read_state(&dir.join(crate::team::STATE_FILE)).ok_or_else(|| RunError::Invalid(format!("지난 실행 기록을 읽지 못했습니다: {id}")).into())
}

/// 지난 실행에서 한 에이전트의 기록
#[tauri::command]
pub fn team_history_logs(state: State<'_, AppState>, project: String, id: String, who: String) -> CmdResult<Vec<RunEvent>> {
    let dir = history_path(&state, &project, &id)?;
    Ok(crate::team::read_logs(&dir.join(crate::team::LOGS_FILE)).remove(&who).unwrap_or_default())
}
