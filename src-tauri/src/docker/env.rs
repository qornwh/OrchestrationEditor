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

/// 기본 설계도에 넣는 Claude Code CLI 버전 (README의 예시와 같은 값)
const STARTER_CLAUDE_CODE_VERSION: &str = "2.1.319";

/// 설계도가 없는 프로젝트에 앱이 만들어 주는 기본 Dockerfile.
/// 앱 규칙(실행 사용자 UID 1000, /workspace·/home/agent 소유, Claude Code CLI)을 채운다.
/// `base`는 apt를 쓰는 기반 이미지여야 한다 (감지 규칙이 권하는 이미지는 모두 Debian·Ubuntu 계열).
pub fn starter_dockerfile(base: &str) -> String {
    // rust 이미지의 CARGO_HOME(/usr/local/cargo)은 root 소유라 UID 1000이 크레이트를 받지 못한다
    let rust = base.starts_with("rust:") || base == "rust";
    let extra_run = if rust { "RUN rustup component add clippy rustfmt\n" } else { "" };
    // maven 이미지는 MAVEN_CONFIG=/root/.m2라서 UID 1000으로 돌면 시작할 때마다 쓰기 실패 경고가 난다
    let maven = base.starts_with("maven:") || base == "maven";
    let extra_env = if rust {
        "ENV CARGO_HOME=/home/agent/.cargo PATH=/usr/local/cargo/bin:/home/agent/.cargo/bin:$PATH\n"
    } else if maven {
        "ENV MAVEN_CONFIG=/home/agent/.m2\n"
    } else {
        ""
    };
    // Claude Code CLI를 돌릴 Node.js가 없는 기반 이미지는 공식 node 이미지에서 복사해 온다.
    // apt의 npm은 패키지 수백 개를 끌고 와서 첫 빌드가 10분 넘게 걸린다
    let has_node = base.starts_with("node:") || base == "node";
    let node_stage = if has_node { "" } else { "FROM node:22-slim AS node\n\n" };
    let node_copy = if has_node {
        ""
    } else {
        r#"# Node.js는 Claude Code CLI를 돌리는 데 쓴다 (공식 node 이미지에서 복사)
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -sf ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -sf ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx

"#
    };
    format!(
        r#"# OrchestrationEditor가 만든 기본 실행 환경입니다. 팀이 이 이미지 안에서 일합니다.
# 필요한 도구가 더 있으면 고쳐 쓰세요. 고치면 다음 실행 때 이미지를 다시 만듭니다.
{node_stage}FROM {base}

ARG CLAUDE_CODE_VERSION={STARTER_CLAUDE_CODE_VERSION}

RUN apt-get update \
 && apt-get install -y --no-install-recommends git ca-certificates curl ripgrep \
 && rm -rf /var/lib/apt/lists/*

{node_copy}{extra_run}RUN npm install -g @anthropic-ai/claude-code@${{CLAUDE_CODE_VERSION}} && npm cache clean --force

# 실행 사용자 UID 1000, /workspace와 /home/agent는 UID 1000 소유 (앱 규칙).
# 기반 이미지에 UID 1000 사용자가 이미 있으면(node, ubuntu) 지우고 다시 만든다
RUN set -eu; \
    old="$(getent passwd 1000 | cut -d: -f1)"; \
    if [ -n "$old" ]; then userdel "$old"; fi; \
    oldg="$(getent group 1000 | cut -d: -f1)"; \
    if [ -n "$oldg" ]; then groupdel "$oldg"; fi; \
    groupadd --gid 1000 agent; \
    useradd --uid 1000 --gid 1000 --home-dir /home/agent --create-home --shell /bin/bash agent; \
    mkdir -p /workspace; \
    chown 1000:1000 /workspace /home/agent

{extra_env}ENV DISABLE_AUTOUPDATER=1 \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
"#
    )
}

/// 설계도가 없을 때만 기본 설계도를 쓴다. 새로 썼으면 true (있는 파일은 건드리지 않는다)
pub fn write_starter(project_dir: &Path, base: &str) -> std::io::Result<bool> {
    if has_dockerfile(project_dir) {
        return Ok(false);
    }
    let dir = env_dir(project_dir);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("Dockerfile"), starter_dockerfile(base))?;
    Ok(true)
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

// ---- 베이스 이미지 잠금 ----
// Dockerfile의 `FROM rust:1-trixie` 같은 태그는 시간이 지나면 다른 이미지를 가리킨다. 그러면 설계도(태그)가 같아도
// PC마다, 빌드한 날마다 내용물이 달라진다. 그래서 처음 빌드할 때 실제로 쓴 베이스 이미지의 digest를
// `.orchestration/environment.lock`에 적어 두고, 다음 빌드(다른 PC 포함)부터는 그 digest로 받는다.
// 잠금 파일은 environment 폴더 밖에 두어 내용 해시(이미지 태그)에 영향을 주지 않는다.
// apt·npm 같은 빌드 중 내려받기는 잠그지 못한다. 완전히 같은 이미지가 필요하면 스냅샷을 옮긴다.

pub const LOCK_FILE: &str = ".orchestration/environment.lock";

#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize, Serialize)]
#[serde(default)]
pub struct EnvLock {
    /// Dockerfile에 적힌 이미지 → digest로 고정한 이름 (예: "rust:1-trixie" → "rust@sha256:…")
    pub base: std::collections::BTreeMap<String, String>,
}

pub fn load_lock(project_dir: &Path) -> EnvLock {
    fs::read_to_string(project_dir.join(LOCK_FILE)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

fn save_lock(project_dir: &Path, lock: &EnvLock) -> std::io::Result<()> {
    let body = toml::to_string_pretty(lock).map_err(std::io::Error::other)?;
    let text = format!(
        "# OrchestrationEditor가 자동으로 만든 파일. 실행 환경을 처음 빌드할 때 쓴 베이스 이미지입니다.\n\
         # 다른 PC에서도 같은 베이스로 빌드되게 프로젝트와 함께 옮기세요. 베이스를 새로 받으려면 이 파일을 지우면 됩니다.\n{body}"
    );
    fs::write(project_dir.join(LOCK_FILE), text)
}

/// Dockerfile의 FROM 줄에서 잠글 수 있는 이미지 이름을 꺼낸다.
/// 이미 digest로 고정된 것, 앞 단계 이름(`FROM builder`), `scratch`, 변수(`$BASE`)가 들어간 것은 뺀다.
pub fn base_images(dockerfile: &str) -> Vec<String> {
    let mut stages: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for line in dockerfile.lines() {
        let Some((image, alias)) = parse_from(line) else { continue };
        let skip = image.contains('@') || image.contains('$') || image.eq_ignore_ascii_case("scratch") || stages.iter().any(|s| s.eq_ignore_ascii_case(image));
        if !skip && !out.iter().any(|o| o == image) {
            out.push(image.to_string());
        }
        if let Some(a) = alias {
            stages.push(a.to_string());
        }
    }
    out
}

/// `FROM [--platform=…] 이미지 [AS 이름]` → (이미지, 단계 이름)
fn parse_from(line: &str) -> Option<(&str, Option<&str>)> {
    let mut words = line.split_whitespace();
    if !words.next()?.eq_ignore_ascii_case("FROM") {
        return None;
    }
    let mut words = words.skip_while(|w| w.starts_with("--"));
    let image = words.next()?;
    let alias = match (words.next(), words.next()) {
        (Some(k), Some(name)) if k.eq_ignore_ascii_case("AS") => Some(name),
        _ => None,
    };
    Some((image, alias))
}

/// FROM 줄의 이미지를 잠금 파일의 digest로 바꾼 Dockerfile. 잠긴 것이 없으면 그대로.
pub fn apply_lock(dockerfile: &str, lock: &EnvLock) -> String {
    dockerfile
        .lines()
        .map(|line| match parse_from(line).and_then(|(image, _)| lock.base.get(image).map(|pinned| (image, pinned))) {
            Some((image, pinned)) => line.replacen(image, pinned, 1),
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

/// 환경 폴더를 빌드 컨텍스트로 묶되, Dockerfile만 `dockerfile` 내용으로 바꿔 넣는다.
pub fn context_tar_with(project_dir: &Path, dockerfile: &str) -> std::io::Result<Vec<u8>> {
    let dir = env_dir(project_dir);
    let mut files = Vec::new();
    collect_files(&dir, &dir, &mut files)?;
    files.sort();
    let mut builder = tar::Builder::new(Vec::new());
    for rel in &files {
        let data = if rel == "Dockerfile" { dockerfile.as_bytes().to_vec() } else { fs::read(dir.join(rel))? };
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_mtime(0);
        builder.append_data(&mut h, rel, &data[..])?;
    }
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

    /// 프로젝트의 Dockerfile로 이미지를 빌드한다. 잠금 파일이 있으면 그 베이스 digest로 빌드하고,
    /// 처음 보는 베이스는 빌드가 끝난 뒤 실제로 쓴 digest를 잠금 파일에 적는다.
    pub async fn build_env_locked(&self, project_dir: &Path, tag: &str, mut log: impl FnMut(String)) -> DockerResult<()> {
        let prep = |e: std::io::Error| DockerError::Prepare(format!("빌드 컨텍스트를 만들지 못했습니다: {e}"));
        let dockerfile = fs::read_to_string(env_dir(project_dir).join("Dockerfile")).map_err(prep)?;
        let mut lock = load_lock(project_dir);
        let bases = base_images(&dockerfile);
        for b in bases.iter().filter(|b| lock.base.contains_key(*b)) {
            log(format!("베이스 이미지를 잠금 파일의 버전으로 받습니다: {b} → {}", lock.base[b]));
        }
        let context = context_tar_with(project_dir, &apply_lock(&dockerfile, &lock)).map_err(prep)?;
        self.build_env_image(context, tag, &mut log).await?;

        let mut added = false;
        let unlocked: Vec<&String> = bases.iter().filter(|b| !lock.base.contains_key(*b)).collect();
        for b in unlocked {
            // 빌드가 받은 베이스 이미지의 저장소 digest (예: rust@sha256:…)
            let digest = self.docker().inspect_image(b).await.ok().and_then(|i| i.repo_digests).and_then(|d| d.into_iter().next());
            if let Some(d) = digest {
                log(format!("베이스 이미지 버전을 잠급니다: {b} → {d}"));
                lock.base.insert(b.clone(), d);
                added = true;
            }
        }
        if added {
            if let Err(e) = save_lock(project_dir, &lock) {
                log(format!("잠금 파일을 쓰지 못했습니다 (빌드는 끝났습니다): {e}"));
            }
        }
        Ok(())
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
    fn base_images_are_found_and_locked() {
        let df = "# 주석\nFROM --platform=linux/amd64 rust:1-trixie AS build\nRUN x\nFROM build AS test\nFROM debian:trixie-slim\nFROM scratch\nFROM node@sha256:abc\nFROM $BASE\n";
        assert_eq!(base_images(df), ["rust:1-trixie", "debian:trixie-slim"]);
        let mut lock = EnvLock::default();
        lock.base.insert("rust:1-trixie".into(), "rust@sha256:1111".into());
        let out = apply_lock(df, &lock);
        assert!(out.contains("FROM --platform=linux/amd64 rust@sha256:1111 AS build"));
        assert!(out.contains("FROM build AS test") && out.contains("FROM debian:trixie-slim") && out.contains("RUN x"));
        assert_eq!(apply_lock(df, &EnvLock::default()), df);

        let d = project_with(&[("Dockerfile", "FROM rust:1-trixie\n"), ("files/a.sh", "x")]);
        let before = context_hash(d.path()).unwrap();
        save_lock(d.path(), &lock).unwrap();
        assert_eq!(load_lock(d.path()), lock);
        assert_eq!(context_hash(d.path()).unwrap(), before, "잠금 파일은 이미지 태그를 바꾸지 않는다");
        let tar_bytes = context_tar_with(d.path(), &apply_lock("FROM rust:1-trixie\n", &lock)).unwrap();
        let mut archive = tar::Archive::new(&tar_bytes[..]);
        let mut seen = Vec::new();
        for e in archive.entries().unwrap() {
            let mut e = e.unwrap();
            let name = e.path().unwrap().to_string_lossy().to_string();
            let mut body = String::new();
            std::io::Read::read_to_string(&mut e, &mut body).unwrap();
            seen.push((name, body));
        }
        assert!(seen.contains(&("Dockerfile".to_string(), "FROM rust@sha256:1111\n".to_string())) && seen.iter().any(|(n, _)| n == "files/a.sh"), "{seen:?}");
    }

    #[test]
    fn starter_follows_app_rules_and_never_overwrites() {
        let node = starter_dockerfile("node:22");
        assert!(node.starts_with("# ") && node.contains("
FROM node:22
"), "{node}");
        for must in ["@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}", "useradd --uid 1000", "chown 1000:1000 /workspace /home/agent", "userdel"] {
            assert!(node.contains(must), "{must} 없음:
{node}");
        }
        assert!(!node.contains("CARGO_HOME"));
        assert!(!node.contains("COPY --from=node"), "node 기반은 Node.js를 따로 가져오지 않는다");
        let rust = starter_dockerfile("rust:1");
        assert!(rust.contains("CARGO_HOME=/home/agent/.cargo") && rust.contains("rustup component add"), "{rust}");
        assert!(rust.contains("COPY --from=node /usr/local/bin/node") && !rust.contains("nodejs npm"), "{rust}");
        assert_eq!(base_images(&rust), ["node:22-slim", "rust:1"]);
        assert!(starter_dockerfile("maven:3-eclipse-temurin-21").contains("ENV MAVEN_CONFIG=/home/agent/.m2\n"));

        let d = tempfile::tempdir().unwrap();
        assert!(write_starter(d.path(), "node:22").unwrap());
        assert!(has_dockerfile(d.path()));
        fs::write(env_dir(d.path()).join("Dockerfile"), "FROM mine
").unwrap();
        assert!(!write_starter(d.path(), "node:22").unwrap());
        assert_eq!(fs::read_to_string(env_dir(d.path()).join("Dockerfile")).unwrap(), "FROM mine
");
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
    }}
