//! 실행 탭에서 부르는 Tauri 명령. 진행 기록은 `run-event` 이벤트로 보낸다.

use std::path::PathBuf;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppState, CmdResult, manager};
use crate::run::engine::{self, ApplyReport, RunContext, TaskOutcome, task_container_id};
use crate::run::plan::{self, Plan, PlanInfo};
use crate::run::{RunError, RunEvent};

fn project_dir(path: &str) -> CmdResult<PathBuf> {
    let dir = PathBuf::from(path.trim());
    if !dir.is_dir() {
        return Err(RunError::Invalid(format!("프로젝트 폴더를 찾을 수 없습니다: {path}")).into());
    }
    Ok(dir)
}

#[tauri::command]
pub fn run_plans(project: String) -> CmdResult<Vec<PlanInfo>> {
    Ok(plan::list(&project_dir(&project)?))
}

#[derive(Debug, Serialize)]
pub struct TaskState {
    pub id: String,
    pub container: String,
    /// 컨테이너가 없으면 None, 있으면 running / exited …
    pub state: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PlanView {
    pub file: String,
    pub plan: Plan,
    pub tasks: Vec<TaskState>,
}

#[tauri::command]
pub async fn run_plan(state: State<'_, AppState>, project: String, file: String) -> CmdResult<PlanView> {
    let dir = project_dir(&project)?;
    let plan = plan::load(&dir, &file)?;
    let containers = match manager(&state) {
        Ok(m) => m.list_tasks().await.unwrap_or_default(),
        Err(_) => vec![],
    };
    let mut tasks = Vec::new();
    for t in &plan.tasks {
        let tid = task_container_id(&file, &t.id)?;
        let found = containers.iter().find(|c| c.task_id == tid.as_str());
        tasks.push(TaskState { id: t.id.clone(), container: tid.container_name(), state: found.map(|c| c.state.clone()) });
    }
    Ok(PlanView { file, plan, tasks })
}

#[tauri::command]
pub async fn run_task(app: AppHandle, state: State<'_, AppState>, project: String, file: String, task: String) -> CmdResult<TaskOutcome> {
    let dir = project_dir(&project)?;
    let docker = manager(&state)?;
    let ctx = RunContext { project_dir: &dir, data_dir: &state.data_dir, credentials: &state.credentials, docker: &docker };
    let emit = |e: RunEvent| {
        let _ = app.emit("run-event", e);
    };
    Ok(engine::run_task(&ctx, &file, &task, emit).await?)
}

#[tauri::command]
pub async fn run_diff(state: State<'_, AppState>, project: String, file: String, task: String) -> CmdResult<TaskOutcome> {
    let dir = project_dir(&project)?;
    let docker = manager(&state)?;
    let ctx = RunContext { project_dir: &dir, data_dir: &state.data_dir, credentials: &state.credentials, docker: &docker };
    Ok(engine::diff(&ctx, &file, &task).await?)
}

#[tauri::command]
pub async fn run_apply(state: State<'_, AppState>, project: String, file: String, task: String, paths: Vec<String>) -> CmdResult<ApplyReport> {
    let dir = project_dir(&project)?;
    let docker = manager(&state)?;
    let ctx = RunContext { project_dir: &dir, data_dir: &state.data_dir, credentials: &state.credentials, docker: &docker };
    Ok(engine::apply(&ctx, &file, &task, &paths).await?)
}

/// 작업 컨테이너와 볼륨을 지운다 (반영하지 않은 결과는 사라진다).
#[tauri::command]
pub async fn run_discard(state: State<'_, AppState>, file: String, task: String) -> CmdResult<()> {
    let tid = task_container_id(&file, &task)?;
    Ok(manager(&state)?.remove_task(&tid, true).await?)
}
