//! 작업 하나를 컨테이너에서 실행하고, 결과를 확인·반영하는 순서 (run/mod.rs 설명 참고).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::plan::{self, Plan, PlanTask};
use super::{ChangedFile, RunError, RunEvent, agent_home_files, host_path, parse_name_status, parse_stream_line, task_prompt};
use crate::credentials::{CredentialStore, Provider};
use crate::docker::env::{self as envimg};
use crate::docker::spec::{AGENT_GID, AGENT_HOME_DIR, AGENT_UID, WORKSPACE_DIR};
use crate::docker::{DockerManager, ExecRequest, ResourceLimits, TaskContainerSpec, TaskId};
use crate::knowledge::Store;
use crate::settings::project::{self, ProjectSettings, parse_memory};

/// 사본에서 빼는 폴더 (빌드 산출물, 다른 저장소 정보)
const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".orchestration/environment"];
/// 프로젝트 사본 크기 상한
const MAX_COPY_BYTES: u64 = 1024 * 1024 * 1024;
/// diff 본문 상한
const MAX_DIFF_BYTES: usize = 400 * 1024;
const GIT: &str = "git -c user.name=OrchestrationEditor -c user.email=agent@orchestration.local -c core.quotepath=off";

/// 계획 파일 이름 + 작업 ID로 컨테이너 이름을 만든다 (예: 01-foundation.json + T1 → 01-foundation-t1)
pub fn task_container_id(plan_file: &str, task_id: &str) -> Result<TaskId, RunError> {
    let stem = plan_file.trim_end_matches(".json");
    let raw: String = format!("{stem}-{task_id}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let trimmed: String = raw.trim_matches('-').chars().take(40).collect();
    Ok(TaskId::parse(&trimmed)?)
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskOutcome {
    pub task: String,
    pub container: String,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    /// Claude의 마지막 보고
    pub report: String,
    pub files: Vec<ChangedFile>,
    pub diff: String,
    pub diff_truncated: bool,
}

pub struct RunContext<'a> {
    pub project_dir: &'a Path,
    pub data_dir: &'a Path,
    pub credentials: &'a CredentialStore,
    pub docker: &'a DockerManager,
}

fn load_settings(dir: &Path) -> Result<ProjectSettings, RunError> {
    project::load(dir)?
        .map(|(s, _)| s)
        .ok_or_else(|| RunError::Invalid("프로젝트 설정이 저장되어 있지 않습니다. 프로젝트 설정 탭에서 저장하세요".into()))
}

fn find_task<'p>(plan: &'p Plan, id: &str) -> Result<&'p PlanTask, RunError> {
    plan.tasks
        .iter()
        .find(|t| t.id.eq_ignore_ascii_case(id))
        .ok_or_else(|| RunError::Invalid(format!("계획에 작업 {id}가 없습니다")))
}

/// 프로젝트 폴더를 tar로 묶는다. 컨테이너 안에서 UID 1000이 쓸 수 있게 소유자를 맞춘다.
pub fn project_tar(dir: &Path) -> Result<Vec<u8>, RunError> {
    fn walk(root: &Path, dir: &Path, b: &mut tar::Builder<Vec<u8>>, total: &mut u64) -> std::io::Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let path = e.path();
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            if SKIP_DIRS.iter().any(|s| rel == *s) {
                continue;
            }
            let meta = e.metadata()?;
            let mut h = tar::Header::new_gnu();
            h.set_uid(AGENT_UID as u64);
            h.set_gid(AGENT_GID as u64);
            h.set_mtime(0);
            if meta.is_dir() {
                h.set_entry_type(tar::EntryType::Directory);
                h.set_mode(0o755);
                h.set_size(0);
                b.append_data(&mut h, format!("{rel}/"), std::io::empty())?;
                walk(root, &path, b, total)?;
            } else if meta.is_file() {
                *total += meta.len();
                if *total > MAX_COPY_BYTES {
                    return Err(std::io::Error::other("프로젝트가 1GB보다 큽니다"));
                }
                h.set_entry_type(tar::EntryType::Regular);
                h.set_mode(0o644);
                h.set_size(meta.len());
                b.append_data(&mut h, &rel, std::fs::File::open(&path)?)?;
            }
        }
        Ok(())
    }
    let mut b = tar::Builder::new(Vec::new());
    let mut total = 0;
    walk(dir, dir, &mut b, &mut total).map_err(|e| RunError::Invalid(format!("프로젝트를 묶지 못했습니다: {e}")))?;
    b.into_inner().map_err(|e| RunError::Invalid(e.to_string()))
}

/// (상대 경로, 내용) 목록을 UID 1000 소유 tar로 묶는다.
fn files_tar(files: &[(String, String)]) -> Result<Vec<u8>, RunError> {
    let mut b = tar::Builder::new(Vec::new());
    let mut dirs = std::collections::BTreeSet::new();
    for (path, _) in files {
        let mut acc = String::new();
        for seg in path.split('/').collect::<Vec<_>>().iter().rev().skip(1).rev() {
            acc = if acc.is_empty() { seg.to_string() } else { format!("{acc}/{seg}") };
            dirs.insert(acc.clone());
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

async fn sh(docker: &DockerManager, task: &TaskId, script: &str, timeout_secs: u64) -> Result<crate::docker::ExecResult, RunError> {
    let mut req = ExecRequest::new(vec!["sh".into(), "-c".into(), script.into()]);
    req.timeout = Duration::from_secs(timeout_secs);
    req.max_output_bytes = 4 * 1024 * 1024;
    Ok(docker.exec(task, req).await?)
}

/// 작업 실행. 진행 상황은 `emit`으로 한 줄씩 넘긴다.
pub async fn run_task(
    ctx: &RunContext<'_>,
    plan_file: &str,
    task_id: &str,
    mut emit: impl FnMut(RunEvent),
) -> Result<TaskOutcome, RunError> {
    let plan = plan::load(ctx.project_dir, plan_file)?;
    let task = find_task(&plan, task_id)?.clone();
    let settings = load_settings(ctx.project_dir)?;
    let tid = task_container_id(plan_file, &task.id)?;
    let info = |emit: &mut dyn FnMut(RunEvent), text: String| emit(RunEvent { task: tid.to_string(), kind: "info", text });

    // 1. 실행 환경 이미지
    if !envimg::has_dockerfile(ctx.project_dir) {
        return Err(RunError::Invalid("실행 환경 설계도(.orchestration/environment/Dockerfile)가 없습니다".into()));
    }
    let hash = envimg::context_hash(ctx.project_dir).map_err(|e| RunError::Invalid(e.to_string()))?;
    let image = envimg::image_tag(&settings.project.name, &hash);
    if !ctx.docker.image_exists(&image).await? {
        return Err(RunError::Invalid(format!("실행 환경 이미지 {image}가 없습니다. 작업 컨테이너 탭에서 '환경 준비'를 먼저 하세요")));
    }

    // 2. 토큰
    let token = ctx.credentials.exec_env(Provider::Claude)?;

    // 3. 컨테이너
    let mut spec = TaskContainerSpec::new(tid.clone(), image.clone());
    spec.limits = ResourceLimits {
        memory_bytes: parse_memory(&settings.environment.memory).unwrap_or(4 * 1024 * 1024 * 1024),
        nano_cpus: (settings.environment.cpus.max(0.5) * 1e9) as i64,
        ..ResourceLimits::default()
    };
    info(&mut emit, format!("컨테이너 준비: {}", tid.container_name()));
    ctx.docker.create_task(&spec).await?;

    // 4. 프로젝트 사본과 git 기준점 (처음 한 번만. 이미 있으면 이어서 작업)
    let has_git = sh(ctx.docker, &tid, &format!("test -d {WORKSPACE_DIR}/.git"), 15).await?.exit_code == Some(0);
    if !has_git {
        info(&mut emit, "프로젝트 사본을 넣는 중…".into());
        ctx.docker.upload_tar(&tid, WORKSPACE_DIR, project_tar(ctx.project_dir)?).await?;
        let r = sh(ctx.docker, &tid, &format!("cd {WORKSPACE_DIR} && git init -q && {GIT} add -A && {GIT} commit -q --allow-empty -m base && git tag base"), 120).await?;
        if r.exit_code != Some(0) {
            return Err(RunError::Invalid(format!("작업 폴더 준비 실패: {}", r.stderr.trim())));
        }
    } else {
        info(&mut emit, "이전 작업 폴더를 이어서 씁니다".into());
    }

    // 5. 지식 문서
    let store = Store::new(ctx.project_dir, ctx.data_dir);
    let home = agent_home_files(&store, &task.role);
    info(&mut emit, format!("지식 문서 {}개를 넣는 중 (역할 {})", home.len(), task.role));
    ctx.docker.upload_tar(&tid, AGENT_HOME_DIR, files_tar(&home)?).await?;

    // 6. Claude 실행
    let minutes = if plan.limits.budget_minutes == 0 { 30 } else { plan.limits.budget_minutes.min(240) };
    let mut req = ExecRequest::new(vec![
        "claude".into(),
        "-p".into(),
        task_prompt(&plan, &task),
        "--output-format".into(),
        "stream-json".into(),
        "--verbose".into(),
        "--dangerously-skip-permissions".into(),
        // CLI 자체 서브에이전트는 쓰지 않는다 (기획서 18.1)
        "--disallowedTools".into(),
        "Task".into(),
    ]);
    req.secret_env.push(token);
    req.redact = ctx.credentials.all_secrets();
    req.timeout = Duration::from_secs(minutes as u64 * 60);
    req.max_output_bytes = 8 * 1024 * 1024;
    info(&mut emit, format!("Claude 실행 (최대 {minutes}분)"));
    let tid_s = tid.to_string();
    let mut report = String::new();
    let result = ctx
        .docker
        .exec_with(&tid, req, |line, is_err| {
            if is_err {
                if !line.trim().is_empty() {
                    emit(RunEvent { task: tid_s.clone(), kind: "error", text: line.to_string() });
                }
                return;
            }
            for e in parse_stream_line(&tid_s, line) {
                if e.kind == "result" {
                    report = e.text.clone();
                }
                emit(e);
            }
        })
        .await?;
    if result.timed_out {
        emit(RunEvent { task: tid_s.clone(), kind: "error", text: format!("{minutes}분이 지나 출력 읽기를 멈췄습니다. 컨테이너를 멈추려면 작업 컨테이너 탭에서 정지하세요") });
    }
    if result.secret_leak_detected {
        emit(RunEvent { task: tid_s.clone(), kind: "error", text: "출력에 토큰이 나타나 가렸습니다".into() });
    }

    // 7. 턴 커밋과 결과
    sh(ctx.docker, &tid, &format!("cd {WORKSPACE_DIR} && {GIT} add -A && ({GIT} diff --cached --quiet || {GIT} commit -q -m turn)"), 120).await?;
    let mut outcome = diff(ctx, plan_file, &task.id).await?;
    outcome.exit_code = result.exit_code;
    outcome.timed_out = result.timed_out;
    outcome.report = report;
    info(&mut emit, format!("바뀐 파일 {}개", outcome.files.len()));
    Ok(outcome)
}

/// 컨테이너 안 작업 결과(base 대비)를 읽는다. 앱을 다시 켠 뒤에도 쓸 수 있다.
pub async fn diff(ctx: &RunContext<'_>, plan_file: &str, task_id: &str) -> Result<TaskOutcome, RunError> {
    let plan = plan::load(ctx.project_dir, plan_file)?;
    let task = find_task(&plan, task_id)?;
    let settings = load_settings(ctx.project_dir)?;
    let tid = task_container_id(plan_file, &task.id)?;
    let names = sh(ctx.docker, &tid, &format!("cd {WORKSPACE_DIR} && {GIT} add -A && {GIT} diff --cached --name-status base"), 60).await?;
    if names.exit_code != Some(0) {
        return Err(RunError::Invalid(format!("변경 목록을 읽지 못했습니다: {}", names.stderr.trim())));
    }
    let files = parse_name_status(&names.stdout, task, &settings.policy.protected);
    let patch = sh(ctx.docker, &tid, &format!("cd {WORKSPACE_DIR} && {GIT} diff --cached --stat base && echo && {GIT} diff --cached base"), 60).await?;
    let mut text = patch.stdout;
    let truncated = text.len() > MAX_DIFF_BYTES || patch.truncated;
    if text.len() > MAX_DIFF_BYTES {
        let mut cut = MAX_DIFF_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    Ok(TaskOutcome {
        task: task.id.clone(),
        container: tid.container_name(),
        exit_code: None,
        timed_out: false,
        report: String::new(),
        files,
        diff: text,
        diff_truncated: truncated,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyReport {
    pub applied: Vec<String>,
    /// (경로, 이유)
    pub skipped: Vec<(String, String)>,
}

/// 사용자가 고른 파일만 호스트 프로젝트에 반영한다. 보호 경로는 고르더라도 반영하지 않는다.
pub async fn apply(ctx: &RunContext<'_>, plan_file: &str, task_id: &str, paths: &[String]) -> Result<ApplyReport, RunError> {
    let current = diff(ctx, plan_file, task_id).await?;
    let tid = task_container_id(plan_file, task_id)?;
    let mut report = ApplyReport { applied: vec![], skipped: vec![] };
    for p in paths {
        let Some(f) = current.files.iter().find(|f| &f.path == p) else {
            report.skipped.push((p.clone(), "변경 목록에 없음".into()));
            continue;
        };
        if f.protected {
            report.skipped.push((p.clone(), "보호 경로".into()));
            continue;
        }
        let dest: PathBuf = host_path(ctx.project_dir, &f.path)?;
        if f.status == "D" {
            match std::fs::remove_file(&dest) {
                Ok(()) => report.applied.push(p.clone()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => report.applied.push(p.clone()),
                Err(e) => report.skipped.push((p.clone(), e.to_string())),
            }
            continue;
        }
        match ctx.docker.download_file(&tid, &format!("{WORKSPACE_DIR}/{}", f.path)).await? {
            Some(data) => {
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| RunError::Invalid(e.to_string()))?;
                }
                std::fs::write(&dest, data).map_err(|e| RunError::Invalid(format!("{} 쓰기 실패: {e}", f.path)))?;
                report.applied.push(p.clone());
            }
            None => report.skipped.push((p.clone(), "컨테이너에서 파일을 찾지 못함".into())),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_ids_from_plan_and_task() {
        assert_eq!(task_container_id("01-foundation.json", "T1").unwrap().as_str(), "01-foundation-t1");
        assert_eq!(task_container_id("My Plan.json", "T2").unwrap().as_str(), "my-plan-t2");
    }

    #[test]
    fn project_tar_skips_build_dirs_and_sets_owner() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::create_dir_all(d.path().join("target/debug")).unwrap();
        std::fs::create_dir_all(d.path().join(".orchestration/environment")).unwrap();
        std::fs::create_dir_all(d.path().join(".orchestration/docs")).unwrap();
        std::fs::write(d.path().join("src/main.rs"), "fn main(){}").unwrap();
        std::fs::write(d.path().join("target/debug/x"), "bin").unwrap();
        std::fs::write(d.path().join(".orchestration/environment/Dockerfile"), "FROM x").unwrap();
        std::fs::write(d.path().join(".orchestration/docs/a.md"), "doc").unwrap();
        let bytes = project_tar(d.path()).unwrap();
        let mut ar = tar::Archive::new(&bytes[..]);
        let mut names = Vec::new();
        for e in ar.entries().unwrap() {
            let e = e.unwrap();
            assert_eq!(e.header().uid().unwrap(), 1000);
            names.push(e.path().unwrap().to_string_lossy().to_string());
        }
        assert!(names.contains(&"src/main.rs".to_string()));
        assert!(names.contains(&".orchestration/docs/a.md".to_string()));
        assert!(!names.iter().any(|n| n.starts_with("target")));
        assert!(!names.iter().any(|n| n.contains("environment")));
    }

    #[test]
    fn files_tar_creates_parent_dirs() {
        let bytes = files_tar(&[(".claude/skills/a/SKILL.md".into(), "x".into()), ("docs/b.md".into(), "y".into())]).unwrap();
        let mut ar = tar::Archive::new(&bytes[..]);
        let names: Vec<String> = ar.entries().unwrap().map(|e| e.unwrap().path().unwrap().to_string_lossy().to_string()).collect();
        for want in [".claude", ".claude/skills", ".claude/skills/a", "docs", ".claude/skills/a/SKILL.md", "docs/b.md"] {
            assert!(names.iter().any(|n| n.trim_end_matches('/') == want), "missing {want}: {names:?}");
        }
    }
}
