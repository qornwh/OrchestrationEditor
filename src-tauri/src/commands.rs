//! 화면(TypeScript)에서 부르는 Tauri 명령. 실제 동작은 `docker`와 `credentials` 모듈에 있다.

use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};
use tauri::State;

use crate::credentials::{CredentialError, CredentialInfo, CredentialStore, Provider};
use crate::docker::{
    DockerError, DockerManager, EngineStatus, ExecRequest, ExecResult, ImagePolicy, TaskContainerInfo,
    TaskContainerSpec, TaskId, TaskStats,
};

pub struct AppState {
    /// 데이터 폴더 잠금 (앱이 켜져 있는 동안 쥐고 있는다. 창을 하나만 띄우기 위한 것)
    pub _lock: std::fs::File,
    pub credentials: CredentialStore,
    pub image_policy: ImagePolicy,
    /// 앱 설정 파일 (settings.toml)
    pub settings_path: std::path::PathBuf,
    /// 앱 데이터 폴더 (%LOCALAPPDATA%\<앱 ID>). 개인 문서는 docs/ 아래
    pub data_dir: std::path::PathBuf,
    /// 프로젝트별 실행 상태 (키: 소문자 프로젝트 경로)
    pub runs: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<crate::run::session::RunHandle>>>,
    /// 프로젝트별 팀 실행 상태 (키: 소문자 프로젝트 경로)
    pub teams: std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<crate::team::TeamHandle>>>,
}

/// 명령 오류는 화면에 문자열로 전달한다.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Credential(#[from] CredentialError),
    #[error(transparent)]
    Settings(#[from] crate::settings::SettingsError),
    #[error(transparent)]
    Knowledge(#[from] crate::knowledge::KbError),
    #[error(transparent)]
    Run(#[from] crate::run::RunError),
}

impl Serialize for CommandError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

pub(crate) type CmdResult<T> = Result<T, CommandError>;

/// 앱 설정에 적은 Docker 주소. 비어 있으면 자동으로 찾는다.
/// 설정을 못 읽어도 비어 있는 것으로 본다 (설정 파일 문제로 Docker까지 막히지 않게).
fn docker_host(state: &AppState) -> String {
    crate::settings::app::AppSettings::load(&state.settings_path).map(|s| s.docker_host).unwrap_or_default()
}

pub(crate) fn manager(state: &AppState) -> CmdResult<DockerManager> {
    Ok(DockerManager::connect_to(state.image_policy.clone(), &docker_host(state))?)
}

/// 엔진 상태. 엔진이 꺼져 있어 붙지 못한 것도 오류가 아니라 "연결 안 됨" 상태로 돌려준다.
pub(crate) async fn engine_status(state: &AppState) -> CmdResult<EngineStatus> {
    let endpoint = crate::docker::endpoint::resolve(&docker_host(state)).map_err(DockerError::Connect)?;
    match manager(state) {
        Ok(m) => Ok(m.engine_status().await),
        Err(e) => Ok(EngineStatus::unreachable(endpoint, e.to_string())),
    }
}

#[tauri::command]
pub async fn docker_status(state: State<'_, AppState>) -> CmdResult<EngineStatus> {
    engine_status(&state).await
}

#[tauri::command]
pub async fn docker_list_tasks(state: State<'_, AppState>) -> CmdResult<Vec<TaskContainerInfo>> {
    Ok(manager(&state)?.list_tasks().await?)
}

#[tauri::command]
pub async fn docker_create_task(state: State<'_, AppState>, task_id: String, image: String) -> CmdResult<TaskContainerInfo> {
    let task = TaskId::parse(&task_id)?;
    let spec = TaskContainerSpec::new(task, image.trim());
    Ok(manager(&state)?.create_task(&spec).await?)
}

#[derive(Debug, Deserialize)]
pub struct ExecArgs {
    pub task_id: String,
    /// 예: ["sh", "-c", "ls -la"]
    pub cmd: Vec<String>,
    /// 지정하면 그 공급자 토큰을 이 실행에만 환경변수로 넣는다.
    pub inject: Option<Provider>,
    pub timeout_secs: Option<u64>,
}

#[tauri::command]
pub async fn docker_exec(state: State<'_, AppState>, args: ExecArgs) -> CmdResult<ExecResult> {
    let task = TaskId::parse(&args.task_id)?;
    let mut req = ExecRequest::new(args.cmd);
    req.timeout = Duration::from_secs(args.timeout_secs.unwrap_or(60).clamp(1, 3600));
    if let Some(provider) = args.inject {
        req.secret_env.push(state.credentials.exec_env(provider)?);
    }
    // 주입하지 않은 토큰도 출력에 나타나면 가린다.
    req.redact = state.credentials.all_secrets();
    Ok(manager(&state)?.exec(&task, req).await?)
}

#[tauri::command]
pub async fn docker_stop_task(state: State<'_, AppState>, task_id: String, immediate: bool) -> CmdResult<()> {
    let task = TaskId::parse(&task_id)?;
    let mgr = manager(&state)?;
    if immediate {
        mgr.kill_task(&task).await?;
    } else {
        mgr.stop_task(&task, 10).await?;
    }
    Ok(())
}

#[tauri::command]
pub async fn docker_remove_task(state: State<'_, AppState>, task_id: String, remove_volumes: bool) -> CmdResult<()> {
    let task = TaskId::parse(&task_id)?;
    Ok(manager(&state)?.remove_task(&task, remove_volumes).await?)
}

#[tauri::command]
pub async fn docker_task_stats(state: State<'_, AppState>, task_id: String) -> CmdResult<TaskStats> {
    let task = TaskId::parse(&task_id)?;
    Ok(manager(&state)?.task_stats(&task).await?)
}

#[derive(Debug, Serialize)]
pub struct CredentialOverview {
    pub dir: String,
    pub items: Vec<CredentialInfo>,
}

#[tauri::command]
pub fn credentials_list(state: State<'_, AppState>) -> CredentialOverview {
    CredentialOverview {
        dir: state.credentials.dir().display().to_string(),
        items: state.credentials.list(),
    }
}

#[tauri::command]
pub fn credentials_save(state: State<'_, AppState>, provider: Provider, secret: String) -> CmdResult<CredentialInfo> {
    Ok(state.credentials.save(provider, &secret)?)
}

#[tauri::command]
pub fn credentials_delete(state: State<'_, AppState>, provider: Provider) -> CmdResult<()> {
    Ok(state.credentials.delete(provider)?)
}
