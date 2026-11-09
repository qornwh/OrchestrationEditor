//! 프로젝트 실행 환경 이미지: 자동 빌드, 스냅샷 저장·불러오기.
//!
//! 프로젝트의 `.orchestration/environment/Dockerfile`(과 같은 폴더의 파일들)로 이미지를 만든다.
//! 태그는 폴더 내용의 해시라서, 설계도가 같으면 어느 PC에서든 같은 태그가 나온다.
//! 빌드한 이미지는 스냅샷 파일(`docker save` 형식 tar)로 저장해 두고, 다른 PC에서는
//! 그 파일을 불러와 다시 빌드하지 않고 쓴다.

use std::fs;
use std::path::{Path, PathBuf};

use bollard::query_parameters::BuildImageOptionsBuilder;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::error::{DockerError, DockerResult, api_status};
use super::manager::DockerManager;

pub const ENV_DIR: &str = ".orchestration/environment";
/// 앱이 만든 환경 이미지 이름 접두사. 내용 해시 태그로 고정되므로 digest 규칙의 예외다.
pub const ENV_IMAGE_PREFIX: &str = "oe-env-";

pub fn env_dir(project_dir: &Path) -> PathBuf {
    project_dir.join(ENV_DIR)
}

pub fn has_dockerfile(project_dir: &Path) -> bool {
    env_dir(project_dir).join("Dockerfile").is_file()
}

/// 환경 폴더의 모든 파일(상대 경로 + 내용)로 sha256을 만들어 앞 12자리를 쓴다.
pub fn context_hash(project_dir: &Path) -> std::io::Result<String> {
    let dir = env_dir(project_dir);
    let mut files = Vec::new();
    collect_files(&dir, &dir, &mut files)?;
    files.sort();
    let mut h = Sha256::new();
    for rel in &files {
        h.update(rel.as_bytes());
        h.update([0]);
        // 줄바꿈 차이(CRLF/LF)로 PC마다 해시가 달라지지 않게 맞춘다
        let data = fs::read(dir.join(rel))?;
        let normalized: Vec<u8> = data.iter().copied().filter(|b| *b != b'\r').collect();
        h.update(&normalized);
        h.update([0]);
    }
    let digest = h.finalize();
    Ok(digest.iter().take(6).map(|b| format!("{b:02x}")).collect())
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

/// 예: oe-env-decompiler:3f9a1c2b7d10
pub fn image_tag(project_name: &str, hash: &str) -> String {
    let mut slug: String = project_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    slug = slug.trim_matches('-').to_string();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    if slug.is_empty() {
        slug = "project".into();
    }
    format!("{ENV_IMAGE_PREFIX}{slug}:{hash}")
}

/// 앱이 만든 환경 이미지 태그인지 (oe-env-<이름>:<12자리 16진수>)
pub fn is_app_env_image(image: &str) -> bool {
    match image.strip_prefix(ENV_IMAGE_PREFIX).and_then(|rest| rest.split_once(':')) {
        Some((name, hash)) => {
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && hash.len() == 12
                && hash.chars().all(|c| c.is_ascii_hexdigit())
        }
        None => false,
    }
}

pub fn snapshot_file(snapshot_dir: &Path, tag: &str) -> PathBuf {
    snapshot_dir.join(format!("{}.tar", tag.replace([':', '/'], "_")))
}

/// 환경 폴더를 빌드 컨텍스트(tar)로 묶는다.
pub fn context_tar(project_dir: &Path) -> std::io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    builder.append_dir_all(".", env_dir(project_dir))?;
    builder.into_inner()
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvStatus {
    pub has_dockerfile: bool,
    pub dockerfile: String,
    /// Dockerfile이 없으면 None
    pub tag: Option<String>,
    pub image_present: bool,
    pub snapshot: Option<String>,
    pub snapshot_bytes: Option<u64>,
}

impl DockerManager {
    pub async fn image_exists(&self, tag: &str) -> DockerResult<bool> {
        match self.docker().inspect_image(tag).await {
            Ok(_) => Ok(true),
            Err(e) if api_status(&e) == Some(404) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Dockerfile로 이미지를 빌드한다. 빌드 출력은 한 줄씩 `log`로 넘긴다.
    pub async fn build_env_image(&self, context: Vec<u8>, tag: &str, mut log: impl FnMut(String)) -> DockerResult<()> {
        let options = BuildImageOptionsBuilder::new().dockerfile("Dockerfile").t(tag).rm(true).forcerm(true).build();
        let mut stream = self.docker().build_image(options, None, Some(bollard::body_full(Bytes::from(context))));
        while let Some(item) = stream.next().await {
            let info = item?;
            if let Some(err) = info.error_detail {
                let msg = err.message.unwrap_or_else(|| "알 수 없는 빌드 오류".into());
                log(format!("오류: {msg}"));
                return Err(DockerError::Prepare(format!("이미지 빌드 실패: {msg}")));
            }
            if let Some(text) = info.stream {
                for line in text.lines().filter(|l| !l.trim().is_empty()) {
                    log(line.to_string());
                }
            } else if let Some(status) = info.status {
                log(status);
            }
        }
        if self.image_exists(tag).await? {
            Ok(())
        } else {
            Err(DockerError::Prepare(format!("빌드가 끝났지만 이미지 {tag}를 찾지 못했습니다")))
        }
    }

    /// 이미지를 스냅샷 파일로 저장한다 (docker save). 임시 파일에 쓴 뒤 이름을 바꾼다.
    pub async fn save_image(&self, tag: &str, path: &Path) -> DockerResult<u64> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(io_err)?;
        }
        let tmp = path.with_extension("tar.part");
        let mut file = tokio::fs::File::create(&tmp).await.map_err(io_err)?;
        let mut written = 0u64;
        let mut stream = self.docker().export_image(tag);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            file.write_all(&chunk).await.map_err(io_err)?;
            written += chunk.len() as u64;
        }
        file.flush().await.map_err(io_err)?;
        drop(file);
        tokio::fs::rename(&tmp, path).await.map_err(io_err)?;
        Ok(written)
    }

    /// 스냅샷 파일을 불러온다 (docker load). 큰 파일도 메모리에 다 올리지 않고 나눠 보낸다.
    pub async fn load_image(&self, path: &Path, mut log: impl FnMut(String)) -> DockerResult<()> {
        let file = tokio::fs::File::open(path).await.map_err(io_err)?;
        let body = futures_util::stream::unfold(file, |mut f| async move {
            let mut buf = vec![0u8; 4 * 1024 * 1024];
            match f.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), f))
                }
                Err(e) => Some((Err(e), f)),
            }
        });
        let options = bollard::query_parameters::ImportImageOptionsBuilder::new().quiet(false).build();
        let mut stream = self.docker().import_image_stream(options, body, None);
        while let Some(item) = stream.next().await {
            let info = item?;
            if let Some(err) = info.error_detail {
                return Err(DockerError::Prepare(format!(
                    "스냅샷을 불러오지 못했습니다: {}",
                    err.message.unwrap_or_default()
                )));
            }
            if let Some(s) = info.stream.or(info.status) {
                log(s.trim().to_string());
            }
        }
        Ok(())
    }
}

fn io_err(e: std::io::Error) -> DockerError {
    DockerError::Prepare(format!("파일을 읽거나 쓸 수 없습니다: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let env = env_dir(d.path());
        fs::create_dir_all(&env).unwrap();
        for (name, body) in files {
            let p = env.join(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        d
    }

    #[test]
    fn hash_is_stable_and_ignores_line_endings() {
        let a = project_with(&[("Dockerfile", "FROM rust:1\nRUN echo hi\n")]);
        let b = project_with(&[("Dockerfile", "FROM rust:1\r\nRUN echo hi\r\n")]);
        let ha = context_hash(a.path()).unwrap();
        assert_eq!(ha.len(), 12);
        assert_eq!(ha, context_hash(b.path()).unwrap());
        let c = project_with(&[("Dockerfile", "FROM rust:1\nRUN echo bye\n")]);
        assert_ne!(ha, context_hash(c.path()).unwrap());
        let d = project_with(&[("Dockerfile", "FROM rust:1\nRUN echo hi\n"), ("files/extra.sh", "x")]);
        assert_ne!(ha, context_hash(d.path()).unwrap(), "다른 파일이 바뀌어도 태그가 바뀌어야 함");
    }

    #[test]
    fn tag_and_recognition() {
        let tag = image_tag("Decompiler", "0123456789ab");
        assert_eq!(tag, "oe-env-decompiler:0123456789ab");
        assert!(is_app_env_image(&tag));
        assert_eq!(image_tag("My Cool_App!!", "0123456789ab"), "oe-env-my-cool-app:0123456789ab");
        assert_eq!(image_tag("디컴파일러", "0123456789ab"), "oe-env-project:0123456789ab");
        for bad in ["oe-env-x:latest", "oe-env-:0123456789ab", "node:22", "oe-env-X:0123456789ab"] {
            assert!(!is_app_env_image(bad), "{bad}");
        }
    }

    #[test]
    fn snapshot_name_is_filesystem_safe() {
        let p = snapshot_file(Path::new("snaps"), "oe-env-decompiler:0123456789ab");
        assert_eq!(p, Path::new("snaps").join("oe-env-decompiler_0123456789ab.tar"));
    }

    #[test]
    fn context_tar_contains_dockerfile() {
        let d = project_with(&[("Dockerfile", "FROM rust:1\n")]);
        let tar_bytes = context_tar(d.path()).unwrap();
        let mut archive = tar::Archive::new(&tar_bytes[..]);
        let names: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().any(|n| n.trim_start_matches("./") == "Dockerfile"), "{names:?}");
    }
}
