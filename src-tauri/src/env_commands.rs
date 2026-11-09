//! 실행 환경(이미지) 명령: 상태 확인, 자동 준비, 스냅샷 내보내기·불러오기.
//!
//! 준비 순서: 이미지가 이미 있으면 그대로 → 스냅샷 파일이 있으면 불러오기 → 없으면 Dockerfile로 빌드한 뒤
//! 스냅샷을 저장한다. 빌드·불러오기 진행 상황은 `env-log` 이벤트로 화면에 한 줄씩 보낸다.

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppState, CmdResult, manager};
use crate::docker::DockerError;
use crate::docker::env::{self, EnvStatus};
use crate::settings::project;

fn project_dir(path: &str) -> CmdResult<PathBuf> {
    let dir = PathBuf::from(path.trim());
    if !dir.is_dir() {
        return Err(DockerError::Prepare(format!("프로젝트 폴더를 찾을 수 없습니다: {path}")).into());
    }
    Ok(dir)
}

fn project_name(dir: &Path) -> String {
    project::load(dir)
        .ok()
        .flatten()
        .map(|(s, _)| s.project.name)
        .filter(|n| !n.trim().is_empty())
        .or_else(|| dir.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "project".into())
}

fn snapshot_dir(state: &AppState) -> PathBuf {
    state.data_dir.join("snapshots")
}

/// 태그와 스냅샷 경로를 계산한다 (Docker 연결 없이).
fn plan(state: &AppState, dir: &Path) -> CmdResult<(EnvStatus, Option<PathBuf>)> {
    let dockerfile = env::env_dir(dir).join("Dockerfile");
    if !env::has_dockerfile(dir) {
        return Ok((
            EnvStatus {
                has_dockerfile: false,
                dockerfile: dockerfile.display().to_string(),
                tag: None,
                image_present: false,
                snapshot: None,
                snapshot_bytes: None,
            },
            None,
        ));
    }
    let hash = env::context_hash(dir).map_err(|e| DockerError::Prepare(format!("환경 폴더를 읽지 못했습니다: {e}")))?;
    let tag = env::image_tag(&project_name(dir), &hash);
    let snap = env::snapshot_file(&snapshot_dir(state), &tag);
    let snap_bytes = std::fs::metadata(&snap).ok().map(|m| m.len());
    Ok((
        EnvStatus {
            has_dockerfile: true,
            dockerfile: dockerfile.display().to_string(),
            tag: Some(tag),
            image_present: false,
            snapshot: snap_bytes.map(|_| snap.display().to_string()),
            snapshot_bytes: snap_bytes,
        },
        Some(snap),
    ))
}

#[tauri::command]
pub async fn env_status(state: State<'_, AppState>, project: String) -> CmdResult<EnvStatus> {
    let dir = project_dir(&project)?;
    let (mut status, _) = plan(&state, &dir)?;
    if let Some(tag) = &status.tag {
        // Docker가 꺼져 있으면 "이미지 없음"으로 본다
        if let Ok(m) = manager(&state) {
            status.image_present = m.image_exists(tag).await.unwrap_or(false);
        }
    }
    Ok(status)
}

/// 실행 환경을 준비한다: 이미지 있음 → 끝 / 스냅샷 있음 → 불러오기 / 둘 다 없음 → 빌드 후 스냅샷 저장.
#[tauri::command]
pub async fn env_prepare(app: AppHandle, state: State<'_, AppState>, project: String) -> CmdResult<EnvStatus> {
    let dir = project_dir(&project)?;
    let (mut status, snap) = plan(&state, &dir)?;
    let (Some(tag), Some(snap)) = (status.tag.clone(), snap) else {
        return Err(DockerError::Prepare(format!("실행 환경 설계도가 없습니다: {}", status.dockerfile)).into());
    };
    let m = manager(&state)?;
    let log = |line: String| {
        let _ = app.emit("env-log", line);
    };

    if m.image_exists(&tag).await? {
        log(format!("이미지 {tag}가 이미 있습니다"));
        if !snap.is_file() {
            log("스냅샷이 없어 저장하는 중…".into());
            let bytes = m.save_image(&tag, &snap).await?;
            log(format!("스냅샷 저장: {} ({:.1} GB)", snap.display(), bytes as f64 / 1e9));
        }
    } else if snap.is_file() {
        log(format!("스냅샷에서 불러오는 중: {}", snap.display()));
        m.load_image(&snap, log).await?;
        if !m.image_exists(&tag).await? {
            return Err(DockerError::Prepare(format!("스냅샷을 불러왔지만 {tag} 이미지가 없습니다. 다른 설계도로 만든 스냅샷일 수 있습니다")).into());
        }
        log("스냅샷을 불러왔습니다".into());
    } else {
        log(format!("이미지 {tag}를 빌드합니다. 처음에는 몇 분 걸립니다"));
        let context = env::context_tar(&dir).map_err(|e| DockerError::Prepare(format!("빌드 컨텍스트를 만들지 못했습니다: {e}")))?;
        m.build_env_image(context, &tag, log).await?;
        log("빌드가 끝났습니다. 스냅샷을 저장하는 중…".into());
        let bytes = m.save_image(&tag, &snap).await?;
        log(format!("스냅샷 저장: {} ({:.1} GB)", snap.display(), bytes as f64 / 1e9));
    }

    status.image_present = true;
    status.snapshot_bytes = std::fs::metadata(&snap).ok().map(|m| m.len());
    status.snapshot = status.snapshot_bytes.map(|_| snap.display().to_string());
    Ok(status)
}

/// 스냅샷을 원하는 위치(USB, 공유 폴더 등)로 내보낸다. 이미지가 있어야 한다.
#[tauri::command]
pub async fn env_export(state: State<'_, AppState>, project: String, dest: String) -> CmdResult<u64> {
    let dir = project_dir(&project)?;
    let (status, _) = plan(&state, &dir)?;
    let tag = status.tag.ok_or_else(|| DockerError::Prepare("실행 환경 설계도가 없습니다".into()))?;
    let m = manager(&state)?;
    if !m.image_exists(&tag).await? {
        return Err(DockerError::Prepare("이미지가 없습니다. 먼저 '환경 준비'를 하세요".into()).into());
    }
    Ok(m.save_image(&tag, Path::new(&dest)).await?)
}

/// 다른 PC에서 가져온 스냅샷 파일을 불러온다. 앱 스냅샷 폴더에도 복사해 두어 다음부터 자동으로 쓴다.
#[tauri::command]
pub async fn env_import(app: AppHandle, state: State<'_, AppState>, project: String, src: String) -> CmdResult<EnvStatus> {
    let dir = project_dir(&project)?;
    let (_, snap) = plan(&state, &dir)?;
    let m = manager(&state)?;
    let log = |line: String| {
        let _ = app.emit("env-log", line);
    };
    m.load_image(Path::new(&src), log).await?;
    if let Some(snap) = snap
        && Path::new(&src) != snap
    {
        if let Some(parent) = snap.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(&src, &snap);
    }
    env_status(state, project).await
}
