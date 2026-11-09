//! 설정 화면에서 부르는 Tauri 명령 (기획서 20장).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::commands::{AppState, CmdResult, manager};
use crate::credentials::{Provider, is_inside};
use crate::settings::app::AppSettings;
use crate::settings::preflight::{self, Context, Issue};
use crate::settings::project::{self, ProjectSettings};
use crate::settings::{SettingsError, detect};

#[tauri::command]
pub fn app_settings_get(state: State<'_, AppState>) -> CmdResult<AppSettings> {
    Ok(AppSettings::load(&state.settings_path)?)
}

#[tauri::command]
pub fn app_settings_save(state: State<'_, AppState>, settings: AppSettings) -> CmdResult<AppSettings> {
    settings.save(&state.settings_path)?;
    Ok(settings)
}

/// 프로젝트 화면에 필요한 모든 것
#[derive(Debug, Serialize)]
pub struct ProjectView {
    pub path: String,
    /// .orchestration/project.toml이 디스크에 있는지. false면 자동 감지한 초안이다.
    pub saved: bool,
    pub settings: ProjectSettings,
    /// 원문 탭에 보여줄 TOML
    pub raw: String,
    /// 초안일 때 무엇을 보고 채웠는지
    pub notes: Vec<String>,
    pub file: String,
    /// 초안일 때 감지한 프로젝트 종류 (예: "node")
    pub stack: Option<String>,
    /// 초안일 때 아무 파일도 없는 새 폴더였는지
    pub empty: bool,
}

fn project_dir(path: &str) -> CmdResult<PathBuf> {
    let dir = PathBuf::from(path.trim());
    if !dir.is_dir() {
        return Err(SettingsError::Invalid(format!("폴더를 찾을 수 없습니다: {path}")).into());
    }
    Ok(dir)
}

fn view(dir: &Path, saved: bool, settings: ProjectSettings, raw: String) -> ProjectView {
    ProjectView {
        path: dir.display().to_string(),
        saved,
        settings,
        raw,
        notes: vec![],
        file: project::project_file(dir).display().to_string(),
        stack: None,
        empty: false,
    }
}

fn remember(state: &AppState, dir: &Path) -> CmdResult<()> {
    let mut app = AppSettings::load(&state.settings_path)?;
    app.remember_project(dir);
    app.save(&state.settings_path)?;
    Ok(())
}

/// 프로젝트를 연다. 설정 파일이 있으면 읽고, 없으면 폴더를 훑어 초안을 만든다 (저장은 하지 않음).
#[tauri::command]
pub fn project_open(state: State<'_, AppState>, path: String) -> CmdResult<ProjectView> {
    let dir = project_dir(&path)?;
    state.credentials.ensure_outside(&dir)?;
    remember(&state, &dir)?;
    match project::load(&dir)? {
        Some((settings, raw)) => Ok(view(&dir, true, settings, raw)),
        None => {
            let d = detect::detect(&dir);
            let raw = d.settings.render()?;
            let mut v = view(&dir, false, d.settings, raw);
            v.notes = d.notes;
            v.stack = d.stack;
            v.empty = d.empty;
            Ok(v)
        }
    }
}

/// 프로젝트 탭을 닫는다 (설정 파일은 그대로 둔다).
#[tauri::command]
pub fn project_close(state: State<'_, AppState>, path: String) -> CmdResult<AppSettings> {
    let mut app = AppSettings::load(&state.settings_path)?;
    app.forget_project(Path::new(path.trim()));
    app.save(&state.settings_path)?;
    Ok(app)
}


/// 폼에서 저장
#[tauri::command]
pub fn project_save(path: String, settings: ProjectSettings) -> CmdResult<ProjectView> {
    let dir = project_dir(&path)?;
    let mut settings = settings;
    let raw = project::save(&dir, &mut settings)?;
    Ok(view(&dir, true, settings, raw))
}

/// 원문(TOML)에서 저장. 문법이 틀리면 저장하지 않는다.
#[tauri::command]
pub fn project_save_raw(path: String, raw: String) -> CmdResult<ProjectView> {
    let dir = project_dir(&path)?;
    let settings = project::save_raw(&dir, &raw)?;
    Ok(view(&dir, true, settings, raw))
}

/// 폼 → 원문 탭으로 바꿀 때
#[tauri::command]
pub fn project_render(settings: ProjectSettings) -> CmdResult<String> {
    Ok(settings.render()?)
}

/// 원문 → 폼 탭으로 바꿀 때
#[tauri::command]
pub fn project_parse(raw: String) -> CmdResult<ProjectSettings> {
    Ok(ProjectSettings::parse(&raw)?)
}

#[derive(Debug, Serialize)]
pub struct PreflightReport {
    pub ready: bool,
    pub saved: bool,
    pub issues: Vec<Issue>,
}

/// 실행 전 점검. 저장된 설정 기준으로 본다 (저장 안 된 초안이면 그것도 막힘으로 알린다).
#[tauri::command]
pub async fn preflight_check(state: State<'_, AppState>, path: String) -> CmdResult<PreflightReport> {
    let dir = project_dir(&path)?;
    let (settings, saved) = match project::load(&dir)? {
        Some((s, _)) => (s, true),
        None => (detect::detect(&dir).settings, false),
    };

    let docker_reachable = match manager(&state) {
        Ok(m) => m.engine_status().await.reachable,
        Err(_) => false,
    };
    let saved_providers: HashSet<Provider> = state
        .credentials
        .list()
        .into_iter()
        .filter(|c| c.saved)
        .map(|c| c.provider)
        .collect();
    let credentials_inside_project = is_inside(state.credentials.dir(), &dir)
        .then(|| "토큰 폴더가 프로젝트 폴더 안에 있습니다. 토큰이 커밋될 수 있습니다".to_string());

    let mut issues = preflight::check(&Context {
        project: &settings,
        docker_reachable,
        saved_providers: &saved_providers,
        credentials_inside_project,
    });
    if !saved {
        issues.insert(
            0,
            Issue {
                level: preflight::Level::Block,
                field: "project.saved".into(),
                message: "프로젝트 설정이 아직 저장되지 않았습니다. 초안을 확인하고 저장하세요".into(),
            },
        );
    }
    let ready = !issues.iter().any(|i| i.level == preflight::Level::Block);
    Ok(PreflightReport { ready, saved, issues })
}
