//! 실행 환경(이미지) 명령: 상태 확인, 자동 준비, 스냅샷 내보내기·불러오기.
//!
//! 준비 순서: 이미지가 이미 있으면 그대로 → 스냅샷 파일이 있으면 불러오기 → 없으면 Dockerfile로 빌드한 뒤
//! 스냅샷을 저장한다. 빌드·불러오기 진행 상황은 `env-log` 이벤트로 화면에 한 줄씩 보낸다.

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter, State};

use crate::commands::{AppState, CmdResult, manager};
use crate::docker::DockerError;
use crate::docker::env::{self, EnvStatus};
use crate::settings::app::{self, AppSettings};
use crate::settings::project;
use serde::Serialize;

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

/// 지금 쓰는 스냅샷 폴더 (앱 설정 `snapshot_dir`, 비어 있으면 앱 데이터 폴더의 snapshots)
fn snapshot_dir(state: &AppState) -> PathBuf {
    app::snapshot_dir_for(&state.data_dir)
}

/// 앱 설정 화면에 보여 줄 스냅샷 폴더 정보
#[derive(Debug, Serialize)]
pub struct SnapshotLocation {
    /// 지금 쓰는 폴더
    pub dir: String,
    /// 기본 위치를 쓰는 중인지
    pub is_default: bool,
    /// 기본 위치 (되돌리기 안내용)
    pub default_dir: String,
    /// 이 폴더에 있는 스냅샷 개수와 전체 크기
    pub count: usize,
    pub bytes: u64,
    /// 방금 옮긴 결과 (바꿀 때만): 옮긴 파일 수, 옮기지 못한 파일과 이유
    pub moved: usize,
    pub failed: Vec<String>,
}

/// 스냅샷 파일인지: 앱이 만든 이름(oe-env-*.tar)만 다룬다. 같은 폴더의 다른 파일은 건드리지 않는다
fn is_snapshot_file(p: &Path) -> bool {
    p.is_file()
        && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("tar"))
        && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("oe-env-"))
}

fn snapshot_files(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| is_snapshot_file(p)).collect())
        .unwrap_or_default()
}

fn location(data_dir: &Path, settings: &AppSettings) -> SnapshotLocation {
    let dir = settings.snapshot_dir_in(data_dir);
    let files = snapshot_files(&dir);
    SnapshotLocation {
        dir: dir.display().to_string(),
        is_default: settings.snapshot_dir.trim().is_empty(),
        default_dir: app::default_snapshot_dir(data_dir).display().to_string(),
        count: files.len(),
        bytes: files.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum(),
        moved: 0,
        failed: vec![],
    }
}

/// 스냅샷 파일을 새 폴더로 옮긴다. 같은 드라이브면 이름만 바꾸고, 다른 드라이브면 복사한 뒤 원본을 지운다.
/// 새 폴더에 같은 이름이 이미 있으면 덮어쓰지 않고 남겨 둔다.
fn move_snapshots(from: &Path, to: &Path) -> (usize, Vec<String>) {
    let mut moved = 0;
    let mut failed = vec![];
    for src in snapshot_files(from) {
        let name = src.file_name().unwrap_or_default().to_string_lossy().to_string();
        let dest = to.join(&name);
        if dest.exists() {
            failed.push(format!("{name}: 새 폴더에 같은 파일이 있어 그대로 두었습니다"));
            continue;
        }
        let result = std::fs::rename(&src, &dest).or_else(|_| {
            // 드라이브가 다르면 rename이 안 된다. 복사가 끝까지 된 뒤에만 원본을 지운다
            let tmp = to.join(format!("{name}.part"));
            std::fs::copy(&src, &tmp)?;
            std::fs::rename(&tmp, &dest)?;
            std::fs::remove_file(&src)
        });
        match result {
            Ok(()) => moved += 1,
            Err(e) => {
                let _ = std::fs::remove_file(to.join(format!("{name}.part")));
                failed.push(format!("{name}: {e}"));
            }
        }
    }
    (moved, failed)
}

#[tauri::command]
pub fn snapshot_location_get(state: State<'_, AppState>) -> CmdResult<SnapshotLocation> {
    let settings = AppSettings::load(&state.settings_path)?;
    Ok(location(&state.data_dir, &settings))
}

/// 스냅샷 폴더를 바꾸고, 예전 폴더에 있던 스냅샷을 새 폴더로 옮긴다. 빈 문자열이면 기본 위치로 되돌린다.
/// 1GB가 넘는 파일을 다른 드라이브로 복사할 수 있어 별도 스레드에서 한다 (화면이 멈추지 않게).
#[tauri::command]
pub async fn snapshot_location_set(state: State<'_, AppState>, dir: String) -> CmdResult<SnapshotLocation> {
    let mut settings = AppSettings::load(&state.settings_path)?;
    let old = settings.snapshot_dir_in(&state.data_dir);
    settings.snapshot_dir = dir.trim().trim_end_matches(['\\', '/']).to_string();
    // 기본 위치를 직접 고른 경우는 "기본"으로 저장한다
    if Path::new(&settings.snapshot_dir) == app::default_snapshot_dir(&state.data_dir) {
        settings.snapshot_dir.clear();
    }
    settings.validate()?;
    let new = settings.snapshot_dir_in(&state.data_dir);
    // 토큰 폴더 안에는 두지 않는다 (토큰 폴더는 다른 파일이 섞이지 않아야 한다)
    if crate::credentials::is_inside(&new, state.credentials.dir()) {
        return Err(DockerError::Prepare("토큰 폴더 안에는 스냅샷을 둘 수 없습니다".into()).into());
    }
    std::fs::create_dir_all(&new).map_err(|e| DockerError::Prepare(format!("폴더를 만들 수 없습니다: {} ({e})", new.display())))?;

    // 설정부터 저장한다: 옮기다 일부가 실패해도 옮겨진 파일은 새 폴더에서 바로 찾을 수 있게
    settings.save(&state.settings_path)?;
    let (moved, failed) = if same_dir(&old, &new) {
        (0, vec![])
    } else {
        let (o, n) = (old.clone(), new.clone());
        tokio::task::spawn_blocking(move || move_snapshots(&o, &n))
            .await
            .map_err(|e| DockerError::Prepare(format!("스냅샷을 옮기다 멈췄습니다: {e}")))?
    };
    let mut loc = location(&state.data_dir, &settings);
    loc.moved = moved;
    loc.failed = failed;
    Ok(loc)
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy()),
    }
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
        m.build_env_locked(&dir, &tag, log).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_only_snapshot_files_and_keeps_existing() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("oe-env-x_1.tar"), b"one").unwrap();
        std::fs::write(a.path().join("oe-env-y_2.tar"), b"two").unwrap();
        std::fs::write(a.path().join("other.tar"), b"keep").unwrap();
        std::fs::write(b.path().join("oe-env-y_2.tar"), b"already").unwrap();
        let (moved, failed) = move_snapshots(a.path(), b.path());
        assert_eq!(moved, 1);
        assert_eq!(failed.len(), 1, "새 폴더에 이미 있는 파일은 덮어쓰지 않음");
        assert_eq!(std::fs::read(b.path().join("oe-env-x_1.tar")).unwrap(), b"one");
        assert_eq!(std::fs::read(b.path().join("oe-env-y_2.tar")).unwrap(), b"already");
        assert!(a.path().join("other.tar").exists(), "앱이 만든 스냅샷이 아닌 파일은 그대로");
        assert!(!a.path().join("oe-env-x_1.tar").exists());
    }
}