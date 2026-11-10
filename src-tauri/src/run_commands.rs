//! 실행 탭 명령: 목표 → 계획 → 진행 → 결과 확인·반영.
//! 상태가 바뀔 때마다 `run-state`, 기록이 나올 때마다 `run-event` 이벤트를 보낸다.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppState, CmdResult, manager};
use crate::run::engine::{self, RunContext};
use crate::run::plan::{self, PlanInfo};
use crate::run::planner::{self, PlanRequest};
use crate::run::session::{self, Driver, Phase, RunHandle, RunState, TaskStatus};
use crate::run::{RunError, RunEvent};
use crate::settings::app::AppSettings;

fn project_dir(path: &str) -> CmdResult<PathBuf> {
    let dir = PathBuf::from(path.trim());
    if !dir.is_dir() {
        return Err(RunError::Invalid(format!("프로젝트 폴더를 찾을 수 없습니다: {path}")).into());
    }
    Ok(dir)
}

fn key(project: &str) -> String {
    project.trim().to_lowercase()
}

fn handle(state: &AppState, project: &str) -> Arc<RunHandle> {
    let mut runs = state.runs.lock().expect("runs lock");
    runs.entry(key(project)).or_insert_with(|| Arc::new(RunHandle::new())).clone()
}

#[derive(Clone, Serialize)]
struct StatePayload {
    project: String,
    state: RunState,
}

#[derive(Clone, Serialize)]
struct EventPayload {
    project: String,
    event: RunEvent,
}

fn notifier(app: &AppHandle, project: &str) -> Arc<dyn Fn(&RunState) + Send + Sync> {
    let (app, project) = (app.clone(), project.to_string());
    Arc::new(move |s: &RunState| {
        let _ = app.emit("run-state", StatePayload { project: project.clone(), state: s.clone() });
    })
}

fn logger(app: &AppHandle, project: &str) -> Arc<dyn Fn(RunEvent) + Send + Sync> {
    let (app, project) = (app.clone(), project.to_string());
    Arc::new(move |e: RunEvent| {
        let _ = app.emit("run-event", EventPayload { project: project.clone(), event: e });
    })
}

#[tauri::command]
pub fn run_state(state: State<'_, AppState>, project: String) -> RunState {
    handle(&state, &project).snapshot()
}

#[tauri::command]
pub fn run_plans(project: String) -> CmdResult<Vec<PlanInfo>> {
    Ok(plan::list(&project_dir(&project)?))
}

fn busy_error(s: &RunState) -> Option<RunError> {
    matches!(s.phase, Phase::Planning | Phase::Running).then(|| RunError::Invalid("이미 계획을 세우거나 진행하는 중입니다".into()))
}

/// 목표로 계획을 세운다. `feedback`이 있으면 지금 계획을 그 요청대로 고쳐 다시 세운다.
#[tauri::command]
pub async fn run_make_plan(app: AppHandle, state: State<'_, AppState>, project: String, goal: String, feedback: Option<String>) -> CmdResult<RunState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    let before = h.snapshot();
    if let Some(e) = busy_error(&before) {
        return Err(e.into());
    }
    let previous = if feedback.as_deref().is_some_and(|f| !f.trim().is_empty()) { before.plan_file.clone() } else { None };
    let notify = notifier(&app, &project);
    let log = logger(&app, &project);
    h.clear_logs();
    let s = h.update(|s| {
        *s = RunState { phase: Phase::Planning, goal: goal.trim().to_string(), ..RunState::default() };
    });
    notify(&s);

    let app_settings = AppSettings::load(&state.settings_path).unwrap_or_default();
    let docker = manager(&state)?;
    if !docker.engine_status().await.reachable {
        let s = h.update(|s| {
            s.phase = Phase::Idle;
            s.message = Some("Docker에 연결할 수 없습니다. Docker Desktop을 실행하세요".into());
        });
        notify(&s);
        return Err(RunError::Invalid("Docker에 연결할 수 없습니다. Docker Desktop을 실행하세요".into()).into());
    }
    let ctx = RunContext { project_dir: &dir, data_dir: &state.data_dir, credentials: &state.credentials, docker: &docker };
    let mut emit = |e: RunEvent| {
        h.push_log(&e);
        log(e);
    };
    let result = planner::make_plan(
        &ctx,
        PlanRequest {
            goal: &goal,
            feedback: feedback.as_deref(),
            previous: previous.as_deref(),
            max_parallel: app_settings.run.max_parallel,
            budget_minutes: app_settings.run.budget_minutes,
            max_rounds: app_settings.run.max_rounds,
        },
        &mut emit,
    )
    .await;
    let s = h.update(|s| match &result {
        Ok((file, plan)) => *s = RunState::from_plan(file, plan),
        Err(e) => {
            s.phase = Phase::Idle;
            s.message = Some(e.to_string());
        }
    });
    notify(&s);
    result?;
    Ok(s)
}

/// 저장된 계획 파일을 불러와 확인 단계로 간다.
#[tauri::command]
pub fn run_load_plan(app: AppHandle, state: State<'_, AppState>, project: String, file: String) -> CmdResult<RunState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    if let Some(e) = busy_error(&h.snapshot()) {
        return Err(e.into());
    }
    let p = plan::load(&dir, &file)?;
    h.clear_logs();
    let s = h.update(|s| *s = RunState::from_plan(&file, &p));
    notifier(&app, &project)(&s);
    Ok(s)
}

/// 계획을 승인하고 진행을 시작한다. 임시 사본을 새로 만들고 백그라운드에서 돈다.
#[tauri::command]
pub async fn run_start(app: AppHandle, state: State<'_, AppState>, project: String) -> CmdResult<RunState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    let s = h.snapshot();
    if s.phase != Phase::Planned {
        return Err(RunError::Invalid("먼저 계획을 세우세요".into()).into());
    }
    let plan_file = s.plan_file.clone().ok_or_else(|| RunError::Invalid("계획 파일이 없습니다".into()))?;
    let plan = plan::load(&dir, &plan_file)?;
    let settings = engine::load_settings(&dir)?;
    let docker = manager(&state)?;
    // 미리 확인: Docker 연결, 토큰 (실행 환경 이미지는 진행 단계에서 자동으로 준비한다)
    if !docker.engine_status().await.reachable {
        return Err(RunError::Invalid("Docker에 연결할 수 없습니다. Docker Desktop을 실행하세요".into()).into());
    }
    state.credentials.exec_env(crate::credentials::Provider::Claude)?;

    let staging = session::staging_dir(&state.data_dir, &dir, &plan_file);
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|e| RunError::Invalid(format!("이전 임시 사본을 지우지 못했습니다: {e}")))?;
    }
    engine::copy_tree(&dir, &staging)?;

    h.cancel.store(false, Ordering::SeqCst);
    h.clear_logs();
    let s = h.update(|s| {
        *s = RunState::from_plan(&plan_file, &plan);
        s.phase = Phase::Running;
        s.started = Some(session::now());
    });
    let notify = notifier(&app, &project);
    notify(&s);

    let driver = Driver {
        project_dir: dir,
        data_dir: state.data_dir.clone(),
        staging,
        credentials: state.credentials.clone(),
        docker,
        plan,
        plan_file,
        protected: settings.policy.protected,
        notify,
        log: logger(&app, &project),
    };
    tauri::async_runtime::spawn(session::drive(h.clone(), driver));
    Ok(s)
}

/// 진행을 멈춘다. 실행 중인 작업의 컨테이너를 즉시 정지한다.
#[tauri::command]
pub async fn run_stop(state: State<'_, AppState>, project: String) -> CmdResult<RunState> {
    let h = handle(&state, &project);
    h.cancel.store(true, Ordering::SeqCst);
    let s = h.snapshot();
    if let (Some(file), Ok(docker)) = (&s.plan_file, manager(&state)) {
        for t in s.tasks.iter().filter(|t| t.status == TaskStatus::Running) {
            if let Ok(tid) = engine::task_container_id(file, &t.id) {
                let _ = docker.kill_task(&tid).await;
            }
        }
    }
    Ok(h.snapshot())
}

#[tauri::command]
pub fn run_logs(state: State<'_, AppState>, project: String, task: String) -> Vec<RunEvent> {
    handle(&state, &project).logs_of(&task)
}

#[tauri::command]
pub fn run_file_diff(state: State<'_, AppState>, project: String, path: String) -> CmdResult<String> {
    let dir = project_dir(&project)?;
    let s = handle(&state, &project).snapshot();
    let file = s.plan_file.ok_or_else(|| RunError::Invalid("진행한 계획이 없습니다".into()))?;
    let staging = session::staging_dir(&state.data_dir, &dir, &file);
    Ok(engine::file_diff(&staging, &dir, &path)?)
}

/// 고른 파일만 프로젝트에 반영한다.
#[tauri::command]
pub fn run_apply(app: AppHandle, state: State<'_, AppState>, project: String, paths: Vec<String>) -> CmdResult<RunState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    let s = h.snapshot();
    if s.phase != Phase::Review {
        return Err(RunError::Invalid("반영할 결과가 없습니다".into()).into());
    }
    let file = s.plan_file.clone().ok_or_else(|| RunError::Invalid("진행한 계획이 없습니다".into()))?;
    let staging = session::staging_dir(&state.data_dir, &dir, &file);
    let done = engine::apply_review(&staging, &dir, &s.review, &paths)?;
    let s = h.update(|s| {
        s.applied = done;
        s.phase = Phase::Applied;
    });
    notifier(&app, &project)(&s);
    Ok(s)
}

/// 처음(목표 입력)으로 돌아간다.
#[tauri::command]
pub fn run_reset(app: AppHandle, state: State<'_, AppState>, project: String) -> CmdResult<RunState> {
    let h = handle(&state, &project);
    if let Some(e) = busy_error(&h.snapshot()) {
        return Err(e.into());
    }
    h.clear_logs();
    let s = h.update(|s| *s = RunState::default());
    notifier(&app, &project)(&s);
    Ok(s)
}
