//! 작업 하나를 컨테이너에서 실행하는 단계들과, 호스트 폴더 사이 복사·비교 도구.
//!
//! 작업은 사용자 프로젝트가 아니라 앱의 **임시 사본(staging)**에서 시작한다. 끝난 작업의 결과는
//! 임시 사본에 합쳐지고, 모든 작업이 끝난 뒤 사용자가 확인하면 그때 프로젝트에 반영한다.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::plan::{Plan, PlanTask};
use super::{ChangedFile, RunError, RunEvent, agent_home_files, host_path, parse_name_status, parse_stream_line, task_prompt};
use crate::credentials::{CredentialStore, Provider};
use crate::docker::env::{self as envimg};
use crate::docker::spec::{AGENT_GID, AGENT_HOME_DIR, AGENT_UID, WORKSPACE_DIR};
use crate::docker::{DockerManager, ExecRequest, ResourceLimits, TaskContainerSpec, TaskId};
use crate::knowledge::Store;
use crate::settings::project::{self, ProjectSettings, parse_memory};

/// 사본에서 빼는 폴더 (빌드 산출물, 다른 저장소 정보, 이미지 설계도)
/// 지식 문서와 팀 노트도 뺀다: 에이전트는 /home/agent/docs와 /team/notes.md로 받으므로,
/// 작업 폴더에 또 있으면 같은 내용을 두 군데서 읽게 된다.
pub const SKIP_DIRS: &[&str] = &[".orchestration/environment", ".orchestration/docs", ".orchestration/memory"];
/// 어느 깊이에 있든 빼는 폴더 이름 (`server/target`, `web/node_modules`처럼 하위 폴더에 생기는 빌드 산출물)
const SKIP_NAMES: &[&str] = &[".git", "target", "node_modules", ".gradle"];
const MAX_COPY_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_DIFF_BYTES: usize = 400 * 1024;
const GIT: &str = "git -c user.name=OrchestrationEditor -c user.email=agent@orchestration.local -c core.quotepath=off";

pub struct RunContext<'a> {
    /// 사용자 프로젝트 (설정·지식·실행 환경을 읽는 곳)
    pub project_dir: &'a Path,
    pub data_dir: &'a Path,
    pub credentials: &'a CredentialStore,
    pub docker: &'a DockerManager,
}

/// 계획 파일 이름 + 작업 ID로 컨테이너 이름을 만든다 (예: 20261110-0312.json + T1 → 20261110-0312-t1)
pub fn task_container_id(plan_file: &str, task_id: &str) -> Result<TaskId, RunError> {
    let stem = plan_file.trim_end_matches(".json");
    let raw: String = format!("{stem}-{task_id}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let trimmed: String = raw.trim_matches('-').chars().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect();
    let trimmed = trimmed.trim_start_matches(['-', '_']).to_string();
    Ok(TaskId::parse(&trimmed)?)
}

/// 처음 쓰는 프로젝트가 바로 시작할 수 있게 빠진 것을 채운다:
/// 설정을 저장한 적이 없으면 감지한 초안을 저장하고, 실행 환경 설계도가 없으면 기본 설계도를 만든다.
/// 이미 있는 파일은 건드리지 않는다.
pub fn ensure_project_files(dir: &Path) -> Result<(), RunError> {
    if project::load(dir)?.is_none() {
        let mut draft = crate::settings::detect::detect(dir).settings;
        project::save(dir, &mut draft)?;
    }
    envimg::write_starter(dir, crate::settings::detect::base_image(dir))
        .map_err(|e| RunError::Invalid(format!("기본 실행 환경 설계도를 만들지 못했습니다: {e}")))?;
    Ok(())
}

pub fn load_settings(dir: &Path) -> Result<ProjectSettings, RunError> {
    project::load(dir)?
        .map(|(s, _)| s)
        .ok_or_else(|| RunError::Invalid("프로젝트 설정이 저장되어 있지 않습니다. 프로젝트 설정 탭에서 저장하세요".into()))
}

/// 이 프로젝트의 실행 환경 이미지. 없으면 '환경 준비'를 하라고 알린다.
pub async fn env_image(ctx: &RunContext<'_>, settings: &ProjectSettings) -> Result<String, RunError> {
    if !envimg::has_dockerfile(ctx.project_dir) {
        return Err(RunError::Invalid("실행 환경 설계도(.orchestration/environment/Dockerfile)가 없습니다".into()));
    }
    let hash = envimg::context_hash(ctx.project_dir).map_err(|e| RunError::Invalid(e.to_string()))?;
    let image = envimg::image_tag(&settings.project.name, &hash);
    if !ctx.docker.image_exists(&image).await? {
        return Err(RunError::Invalid("실행 환경이 준비되지 않았습니다. 작업 컨테이너 탭에서 '환경 준비'를 먼저 하세요".into()));
    }
    Ok(image)
}

/// 실행 환경 이미지를 준비한다: 있으면 그대로 → 스냅샷이 있으면 불러오기 → 없으면 빌드하고 스냅샷 저장.
/// 진행 상황은 `log`로 한 줄씩 넘긴다. 처음 빌드는 몇 분 걸린다.
pub async fn ensure_env(ctx: &RunContext<'_>, settings: &ProjectSettings, log: &mut (dyn FnMut(String) + Send)) -> Result<String, RunError> {
    if !envimg::has_dockerfile(ctx.project_dir) {
        return Err(RunError::Invalid("실행 환경 설계도(.orchestration/environment/Dockerfile)가 없습니다".into()));
    }
    let hash = envimg::context_hash(ctx.project_dir).map_err(|e| RunError::Invalid(e.to_string()))?;
    let tag = envimg::image_tag(&settings.project.name, &hash);
    // 스냅샷 폴더는 앱 설정에서 바꿀 수 있다 (기본: 앱 데이터 폴더의 snapshots)
    let snap = envimg::snapshot_file(&crate::settings::app::snapshot_dir_for(ctx.data_dir), &tag);

    if ctx.docker.image_exists(&tag).await? {
        if !snap.is_file() {
            log("스냅샷이 없어 저장하는 중".into());
            ctx.docker.save_image(&tag, &snap).await?;
        }
        return Ok(tag);
    }
    if snap.is_file() {
        log(format!("저장된 스냅샷에서 실행 환경을 불러오는 중: {}", snap.display()));
        ctx.docker.load_image(&snap, |l| log(l)).await?;
        if ctx.docker.image_exists(&tag).await? {
            log("실행 환경을 불러왔습니다".into());
            return Ok(tag);
        }
        log("스냅샷이 지금 설계도와 맞지 않아 새로 빌드합니다".into());
    }
    log("실행 환경 이미지를 처음 만드는 중입니다. 몇 분 걸립니다".into());
    ctx.docker.build_env_locked(ctx.project_dir, &tag, |l| log(l)).await?;
    log("빌드가 끝났습니다. 다음부터 빨리 쓰도록 스냅샷을 저장하는 중".into());
    let bytes = ctx.docker.save_image(&tag, &snap).await?;
    log(format!("스냅샷 저장 ({:.1} GB)", bytes as f64 / 1e9));
    Ok(tag)
}

// ---- 호스트 폴더 다루기 ----

fn skipped(rel: &str) -> bool {
    if SKIP_DIRS.iter().any(|s| rel == *s || rel.starts_with(&format!("{s}/"))) {
        return true;
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| SKIP_NAMES.contains(p)) {
        return true;
    }
    // Claude Code가 만든 작업 사본 (프로젝트를 통째로 한 벌 더 들고 있다)
    if parts.windows(2).any(|w| w == [".claude", "worktrees"]) {
        return true;
    }
    // Tauri 모바일 프로젝트의 빌드 산출물: gen/android/**/build, gen/apple/build, gen/apple/DerivedData
    parts.windows(2).position(|w| w[0] == "gen" && (w[1] == "android" || w[1] == "apple"))
        .is_some_and(|i| parts[i + 2..].iter().any(|p| *p == "build" || *p == "DerivedData"))
}

/// 폴더 안 파일 목록 (상대 경로, `/` 구분). 빼는 폴더는 건너뛴다.
pub fn list_files(root: &Path) -> std::io::Result<Vec<String>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
        let Ok(rd) = std::fs::read_dir(dir) else { return Ok(()) };
        for e in rd {
            let e = e?;
            let path = e.path();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if skipped(&rel) {
                continue;
            }
            let ft = e.file_type()?;
            if ft.is_dir() {
                walk(root, &path, out)?;
            } else if ft.is_file() {
                out.push(rel);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, root, &mut out)?;
    out.sort();
    Ok(out)
}

/// 프로젝트를 임시 사본 폴더로 복사한다.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<(), RunError> {
    let files = list_files(src).map_err(|e| RunError::Invalid(format!("프로젝트를 읽지 못했습니다: {e}")))?;
    for rel in files {
        let to = dst.join(&rel);
        if let Some(p) = to.parent() {
            std::fs::create_dir_all(p).map_err(|e| RunError::Invalid(e.to_string()))?;
        }
        std::fs::copy(src.join(&rel), &to).map_err(|e| RunError::Invalid(format!("{rel} 복사 실패: {e}")))?;
    }
    Ok(())
}

/// 폴더를 UID 1000 소유 tar로 묶는다 (컨테이너 /workspace용).
pub fn project_tar(dir: &Path) -> Result<Vec<u8>, RunError> {
    let files = list_files(dir).map_err(|e| RunError::Invalid(e.to_string()))?;
    let mut b = tar::Builder::new(Vec::new());
    let mut dirs = std::collections::BTreeSet::new();
    let mut total = 0u64;
    for rel in &files {
        let parts: Vec<&str> = rel.split('/').collect();
        for i in 1..parts.len() {
            dirs.insert(parts[..i].join("/"));
        }
    }
    let header = |dir: bool, size: u64| {
        let mut h = tar::Header::new_gnu();
        h.set_uid(AGENT_UID as u64);
        h.set_gid(AGENT_GID as u64);
        h.set_mtime(0);
        h.set_mode(if dir { 0o755 } else { 0o644 });
        h.set_entry_type(if dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
        h.set_size(size);
        h
    };
    let err = |e: std::io::Error| RunError::Invalid(format!("프로젝트를 묶지 못했습니다: {e}"));
    for d in &dirs {
        b.append_data(&mut header(true, 0), format!("{d}/"), std::io::empty()).map_err(err)?;
    }
    for rel in &files {
        let path = dir.join(rel);
        let len = std::fs::metadata(&path).map_err(err)?.len();
        total += len;
        if total > MAX_COPY_BYTES {
            return Err(RunError::Invalid("프로젝트가 1GB보다 큽니다".into()));
        }
        b.append_data(&mut header(false, len), rel, std::fs::File::open(&path).map_err(err)?).map_err(err)?;
    }
    b.into_inner().map_err(err)
}

/// (상대 경로, 내용) 목록을 UID 1000 소유 tar로 묶는다.
pub(crate) fn files_tar(files: &[(String, String)]) -> Result<Vec<u8>, RunError> {
    let mut b = tar::Builder::new(Vec::new());
    let mut dirs = std::collections::BTreeSet::new();
    for (path, _) in files {
        let parts: Vec<&str> = path.split('/').collect();
        for i in 1..parts.len() {
            dirs.insert(parts[..i].join("/"));
        }
    }
    let mut add = |path: &str, data: &[u8], dir: bool| -> std::io::Result<()> {
        let mut h = tar::Header::new_gnu();
        h.set_uid(AGENT_UID as u64);
        h.set_gid(AGENT_GID as u64);
        h.set_mode(if dir { 0o755 } else { 0o644 });
        h.set_entry_type(if dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
        h.set_size(data.len() as u64);
        b.append_data(&mut h, if dir { format!("{path}/") } else { path.to_string() }, data)
    };
    for d in &dirs {
        add(d, &[], true).map_err(|e| RunError::Invalid(e.to_string()))?;
    }
    for (path, content) in files {
        add(path, content.as_bytes(), false).map_err(|e| RunError::Invalid(e.to_string()))?;
    }
    b.into_inner().map_err(|e| RunError::Invalid(e.to_string()))
}

// ---- 컨테이너 단계 ----

pub(crate) async fn sh(docker: &DockerManager, task: &TaskId, script: &str, timeout_secs: u64) -> Result<crate::docker::ExecResult, RunError> {
    let mut req = ExecRequest::new(vec!["sh".into(), "-c".into(), script.into()]);
    req.timeout = Duration::from_secs(timeout_secs);
    req.max_output_bytes = 4 * 1024 * 1024;
    Ok(docker.exec(task, req).await?)
}

/// 컨테이너를 새로 만들고, 작업 폴더 묶음(`project_tar`로 만든 것)과 git 기준점, 역할에 맞는 지식 문서를 넣는다.
pub async fn prepare(
    ctx: &RunContext<'_>,
    tid: &TaskId,
    settings: &ProjectSettings,
    image: &str,
    workspace_tar: Vec<u8>,
    role: &str,
    log: &mut (dyn FnMut(&'static str, String) + Send),
) -> Result<(), RunError> {
    // 같은 이름이 남아 있으면 지우고 새로 시작한다 (이전 결과는 이미 사본에 합쳐졌거나 버린 것)
    ctx.docker.remove_task(tid, true).await?;
    let mut spec = TaskContainerSpec::new(tid.clone(), image.to_string());
    spec.limits = ResourceLimits {
        memory_bytes: parse_memory(&settings.environment.memory).unwrap_or(4 * 1024 * 1024 * 1024),
        nano_cpus: (settings.environment.cpus.max(0.5) * 1e9) as i64,
        ..ResourceLimits::default()
    };
    ctx.docker.create_task(&spec).await?;

    log("info", "작업 폴더를 준비하는 중".into());
    ctx.docker.upload_tar(tid, WORKSPACE_DIR, workspace_tar).await?;
    let r = sh(ctx.docker, tid, &format!("cd {WORKSPACE_DIR} && git init -q && {GIT} add -A && {GIT} commit -q --allow-empty -m base && git tag base"), 120).await?;
    if r.exit_code != Some(0) {
        return Err(RunError::Invalid(format!("작업 폴더 준비 실패: {}", r.stderr.trim())));
    }

    let store = Store::new(ctx.project_dir, ctx.data_dir);
    let home = agent_home_files(&store, role);
    log("info", format!("지식 문서 {}개 전달", home.len().saturating_sub(1)));
    upload_home(ctx.docker, tid, &home).await
}

/// 지식 문서를 /home/agent에 넣는다. 세션 볼륨이 남아 있던 컨테이너라면 지난번 문서가 있을 수 있으므로,
/// 지식베이스에서 지운 문서가 남지 않게 먼저 비운다 (Claude 세션 기록은 건드리지 않는다).
pub(crate) async fn upload_home(docker: &DockerManager, tid: &TaskId, home: &[(String, String)]) -> Result<(), RunError> {
    sh(docker, tid, &format!("rm -rf {AGENT_HOME_DIR}/docs {AGENT_HOME_DIR}/.claude/skills {AGENT_HOME_DIR}/.claude/CLAUDE.md"), 30).await?;
    docker.upload_tar(tid, AGENT_HOME_DIR, files_tar(home)?).await?;
    Ok(())
}

/// 외부 MCP 설정이 있으면 컨테이너의 메모리 전용 폴더에 풀어서 넣고, `--mcp-config`에 줄 경로를 돌려준다.
/// `${이름}`은 토큰 저장소의 값으로 바꾼다. 비밀값이 볼륨이나 이미지에 남지 않게, 파일 복사가 아니라
/// 실행(exec)의 환경변수로 넘겨 컨테이너 안에서 쓴다. 설정이 틀렸거나 넣지 못하면 MCP 없이 진행한다.
async fn prepare_mcp(ctx: &RunContext<'_>, tid: &TaskId, label: &str, emit: &mut (dyn FnMut(RunEvent) + Send)) -> Option<String> {
    let mut info = |kind: &'static str, text: String| emit(RunEvent { task: label.to_string(), kind, text });
    let (raw, names) = match crate::settings::mcp::load(ctx.project_dir) {
        Ok(Some(x)) => x,
        Ok(None) => return None,
        Err(e) => {
            info("error", format!("MCP 설정을 읽지 못해 외부 도구 없이 진행합니다: {e}"));
            return None;
        }
    };
    if names.is_empty() {
        return None;
    }
    let (expanded, missing) = crate::settings::mcp::expand(&raw, &ctx.credentials.extra_all());
    if !missing.is_empty() {
        info("error", format!("MCP 설정의 비밀값이 저장되어 있지 않습니다: {}. 앱 설정의 '외부 도구 비밀값'에 추가하세요", missing.join(", ")));
    }
    let path = format!("{}/mcp.json", crate::docker::spec::SECRETS_DIR);
    let mut req = ExecRequest::new(vec!["sh".into(), "-c".into(), format!("umask 077 && printf '%s' \"$OE_MCP_CONFIG\" > {path}")]);
    req.secret_env.push(("OE_MCP_CONFIG".into(), expanded));
    req.redact = ctx.credentials.all_secrets();
    req.timeout = Duration::from_secs(30);
    match ctx.docker.exec(tid, req).await {
        Ok(r) if r.exit_code == Some(0) => {
            info("info", format!("외부 도구(MCP) 연결: {}", names.join(", ")));
            Some(path)
        }
        Ok(r) => {
            info("error", format!("MCP 설정을 넣지 못해 외부 도구 없이 진행합니다: {}", r.stderr.trim()));
            None
        }
        Err(e) => {
            info("error", format!("MCP 설정을 넣지 못해 외부 도구 없이 진행합니다: {e}"));
            None
        }
    }
}

pub struct ClaudeResult {
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub report: String,
    /// 다음 턴에 `--resume`으로 이어 갈 세션 ID
    pub session_id: Option<String>,
    /// 오류 출력(stderr)과 오류로 끝난 결과 문장. 한도 감지·세션 분실 감지에 쓴다 (끝부분만 보관)
    pub errors: String,
    /// 이 턴의 토큰 사용량 (결과 줄이 오지 않았으면 0)
    pub usage: super::Usage,
}

impl ClaudeResult {
    /// 사용량 한도에 걸려 끝났으면 그 안내 문장
    pub fn usage_limit(&self) -> Option<String> {
        if self.exit_code == Some(0) && !self.report.is_empty() {
            return None;
        }
        super::usage_limit(&self.errors).or_else(|| super::usage_limit(&self.report))
    }

    /// 오류 내용을 한 줄로 (화면 표시용)
    pub fn error_summary(&self) -> String {
        let last = self.errors.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("");
        let code = self.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "없음".into());
        if last.is_empty() { format!("종료 코드 {code}") } else { format!("종료 코드 {code} · {}", last.chars().take(160).collect::<String>()) }
    }
}

const ERRORS_KEEP: usize = 4000;

/// Claude 한 턴의 실행 옵션
#[derive(Default)]
pub struct ClaudeOptions<'a> {
    /// 이전 턴의 세션을 이어 간다 (같은 팀원이 앞의 대화를 기억하게)
    pub resume: Option<&'a str>,
    /// 파일을 고치지 못하게 한다 (리더, 리뷰 담당)
    pub read_only: bool,
    /// 쓸 모델 (`--model`). None이면 계정 기본 모델
    pub model: Option<&'a str>,
    /// 작업 강도 (`--effort`). None이면 모델 기본값
    pub effort: Option<&'a str>,
}

/// 컨테이너에서 `claude -p`를 실행한다. 기록은 `emit`으로 넘기고, 마지막 보고와 세션 ID를 돌려준다.
pub async fn run_claude(
    ctx: &RunContext<'_>,
    tid: &TaskId,
    prompt: String,
    minutes: u32,
    label: &str,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Result<ClaudeResult, RunError> {
    run_claude_with(ctx, tid, prompt, minutes, label, ClaudeOptions::default(), emit).await
}

pub async fn run_claude_with(
    ctx: &RunContext<'_>,
    tid: &TaskId,
    prompt: String,
    minutes: u32,
    label: &str,
    opts: ClaudeOptions<'_>,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Result<ClaudeResult, RunError> {
    let token = ctx.credentials.exec_env(Provider::Claude)?;
    let mcp_config = prepare_mcp(ctx, tid, label, emit).await;
    let mut args: Vec<String> = vec![
        "claude".into(),
        "-p".into(),
        prompt,
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--dangerously-skip-permissions".into(),
    ];
    if let Some(id) = opts.resume {
        args.push("--resume".into());
        args.push(id.into());
    }
    // 자리별 모델 (프로젝트 설정 [team]). 이어 가는 세션도 이 모델로 바꿔 이어 간다
    if let Some(m) = opts.model.filter(|m| crate::settings::project::is_model_name(m)) {
        args.push("--model".into());
        args.push(m.into());
    }
    if let Some(e) = opts.effort.filter(|e| crate::settings::project::EFFORTS.contains(e)) {
        args.push("--effort".into());
        args.push(e.into());
    }
    if let Some(path) = mcp_config {
        args.push("--mcp-config".into());
        args.push(path);
    }
    // CLI 자체 서브에이전트는 쓰지 않는다 (기획서 18.1). 읽기 전용이면 파일 수정 도구도 막는다.
    args.push("--disallowedTools".into());
    args.push("Task".into());
    if opts.read_only {
        for t in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
            args.push(t.into());
        }
    }
    let mut req = ExecRequest::new(args);
    req.secret_env.push(token);
    req.redact = ctx.credentials.all_secrets();
    req.timeout = Duration::from_secs(minutes.max(1) as u64 * 60);
    req.max_output_bytes = 8 * 1024 * 1024;
    let mut report = String::new();
    let mut session_id: Option<String> = None;
    let mut errors = String::new();
    let mut usage = super::Usage::default();
    // 마지막 결과 줄 뒤에 온 모델 응답들의 사용량 (응답 ID → 사용량). 결과 줄이 오면 비운다
    let mut pending: std::collections::HashMap<String, super::Usage> = std::collections::HashMap::new();
    let mut keep_error = |text: &str| {
        errors.push_str(text.trim());
        errors.push('\n');
        if errors.len() > ERRORS_KEEP * 2 {
            let cut = errors.len() - ERRORS_KEEP;
            let cut = (cut..errors.len()).find(|i| errors.is_char_boundary(*i)).unwrap_or(errors.len());
            errors.drain(..cut);
        }
    };
    let result = ctx
        .docker
        .exec_with(tid, req, |line, is_err| {
            if is_err {
                if !line.trim().is_empty() {
                    keep_error(line);
                    emit(RunEvent { task: label.to_string(), kind: "error", text: line.to_string() });
                }
                return;
            }
            if let Some(id) = super::session_id_of(line) {
                session_id = Some(id);
            }
            // 결과 줄은 한 번 실행에 여러 번 나올 수 있다: 사용량은 모두 더하고, 보고는 내용이 있는 마지막 것을 쓴다
            if let Some(u) = super::usage_of(line) {
                usage.add_result(&u);
                pending.clear();
            } else if let Some((id, u)) = super::message_usage_of(line) {
                // 결과 줄이 오기 전에 끊길 때를 대비해, 모델 응답마다 붙는 사용량을 따로 모아 둔다
                pending.insert(id, u);
            }
            for e in parse_stream_line(label, line) {
                if e.kind == "result" {
                    if !e.text.trim().is_empty() {
                        report = e.text.clone();
                    }
                } else if e.kind == "error" {
                    keep_error(&e.text);
                }
                emit(e);
            }
        })
        .await?;
    // 시간 초과·중지·한도로 결과 줄 없이 끝났으면, 모아 둔 응답별 사용량으로 그 턴을 센다
    for u in pending.values() {
        usage.add(u);
    }
    if result.secret_leak_detected {
        emit(RunEvent { task: label.to_string(), kind: "error", text: "출력에 토큰이 나타나 가렸습니다".into() });
    }
    Ok(ClaudeResult { exit_code: result.exit_code, timed_out: result.timed_out, report, session_id, errors, usage })
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskOutcome {
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub report: String,
    pub files: Vec<ChangedFile>,
}

/// 계획의 작업 하나를 작업 폴더 묶음(임시 사본을 묶은 것)에서 시작해 실행하고, 바뀐 파일 목록을 돌려준다.
pub async fn run_task(
    ctx: &RunContext<'_>,
    plan: &Plan,
    plan_file: &str,
    task: &PlanTask,
    workspace_tar: Vec<u8>,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Result<TaskOutcome, RunError> {
    let settings = load_settings(ctx.project_dir)?;
    let image = env_image(ctx, &settings).await?;
    let tid = task_container_id(plan_file, &task.id)?;
    let label = task.id.clone();
    {
        let mut log = |kind: &'static str, text: String| emit(RunEvent { task: label.clone(), kind, text });
        prepare(ctx, &tid, &settings, &image, workspace_tar, &task.role, &mut log).await?;
    }
    let minutes = if plan.limits.budget_minutes == 0 { 30 } else { plan.limits.budget_minutes.min(240) };
    emit(RunEvent { task: label.clone(), kind: "info", text: format!("Claude 작업 시작 (최대 {minutes}분)") });
    let r = run_claude(ctx, &tid, task_prompt(plan, task), minutes, &label, emit).await?;
    if r.timed_out {
        let _ = ctx.docker.kill_task(&tid).await;
        emit(RunEvent { task: label.clone(), kind: "error", text: format!("{minutes}분이 지나 작업을 멈췄습니다") });
        return Ok(TaskOutcome { exit_code: None, timed_out: true, report: r.report, files: vec![] });
    }
    let names = sh(ctx.docker, &tid, &format!("cd {WORKSPACE_DIR} && {GIT} add -A && {GIT} diff --cached --name-status base"), 60).await?;
    let files = parse_name_status(&names.stdout, task, &settings.policy.protected);
    Ok(TaskOutcome { exit_code: r.exit_code, timed_out: false, report: r.report, files })
}

/// 컨테이너의 파일들을 호스트 폴더(`dest`)로 가져온다. 삭제는 dest에서도 지운다.
pub async fn copy_out(ctx: &RunContext<'_>, tid: &TaskId, files: &[&ChangedFile], dest: &Path) -> Result<Vec<String>, RunError> {
    let mut done = Vec::new();
    for f in files {
        let target: PathBuf = host_path(dest, &f.path)?;
        if f.status == "D" {
            let _ = std::fs::remove_file(&target);
            done.push(f.path.clone());
            continue;
        }
        if let Some(data) = ctx.docker.download_file(tid, &format!("{WORKSPACE_DIR}/{}", f.path)).await? {
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p).map_err(|e| RunError::Invalid(e.to_string()))?;
            }
            std::fs::write(&target, data).map_err(|e| RunError::Invalid(format!("{} 쓰기 실패: {e}", f.path)))?;
            done.push(f.path.clone());
        }
    }
    Ok(done)
}

// ---- 마지막 확인: 임시 사본 vs 프로젝트 ----

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct ReviewFile {
    /// A(추가) M(수정) D(삭제)
    pub status: String,
    pub path: String,
}

/// 임시 사본과 프로젝트를 비교한다. 보호 경로(.orchestration 등)는 비교에서 뺀다.
pub fn compare(staging: &Path, project: &Path, protected: &[String]) -> Result<Vec<ReviewFile>, RunError> {
    let io = |e: std::io::Error| RunError::Invalid(e.to_string());
    let is_protected = |p: &str| protected.iter().any(|g| super::plan::glob_match(g, p));
    let new: std::collections::BTreeSet<String> = list_files(staging).map_err(io)?.into_iter().filter(|p| !is_protected(p)).collect();
    let old: std::collections::BTreeSet<String> = list_files(project).map_err(io)?.into_iter().filter(|p| !is_protected(p)).collect();
    let mut out = Vec::new();
    for p in new.union(&old) {
        let status = match (new.contains(p), old.contains(p)) {
            (true, false) => "A",
            (false, true) => "D",
            _ => {
                if std::fs::read(staging.join(p)).map_err(io)? == std::fs::read(project.join(p)).map_err(io)? {
                    continue;
                }
                "M"
            }
        };
        out.push(ReviewFile { status: status.into(), path: p.clone() });
    }
    Ok(out)
}

/// 고른 파일만 임시 사본에서 프로젝트로 반영한다.
pub fn apply_review(staging: &Path, project: &Path, changes: &[ReviewFile], paths: &[String]) -> Result<Vec<String>, RunError> {
    let mut done = Vec::new();
    for p in paths {
        let Some(c) = changes.iter().find(|c| &c.path == p) else { continue };
        let to = host_path(project, &c.path)?;
        if c.status == "D" {
            let _ = std::fs::remove_file(&to);
        } else {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent).map_err(|e| RunError::Invalid(e.to_string()))?;
            }
            std::fs::copy(host_path(staging, &c.path)?, &to).map_err(|e| RunError::Invalid(format!("{} 반영 실패: {e}", c.path)))?;
        }
        done.push(c.path.clone());
    }
    Ok(done)
}

/// 한 파일의 변경 내용을 보여줄 짧은 diff (줄 단위, 앞뒤 3줄)
pub fn file_diff(staging: &Path, project: &Path, path: &str) -> Result<String, RunError> {
    let read = |base: &Path| std::fs::read(host_path(base, path)?).ok().map(|b| String::from_utf8_lossy(&b).into_owned()).map(Ok).unwrap_or(Ok::<_, RunError>(String::new()));
    let (old, new) = (read(project)?, read(staging)?);
    let mut out = String::new();
    for d in simple_diff(&old, &new) {
        out.push_str(&d);
        out.push('\n');
        if out.len() > MAX_DIFF_BYTES {
            out.push_str("… (너무 길어 잘랐습니다)\n");
            break;
        }
    }
    Ok(out)
}

/// 아주 단순한 줄 비교: 공통 앞부분·뒷부분을 빼고 가운데를 -/+로 보여준다.
fn simple_diff(old: &str, new: &str) -> Vec<String> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(x, y)| x == y).count();
    let ctx_start = pre.saturating_sub(3);
    let mut out = Vec::new();
    if ctx_start > 0 {
        out.push(format!("@@ {}번째 줄부터 @@", ctx_start + 1));
    }
    for l in &a[ctx_start..pre] {
        out.push(format!("  {l}"));
    }
    for l in &a[pre..a.len() - suf] {
        out.push(format!("- {l}"));
    }
    for l in &b[pre..b.len() - suf] {
        out.push(format!("+ {l}"));
    }
    for l in a[a.len() - suf..].iter().take(3) {
        out.push(format!("  {l}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_ids_from_plan_and_task() {
        assert_eq!(task_container_id("01-foundation.json", "T1").unwrap().as_str(), "01-foundation-t1");
        assert_eq!(task_container_id("My Plan.json", "T2").unwrap().as_str(), "my-plan-t2");
        assert_eq!(task_container_id("20261110-031215-a-very-long-plan-name-that-goes-on.json", "T3").unwrap().as_str().len() <= 40, true);
    }

    fn write(dir: &Path, rel: &str, body: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn skips_build_dirs_at_any_depth() {
        for p in [
            "target", "target/debug/x", "server/target/debug/x", "src-tauri/target/release/a.exe",
            "node_modules/a/index.js", "web/node_modules/a/index.js", ".git/HEAD", "sub/.git/HEAD",
            "src-tauri/gen/android/.gradle/8.14.3/x", "src-tauri/gen/android/app/build/outputs/a.apk",
            "src-tauri/gen/android/buildSrc/build/kotlin/x", "src-tauri/gen/apple/build/x",
            ".claude/worktrees/w1/src/main.rs", ".orchestration/docs/a.md",
        ] {
            assert!(skipped(p), "{p}");
        }
        for p in [
            "src/main.rs", "src/targets.rs", "build/app.js", "web/build/index.html", "scripts/build/run.sh",
            "src-tauri/gen/android/app/src/main/AndroidManifest.xml", "src-tauri/gen/android/build.gradle.kts",
            "src-tauri/gen/schemas/a.json", ".claude/settings.json", ".orchestration/project.toml",
        ] {
            assert!(!skipped(p), "{p}");
        }
    }

    #[test]
    fn tar_skips_build_dirs_and_sets_owner() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "src/main.rs", "fn main(){}");
        write(d.path(), "target/debug/x", "bin");
        write(d.path(), ".orchestration/environment/Dockerfile", "FROM x");
        write(d.path(), ".orchestration/docs/a.md", "doc");
        write(d.path(), ".orchestration/memory/notes.md", "note");
        write(d.path(), ".orchestration/project.toml", "t");
        let bytes = project_tar(d.path()).unwrap();
        let mut ar = tar::Archive::new(&bytes[..]);
        let mut names = Vec::new();
        for e in ar.entries().unwrap() {
            let e = e.unwrap();
            assert_eq!(e.header().uid().unwrap(), 1000);
            names.push(e.path().unwrap().to_string_lossy().trim_end_matches('/').to_string());
        }
        assert!(names.contains(&"src/main.rs".to_string()));
        assert!(names.contains(&"src".to_string()));
        assert!(names.contains(&".orchestration/project.toml".to_string()));
        assert!(!names.iter().any(|n| n.starts_with("target") || n.contains("environment") || n.contains("/docs") || n.contains("/memory")), "{names:?}");
    }

    #[test]
    fn copy_compare_apply_roundtrip() {
        let d = tempfile::tempdir().unwrap();
        let (proj, stage) = (d.path().join("p"), d.path().join("s"));
        write(&proj, "a.txt", "1");
        write(&proj, "gone.txt", "x");
        write(&proj, ".orchestration/project.toml", "t");
        copy_tree(&proj, &stage).unwrap();
        write(&stage, "a.txt", "2");
        write(&stage, "new/b.txt", "b");
        std::fs::remove_file(stage.join("gone.txt")).unwrap();
        write(&stage, ".orchestration/project.toml", "changed");
        let changes = compare(&stage, &proj, &[".orchestration/**".into()]).unwrap();
        let view: Vec<_> = changes.iter().map(|c| (c.status.as_str(), c.path.as_str())).collect();
        assert_eq!(view, vec![("M", "a.txt"), ("D", "gone.txt"), ("A", "new/b.txt")]);
        let done = apply_review(&stage, &proj, &changes, &["a.txt".into(), "new/b.txt".into()]).unwrap();
        assert_eq!(done.len(), 2);
        assert_eq!(std::fs::read_to_string(proj.join("a.txt")).unwrap(), "2");
        assert!(proj.join("gone.txt").exists(), "고르지 않은 삭제는 반영하지 않음");
        assert_eq!(std::fs::read_to_string(proj.join(".orchestration/project.toml")).unwrap(), "t");
    }

    #[test]
    fn simple_diff_shows_changed_middle() {
        let d = simple_diff("a\nb\nc\nd", "a\nB\nc\nd");
        assert_eq!(d, vec!["  a", "- b", "+ B", "  c", "  d"]);
    }
}
