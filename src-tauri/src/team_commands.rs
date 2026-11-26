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

use runner::remove_team_containers;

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

/// Docker Desktop이 설치된 자리 (모든 사용자용 기본 설치 경로)
const DOCKER_DESKTOP: &str = r"C:\Program Files\Docker\Docker\Docker Desktop.exe";

/// Docker Desktop 실행 파일을 찾는다. 모든 사용자용 설치와 사용자별 설치(%LOCALAPPDATA%\Programs\DockerDesktop)를 차례로 본다.
fn docker_desktop_exe() -> Option<PathBuf> {
    let per_user = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Programs\DockerDesktop\Docker Desktop.exe"));
    std::iter::once(PathBuf::from(DOCKER_DESKTOP)).chain(per_user).find(|p| p.is_file())
}
/// Docker가 꺼져 있을 때 켜고 기다리는 최대 시간(초)
const DOCKER_WAIT_SECS: u64 = 120;

/// 시작 전에 꼭 필요한 것(Docker 연결, Claude 토큰)을 확인한다.
/// Docker가 꺼져 있으면 사람에게 켜라고 하기 전에 Docker Desktop을 직접 켜고 준비될 때까지 기다린다.
async fn check_ready(state: &AppState) -> CmdResult<DockerManager> {
    let docker = manager(state)?;
    if !docker.engine_status().await.reachable {
        let started = docker_desktop_exe().is_some_and(|exe| std::process::Command::new(exe).spawn().is_ok());
        if !started {
            return Err(RunError::Invalid("Docker가 꺼져 있고 Docker Desktop을 찾지 못해 직접 켜지 못했습니다. Docker Desktop을 실행한 뒤 다시 눌러 주세요 (적은 내용은 그대로 있습니다)".into()).into());
        }
        let mut ready = false;
        for _ in 0..DOCKER_WAIT_SECS / 3 {
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
            if docker.engine_status().await.reachable {
                ready = true;
                break;
            }
        }
        if !ready {
            return Err(RunError::Invalid(format!("Docker Desktop을 켰지만 {DOCKER_WAIT_SECS}초 안에 준비되지 않았습니다. 잠시 뒤 다시 눌러 주세요 (적은 내용은 그대로 있습니다)")).into());
        }
    }
    state.credentials.exec_env(crate::credentials::Provider::Claude)?;
    Ok(docker)
}

// ---- 첨부 파일 ----

const MAX_ATTACH_FILES: usize = 10;
const MAX_ATTACH_BYTES: u64 = 25 * 1024 * 1024;

/// 첨부 파일 사본을 두는 폴더: 앱 데이터/runs/<프로젝트>/team/attachments
pub(crate) fn attach_dir(state: &AppState, dir: &Path) -> PathBuf {
    team_dir(&state.data_dir, dir).join("attachments")
}

/// 컨테이너에 그대로 쓸 수 있는 파일 이름으로 바꾼다 (영문·숫자·한글 등 글자와 . - _ 만 남긴다)
fn safe_file_name(name: &str) -> String {
    let cleaned: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() { "file".into() } else { cleaned.chars().rev().take(80).collect::<Vec<_>>().into_iter().rev().collect() }
}

/// 폴더 안에서 겹치지 않는 이름 (같은 이름이 있으면 앞에 번호를 붙인다)
fn free_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_string();
    }
    (2..).map(|n| format!("{n}-{name}")).find(|n| !dir.join(n).exists()).expect("unbounded")
}

/// 사람이 붙인 파일(호스트 경로)을 앱 데이터에 복사해 두고, 메시지 끝에 붙일 안내문을 돌려준다.
/// 실제로 팀 공유 폴더에 넣는 것은 리더의 다음 턴이 시작될 때다.
fn attach(state: &AppState, dir: &Path, h: &TeamHandle, files: &[String]) -> CmdResult<String> {
    if files.is_empty() {
        return Ok(String::new());
    }
    if files.len() > MAX_ATTACH_FILES {
        return Err(RunError::Invalid(format!("파일은 한 번에 {MAX_ATTACH_FILES}개까지 붙일 수 있습니다")).into());
    }
    let dest = attach_dir(state, dir);
    std::fs::create_dir_all(&dest).map_err(|e| RunError::Invalid(format!("첨부 폴더를 만들지 못했습니다: {e}")))?;
    let mut copied = Vec::new();
    for f in files {
        let src = Path::new(f.trim());
        let size = std::fs::metadata(src).ok().filter(|m| m.is_file()).map(|m| m.len());
        let Some(size) = size else {
            return Err(RunError::Invalid(format!("붙일 파일을 찾을 수 없습니다: {f}")).into());
        };
        if size > MAX_ATTACH_BYTES {
            return Err(RunError::Invalid(format!("파일이 너무 큽니다 (25MB까지): {f}")).into());
        }
        let name = free_name(&dest, &safe_file_name(&src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()));
        let to = dest.join(&name);
        // 붙여넣은 화면 캡처는 이미 이 폴더에 있다
        if src != to {
            std::fs::copy(src, &to).map_err(|e| RunError::Invalid(format!("{f} 복사 실패: {e}")))?;
        }
        copied.push((name, to));
    }
    let list: Vec<String> = copied.iter().map(|(n, _)| format!("- {}/{n}", runner::INBOX_DIR)).collect();
    if let Ok(mut p) = h.pending_files.lock() {
        p.extend(copied.into_iter().map(|(_, to)| to));
    }
    Ok(format!("\n\n첨부 파일 (Read 도구로 열어 볼 수 있습니다. 이미지도 됩니다):\n{}", list.join("\n")))
}

/// 붙여넣은 이미지(클립보드의 화면 캡처 등)를 파일로 저장하고 그 경로를 돌려준다. 보낼 때 다른 첨부 파일과 같이 다룬다.
#[tauri::command]
pub fn team_save_paste(state: State<'_, AppState>, project: String, name: String, data: Vec<u8>) -> CmdResult<String> {
    let dir = project_dir(&project)?;
    if data.is_empty() || data.len() as u64 > MAX_ATTACH_BYTES {
        return Err(RunError::Invalid("붙여넣은 내용이 비었거나 너무 큽니다 (25MB까지)".into()).into());
    }
    let dest = attach_dir(&state, &dir);
    std::fs::create_dir_all(&dest).map_err(|e| RunError::Invalid(format!("첨부 폴더를 만들지 못했습니다: {e}")))?;
    let name = free_name(&dest, &format!("{}-{}", crate::run::session::now(), safe_file_name(&name)));
    let path = dest.join(name);
    std::fs::write(&path, data).map_err(|e| RunError::Invalid(format!("붙여넣은 내용을 저장하지 못했습니다: {e}")))?;
    Ok(path.display().to_string())
}

/// 모바일 접속으로 한 동작을 팀 대화에 남긴다 (누가 어디서 눌렀는지 나중에 알 수 있게, 기획서 21.4).
pub(crate) fn remote_note(app: &AppHandle, state: &AppState, project: &str, text: &str) {
    let h = handle(state, project);
    // 팀이 없는데(목표 입력 화면) 늦게 도착한 요청이면 남길 대화가 없다
    if h.snapshot().phase == TeamPhase::Idle {
        return;
    }
    let s = h.update(|s| {
        s.push(SYSTEM, None, MsgKind::System, text.to_string());
    });
    notifier(app, project)(&s);
}

/// 허용을 기다리는 외부 도구에 아직 값이 없는 토큰이 있는지 (모바일에서는 토큰을 넣지 않는다)
pub(crate) fn setup_needs_secret(state: &AppState, project: &str) -> bool {
    handle(state, project).snapshot().pending_setup.is_some_and(|p| !p.missing_secrets.is_empty())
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
pub async fn team_start(app: AppHandle, state: State<'_, AppState>, project: String, goal: String, files: Option<Vec<String>>) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let goal = goal.trim().to_string();
    if goal.is_empty() {
        return Err(RunError::Invalid("무엇을 할지 한 줄 적어 주세요".into()).into());
    }
    let h = handle(&state, &project);
    if busy(&h.snapshot()) {
        return Err(RunError::Invalid("팀이 이미 일하는 중입니다".into()).into());
    }
    let docker = check_ready(&state).await?;
    // 처음 쓰는 프로젝트: 설정 초안과 기본 실행 환경을 대신 만들어 바로 시작하게 한다
    engine::ensure_project_files(&dir)?;
    engine::load_settings(&dir)?;

    // 지난 실행의 컨테이너와 세션을 정리하고, 프로젝트를 팀 작업본으로 새로 복사한다
    remove_team_containers(&docker, &dir, false).await;
    let staging = runner::staging_dir(&state.data_dir, &dir);
    if staging.exists() {
        std::fs::remove_dir_all(&staging).map_err(|e| RunError::Invalid(format!("이전 작업본을 지우지 못했습니다: {e}")))?;
    }
    engine::copy_tree(&dir, &staging)?;
    // 기준점: 팀이 시작할 때의 프로젝트. 사람이 그 뒤에 고친 파일을 알아보는 데 쓴다
    let protected = engine::load_settings(&dir).map(|p| p.policy.protected).unwrap_or_default();
    runner::save_base(&state.data_dir, &dir, &runner::content_hashes(&dir, &protected));

    let app_settings = AppSettings::load(&state.settings_path).unwrap_or_default();
    h.cancel.store(false, Ordering::SeqCst);
    // 지난 실행의 대화·기록은 지우지 않고 history로 옮겨 둔다 (실행 탭의 "지난 실행"에서 다시 볼 수 있다)
    h.archive();
    h.reset();
    // 목표에 붙인 파일은 리더의 첫 턴이 시작될 때 /team/inbox에 들어간다
    let goal = format!("{goal}{}", attach(&state, &dir, &h, &files.unwrap_or_default())?);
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
pub async fn team_resume(app: AppHandle, state: State<'_, AppState>, project: String, note: Option<String>, files: Option<Vec<String>>) -> CmdResult<TeamState> {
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

    let attached = attach(&state, &dir, &h, &files.unwrap_or_default())?;
    let note = Some(format!("{}{attached}", note.unwrap_or_default().trim()).trim().to_string()).filter(|n| !n.is_empty());
    if let (Some(n), Ok(mut inbox)) = (&note, h.user_inbox.lock()) {
        inbox.push(n.clone());
    }
    // 사람 PC에서 확인한 결과가 있고 아직 전하지 않았으면 리더에게 전한다 (실패했으면 고치게)
    if let (Some(b), Some(pc)) = (&before.build, &before.pc_check) {
        if !pc.running && !pc.reported {
            if let Ok(mut inbox) = h.user_inbox.lock() {
                inbox.push(runner::pc_summary(b, pc));
            }
        }
    }
    h.cancel.store(false, Ordering::SeqCst);
    let s = h.update(|s| {
        if let Some(pc) = s.pc_check.as_mut() {
            pc.reported = true;
        }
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
pub fn team_say(app: AppHandle, state: State<'_, AppState>, project: String, text: String, files: Option<Vec<String>>) -> CmdResult<TeamState> {
    let files = files.unwrap_or_default();
    if text.trim().is_empty() && files.is_empty() {
        return Err(RunError::Invalid("보낼 말을 적어 주세요".into()).into());
    }
    let h = handle(&state, &project);
    if !busy(&h.snapshot()) {
        return Err(RunError::Invalid("팀이 일하는 중일 때만 말을 보낼 수 있습니다".into()).into());
    }
    let text = format!("{}{}", text.trim(), attach(&state, &project_dir(&project)?, &h, &files)?).trim().to_string();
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

/// 사람 PC의 프로젝트 폴더에서 빌드·테스트를 돌린다 (리더가 적은 명령). 결과는 팀 상태의 pc_check에 남고,
/// 진행 기록은 "PC 확인" 이름으로 실시간으로 나온다. 팀이 일하는 중에는 돌리지 않는다.
#[tauri::command]
pub async fn team_pc_check(app: AppHandle, state: State<'_, AppState>, project: String) -> CmdResult<TeamState> {
    let dir = project_dir(&project)?;
    let h = handle(&state, &project);
    let s = h.snapshot();
    if busy(&s) {
        return Err(RunError::Invalid("팀이 일하는 중입니다. 끝난 뒤에 확인하세요".into()).into());
    }
    if s.build.is_none() {
        return Err(RunError::Invalid("팀이 아직 빌드 방법을 적지 않았습니다. 이어서 하기로 끝까지 진행하게 하세요".into()).into());
    }
    if s.pc_check.as_ref().is_some_and(|p| p.running) {
        return Err(RunError::Invalid("이미 PC에서 확인하는 중입니다".into()).into());
    }
    let d = driver(&app, &state, &project, dir, s.goal.clone(), manager(&state)?);
    let s = h.update(|s| s.pc_check = Some(crate::team::PcCheck { running: true, ..Default::default() }));
    notifier(&app, &project)(&s);
    let hh = h.clone();
    tauri::async_runtime::spawn(async move { runner::pc_check(&hh, &d).await });
    Ok(s)
}

/// 이미지 미리보기용: 붙인 이미지 파일의 내용을 그대로 돌려준다 (이미지 확장자만, 10MB까지).
#[tauri::command]
pub fn team_preview(path: String) -> CmdResult<tauri::ipc::Response> {
    let p = Path::new(path.trim());
    let is_image = p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"));
    let small = std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= 10 * 1024 * 1024);
    if !is_image || !small {
        return Err(RunError::Invalid("미리 볼 수 없는 파일입니다".into()).into());
    }
    Ok(tauri::ipc::Response::new(std::fs::read(p).map_err(|e| RunError::Invalid(e.to_string()))?))
}

/// 리더가 붙이려는 외부 도구(토큰을 넘기는 MCP 서버)를 허용하거나 거절한다.
/// 토큰 값은 화면이 먼저 토큰 저장소에 저장한 뒤 이 명령을 부른다 (값은 대화 기록에 남지 않는다).
#[tauri::command]
pub fn team_setup_answer(state: State<'_, AppState>, project: String, allow: bool) -> CmdResult<TeamState> {
    let h = handle(&state, &project);
    if h.snapshot().pending_setup.is_none() {
        return Err(RunError::Invalid("허용을 기다리는 외부 도구가 없습니다".into()).into());
    }
    if let Ok(mut a) = h.setup_answer.lock() {
        *a = Some(allow);
    }
    h.wake.notify_waiters();
    Ok(h.snapshot())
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
    let staging = runner::staging_dir(&state.data_dir, &dir);
    let done = engine::apply_review(&staging, &dir, &s.review, &paths)?;
    let protected = engine::load_settings(&dir).map(|p| p.policy.protected).unwrap_or_default();
    runner::mark_applied(&state.data_dir, &dir, &staging, &done, &protected);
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

// ---- 프로젝트 메모리 ----

/// 프로젝트 메모리 화면에 보이는 것
#[derive(Serialize)]
pub struct ProjectMemory {
    /// 팀 노트 (/team/notes.md의 앱 쪽 원본)
    pub notes: String,
    /// 노트가 저장된 폴더 (앱 데이터 안)
    pub dir: String,
    /// 공유 산출물이 쌓이는 Docker 볼륨 이름
    pub volume: String,
    /// 팀이 일하는 중이면 고칠 수 없다 (턴이 끝날 때마다 볼륨의 노트로 덮이므로)
    pub locked: bool,
}

#[tauri::command]
pub fn memory_get(state: State<'_, AppState>, project: String) -> CmdResult<ProjectMemory> {
    let dir = project_dir(&project)?;
    Ok(ProjectMemory {
        notes: runner::read_notes(&state.data_dir, &dir),
        dir: runner::memory_dir(&dir).display().to_string(),
        volume: runner::memory_volume(&dir),
        locked: busy(&handle(&state, &project).snapshot()),
    })
}

/// 사람이 고친 노트를 저장한다. 다음 실행을 시작할 때 팀의 공유 볼륨에 들어간다.
#[tauri::command]
pub fn memory_save(state: State<'_, AppState>, project: String, notes: String) -> CmdResult<()> {
    let dir = project_dir(&project)?;
    if busy(&handle(&state, &project).snapshot()) {
        return Err(RunError::Invalid("팀이 일하는 중에는 노트를 고칠 수 없습니다. 끝난 뒤에 고치세요".into()).into());
    }
    runner::write_notes(&dir, &notes).map_err(|e| RunError::Invalid(format!("노트를 저장하지 못했습니다: {e}")))?;
    Ok(())
}

/// 공유 산출물(/team/cache 등)을 비운다: 팀 컨테이너를 지우고(세션은 남김) 메모리 볼륨을 지운다.
/// 노트는 앱 쪽 원본이 남아 있어 다음 실행 때 다시 들어간다.
#[tauri::command]
pub async fn memory_clear_cache(state: State<'_, AppState>, project: String) -> CmdResult<()> {
    let dir = project_dir(&project)?;
    if busy(&handle(&state, &project).snapshot()) {
        return Err(RunError::Invalid("팀이 일하는 중에는 비울 수 없습니다. 먼저 중지하세요".into()).into());
    }
    let docker = manager(&state)?;
    remove_team_containers(&docker, &dir, true).await;
    docker.remove_memory_volume(&runner::memory_volume(&dir)).await.map_err(RunError::from)?;
    Ok(())
}
