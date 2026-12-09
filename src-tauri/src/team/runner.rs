//! 팀 실행 루프. 한 라운드 = 리더 차례 한 번.
//!
//! ```text
//! 실행 환경 준비 → 라운드 1: 리더가 상황 판단·지시 → 팀원들이 동시에 일을 시작
//!                → 팀원 한 명이 끝나면 라운드 2: 리더가 그 보고를 보고 빈자리에 다음 일을 맡김
//!                  (다른 팀원은 그동안 멈추지 않고 계속 일한다) → …
//!                → 리더가 끝났다고 판단 + 일하는 팀원이 없음 → 리뷰 담당이 확인 → 통과하면 결과 확인 단계
//! ```
//! 팀원이 고친 파일은 턴이 끝날 때 팀 작업본(임시 사본)에 합친다. 다음 턴에는 모두가 그 작업본에서 시작한다.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::protocol::{self, LEADER, LeaderTurn, MemberTurn, RosterLine, SYSTEM, USER};
use super::{Member, MemberStatus, MsgKind, TeamHandle, TeamPhase, TeamState};
use crate::credentials::CredentialStore;
use crate::docker::spec::{MEMORY_VOLUME_PREFIX, TEAM_DIR, WORKSPACE_DIR};
use crate::docker::{DockerManager, ResourceLimits, TaskContainerSpec, TaskId};
use crate::knowledge::Store;
use crate::run::engine::{self, ClaudeOptions, RunContext};
use crate::run::plan::PlanTask;
use crate::run::{RunError, RunEvent, agent_home_files, parse_name_status};
use crate::settings::project::{LEADER_SEAT, ProjectSettings, REVIEWER_SEAT, WORKER_SEAT, parse_memory};

/// 한 번에 투입할 수 있는 팀원 수 상한 (컨테이너·비용 보호)
const MAX_MEMBERS: usize = 10;
/// 리더 한 턴의 시간 제한(분)
const LEADER_MINUTES: u32 = 15;
/// 보고를 리더에게 전할 때 자르는 길이
const REPORT_CHARS: usize = 2000;
/// 프롬프트에 붙이는 팀 노트의 최대 길이 (넘으면 앞부분만 붙이고 나머지는 직접 읽게 한다)
const NOTES_CHARS: usize = 6000;
/// 팀 노트 파일 이름 (/team 아래, 그리고 프로젝트의 .orchestration/memory 아래)
pub const NOTES_FILE: &str = "notes.md";
const GIT: &str = "git -c user.name=OrchestrationEditor -c user.email=agent@orchestration.local -c core.quotepath=off";

/// 백그라운드 루프가 가질 수 있게 모두 소유한 실행 재료
#[derive(Clone)]
pub struct TeamDriver {
    pub project_dir: PathBuf,
    pub data_dir: PathBuf,
    pub staging: PathBuf,
    pub credentials: CredentialStore,
    pub docker: DockerManager,
    pub goal: String,
    pub max_rounds: u32,
    pub max_parallel: u32,
    pub member_minutes: u32,
    pub notify: Arc<dyn Fn(&TeamState) + Send + Sync>,
    pub log: Arc<dyn Fn(RunEvent) + Send + Sync>,
}

impl TeamDriver {
    fn ctx(&self) -> RunContext<'_> {
        RunContext { project_dir: &self.project_dir, data_dir: &self.data_dir, credentials: &self.credentials, docker: &self.docker }
    }
}

/// 프로젝트 경로로 만든 짧은 해시 (두 프로젝트가 동시에 돌아도 컨테이너 이름이 겹치지 않게)
pub fn project_key(project_dir: &Path) -> String {
    let key = project_dir.to_string_lossy().to_lowercase();
    let h = key.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    format!("{:06x}", (h as u32) & 0xff_ffff)
}

pub fn leader_container(project_dir: &Path) -> String {
    format!("team-{}-lead", project_key(project_dir))
}

pub fn member_container(project_dir: &Path, index: usize) -> String {
    format!("team-{}-m{index}", project_key(project_dir))
}

/// 팀 작업본 위치: 앱 데이터/runs/<프로젝트 해시>/team/workspace
pub fn staging_dir(data_dir: &Path, project_dir: &Path) -> PathBuf {
    data_dir.join("runs").join(project_key(project_dir)).join("team").join("workspace")
}

// ---- 프로젝트 메모리 ----
// 팀원마다 같은 구조를 다시 훑고 같은 기준 빌드를 다시 만드는 낭비를 줄이려고, 프로젝트마다 공유 메모리를 둔다.
// - Docker 볼륨 `oe-memory-<프로젝트 해시>`를 모든 팀 컨테이너의 /team에 붙인다 (호스트 폴더는 붙이지 않는다).
//   /team/notes.md는 팀이 알아낸 사실, /team/cache/는 다시 만들기 비싼 산출물. 실행이 끝나도 볼륨은 남는다.
// - notes.md의 원본은 프로젝트의 `.orchestration/memory/notes.md`다. 프로젝트 폴더와 함께 옮겨 다니므로
//   다른 PC나 다른 경로에서 열어도 팀이 알아낸 사실이 이어진다. 사람이 앱에서 보고 고칠 수 있게
//   실행을 시작할 때 볼륨에 넣고, 턴이 끝날 때마다 볼륨에서 꺼내 저장한다.
//   (예전에는 앱 데이터의 projects/<경로 해시>/memory에 두었다. 처음 읽을 때 한 번 옮겨 온다.)

/// 프로젝트 메모리 볼륨 이름
pub fn memory_volume(project_dir: &Path) -> String {
    format!("{MEMORY_VOLUME_PREFIX}{}", project_key(project_dir))
}

/// 프로젝트 메모리 폴더: <프로젝트>/.orchestration/memory
pub fn memory_dir(project_dir: &Path) -> PathBuf {
    project_dir.join(crate::settings::project::SETTINGS_DIR).join("memory")
}

/// 예전 위치: 앱 데이터/projects/<프로젝트 경로 해시>/memory
fn legacy_memory_dir(data_dir: &Path, project_dir: &Path) -> PathBuf {
    data_dir.join("projects").join(project_key(project_dir)).join("memory")
}

/// 저장된 팀 노트 (없으면 빈 문자열). 프로젝트에 아직 없고 예전 위치에 있으면 프로젝트로 옮겨 온다.
pub fn read_notes(data_dir: &Path, project_dir: &Path) -> String {
    let file = memory_dir(project_dir).join(NOTES_FILE);
    if let Ok(text) = std::fs::read_to_string(&file) {
        return text;
    }
    let old = std::fs::read_to_string(legacy_memory_dir(data_dir, project_dir).join(NOTES_FILE)).unwrap_or_default();
    if !old.trim().is_empty() {
        let _ = write_notes(project_dir, &old);
    }
    old
}

/// 팀 노트를 프로젝트에 저장한다
pub fn write_notes(project_dir: &Path, text: &str) -> std::io::Result<()> {
    let dir = memory_dir(project_dir);
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(format!("{NOTES_FILE}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join(NOTES_FILE))
}

/// 프롬프트에 붙일 노트: 너무 길면 앞부분만 붙이고 나머지는 직접 읽으라고 적는다
fn notes_for_prompt(d: &TeamDriver) -> String {
    let notes = read_notes(&d.data_dir, &d.project_dir);
    if notes.chars().count() <= NOTES_CHARS {
        return notes;
    }
    let head: String = notes.chars().take(NOTES_CHARS).collect();
    format!("{head}
…(길어서 여기까지만 붙였습니다. 나머지는 `cat {TEAM_DIR}/{NOTES_FILE}`로 읽으세요)")
}

/// 실행을 시작할 때 한 번: 앱에 저장된 노트를 볼륨에 넣고 /team/cache를 만든다.
/// 앱에서 사람이 고친 내용이 이긴다. 앱에 노트가 없으면 볼륨에 있던 것을 그대로 둔다.
async fn seed_memory(d: &TeamDriver, tid: &TaskId) -> Result<(), RunError> {
    let text = read_notes(&d.data_dir, &d.project_dir);
    if memory_dir(&d.project_dir).join(NOTES_FILE).is_file() {
        d.docker.upload_tar(tid, TEAM_DIR, engine::files_tar(&[(NOTES_FILE.to_string(), text)])?).await?;
    }
    engine::sh(&d.docker, tid, &format!("mkdir -p {TEAM_DIR}/cache && touch {TEAM_DIR}/{NOTES_FILE}"), 30).await?;
    Ok(())
}

/// 턴이 끝날 때: 볼륨의 노트를 꺼내 프로젝트에 저장한다. 토큰이 섞여 있으면 가린다.
/// 실패해도 팀 일은 계속한다 (다음 턴에 다시 꺼낸다).
async fn pull_notes(d: &TeamDriver, tid: &TaskId) {
    let Ok(Some(data)) = d.docker.download_file(tid, &format!("{TEAM_DIR}/{NOTES_FILE}")).await else {
        return;
    };
    let mut text = String::from_utf8_lossy(&data).into_owned();
    for secret in d.credentials.all_secrets() {
        if !secret.is_empty() {
            text = text.replace(&secret, "[가림]");
        }
    }
    if text != read_notes(&d.data_dir, &d.project_dir) {
        let _ = write_notes(&d.project_dir, &text);
    }
}

// ---- 컨테이너 ----

/// 팀원(또는 리더) 컨테이너가 없으면 만들고, 역할에 맞는 지식 문서를 넣는다.
/// Claude 세션 기록은 /home/agent 볼륨에 남으므로 다음 턴에 `--resume`으로 이어 갈 수 있다.
/// 컨테이너가 멈춰 있으면(중지·앱 재시작·반영 후) **볼륨은 남기고** 컨테이너만 다시 만든다.
/// 그래야 "이어서 하기"에서 같은 세션을 이어 갈 수 있다.
async fn ensure_container(d: &TeamDriver, tid: &TaskId, settings: &ProjectSettings, image: &str, role: &str) -> Result<(), RunError> {
    // 프로젝트 메모리(/team)가 생기기 전에 만든 컨테이너는 다시 만든다 (볼륨은 남으므로 세션은 이어진다)
    let ready = match d.docker.find_task(tid).await? {
        Some(c) => c.state == "running" && engine::sh(&d.docker, tid, &format!("test -d {TEAM_DIR}"), 15).await?.exit_code == Some(0),
        None => false,
    };
    if !ready {
        d.docker.remove_task(tid, false).await?;
        let mut spec = TaskContainerSpec::new(tid.clone(), image.to_string());
        spec.shared_volume = Some(memory_volume(&d.project_dir));
        spec.limits = ResourceLimits {
            memory_bytes: parse_memory(&settings.environment.memory).unwrap_or(4 * 1024 * 1024 * 1024),
            nano_cpus: (settings.environment.cpus.max(0.5) * 1e9) as i64,
            ..ResourceLimits::default()
        };
        d.docker.create_task(&spec).await?;
    }
    // 팀 공유 폴더를 팀원이 쓸 수 있게 연다 (예전 버전이 만든 컨테이너는 닫힌 채였다)
    d.docker.open_team_dir(tid).await?;
    // 지식 문서와 스킬은 턴마다 다시 넣는다: 팀이 실행 중에 만든 스킬과 새로 붙인 도구 안내가 다음 턴부터 보이게
    let store = Store::new(&d.project_dir, &d.data_dir);
    engine::upload_home(&d.docker, tid, &agent_home_files(&store, role)).await
}

/// 턴 시작: 컨테이너 작업 폴더를 팀 작업본과 똑같이 맞추고, 비교 기준점(turnbase)을 찍는다.
async fn sync_workspace(d: &TeamDriver, tid: &TaskId, tar: Vec<u8>) -> Result<(), RunError> {
    engine::sh(&d.docker, tid, &format!("cd {WORKSPACE_DIR} && find . -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {{}} +"), 120).await?;
    d.docker.upload_tar(tid, WORKSPACE_DIR, tar).await?;
    let r = engine::sh(
        &d.docker,
        tid,
        &format!("cd {WORKSPACE_DIR} && (test -d .git || git init -q) && {GIT} add -A && {GIT} commit -q --allow-empty -m sync && git tag -f turnbase >/dev/null"),
        120,
    )
    .await?;
    if r.exit_code != Some(0) {
        return Err(RunError::Invalid(format!("작업 폴더를 맞추지 못했습니다: {}", r.stderr.trim())));
    }
    Ok(())
}

/// 팀 작업본의 파일별 해시 (같은 라운드의 충돌을 알아내려고 턴 시작 때 찍어 둔다)
fn snapshot_hashes(staging: &Path) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for rel in engine::list_files(staging).unwrap_or_default() {
        if let Ok(data) = std::fs::read(staging.join(&rel)) {
            out.insert(rel, hash_bytes(&data));
        }
    }
    out
}

fn hash_bytes(data: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut h);
    h.finish()
}

// ---- 프로젝트와 맞추기 ----
// 팀은 프로젝트의 사본(팀 작업본)에서 일한다. 그 사이 사람이 PC에서 프로젝트를 고칠 수 있으므로,
// "팀이 마지막으로 본 프로젝트"의 파일별 해시를 기준점(base.json)으로 적어 둔다.
// - 라운드를 시작할 때: 기준점과 달라진 프로젝트 파일(사람이 고친 것)을 작업본으로 가져온다.
//   팀도 같은 파일을 고쳤으면 가져오지 않고 알린다.
// - 자동 반영할 때: 프로젝트 쪽이 기준점 그대로인 파일만 덮어쓴다 (사람이 고친 파일은 남겨 둔다).

/// 파일 경로 → 내용 해시(sha256 앞 16자리)
pub type Hashes = std::collections::BTreeMap<String, String>;

/// 폴더의 파일별 내용 해시. 보호 경로(.orchestration/** 등)와 사본에서 빼는 폴더는 넣지 않는다.
pub fn content_hashes(dir: &Path, protected: &[String]) -> Hashes {
    use sha2::{Digest, Sha256};
    let mut out = Hashes::new();
    for rel in engine::list_files(dir).unwrap_or_default() {
        if protected.iter().any(|g| crate::run::plan::glob_match(g, &rel)) {
            continue;
        }
        if let Ok(data) = std::fs::read(dir.join(&rel)) {
            let hex: String = Sha256::digest(&data).iter().take(8).map(|b| format!("{b:02x}")).collect();
            out.insert(rel, hex);
        }
    }
    out
}

/// 기준점 파일: 앱 데이터/runs/<프로젝트 해시>/team/base.json
pub fn base_file(data_dir: &Path, project_dir: &Path) -> PathBuf {
    staging_dir(data_dir, project_dir).with_file_name("base.json")
}

/// 기준점을 읽는다. 없으면(예전 실행) None — 가져오기와 자동 반영을 하지 않는다.
pub fn load_base(data_dir: &Path, project_dir: &Path) -> Option<Hashes> {
    serde_json::from_str(&std::fs::read_to_string(base_file(data_dir, project_dir)).ok()?).ok()
}

pub fn save_base(data_dir: &Path, project_dir: &Path, base: &Hashes) {
    let path = base_file(data_dir, project_dir);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_string(base) {
        let _ = std::fs::write(path, json);
    }
}

/// 프로젝트에 반영한 파일은 "팀이 본 프로젝트"가 작업본과 같아졌으므로 기준점을 그 내용으로 맞춘다.
pub fn mark_applied(data_dir: &Path, project_dir: &Path, staging: &Path, paths: &[String], protected: &[String]) {
    let Some(mut base) = load_base(data_dir, project_dir) else { return };
    let stage = content_hashes(staging, protected);
    for p in paths {
        match stage.get(p) {
            Some(h) => base.insert(p.clone(), h.clone()),
            None => base.remove(p),
        };
    }
    save_base(data_dir, project_dir, &base);
}

/// 사람이 PC에서 고친 파일을 작업본으로 가져온다. (가져온 파일, 팀도 고쳐서 가져오지 못한 파일)
pub fn pull_project_changes(data_dir: &Path, project_dir: &Path, staging: &Path, protected: &[String]) -> (Vec<String>, Vec<String>) {
    let Some(mut base) = load_base(data_dir, project_dir) else { return (vec![], vec![]) };
    let proj = content_hashes(project_dir, protected);
    let stage = content_hashes(staging, protected);
    let (mut pulled, mut both) = (Vec::new(), Vec::new());
    for (p, hp) in &proj {
        if base.get(p) == Some(hp) {
            continue;
        }
        if stage.get(p) == Some(hp) {
            // 이미 같은 내용 (반영한 직후 등)
            base.insert(p.clone(), hp.clone());
        } else if stage.get(p) == base.get(p) {
            let to = staging.join(p);
            let copied = to.parent().map(std::fs::create_dir_all).transpose().is_ok() && std::fs::copy(project_dir.join(p), &to).is_ok();
            if copied {
                base.insert(p.clone(), hp.clone());
                pulled.push(p.clone());
            }
        } else {
            both.push(p.clone());
        }
    }
    let gone: Vec<String> = base.keys().filter(|p| !proj.contains_key(*p)).cloned().collect();
    for p in gone {
        match stage.get(&p) {
            // 사람이 지웠고 팀은 건드리지 않았다
            Some(hs) if Some(hs) == base.get(&p) => {
                let _ = std::fs::remove_file(staging.join(&p));
                base.remove(&p);
                pulled.push(format!("{p} (삭제)"));
            }
            None => {
                base.remove(&p);
            }
            Some(_) => both.push(p),
        }
    }
    save_base(data_dir, project_dir, &base);
    (pulled, both)
}

/// 자동 반영: 바뀐 파일 가운데 프로젝트 쪽이 기준점 그대로인 것만 프로젝트에 쓴다.
/// (반영한 파일, 사람이 고쳐서 남겨 둔 파일). 기준점이 없으면 None.
pub fn auto_apply(data_dir: &Path, project_dir: &Path, staging: &Path, review: &[engine::ReviewFile], protected: &[String]) -> Result<Option<(Vec<String>, Vec<String>)>, RunError> {
    let Some(base) = load_base(data_dir, project_dir) else { return Ok(None) };
    let proj = content_hashes(project_dir, protected);
    let (go, kept): (Vec<String>, Vec<String>) = review.iter().map(|f| f.path.clone()).partition(|p| proj.get(p) == base.get(p));
    let done = engine::apply_review(staging, project_dir, review, &go)?;
    mark_applied(data_dir, project_dir, staging, &done, protected);
    Ok(Some((done, kept)))
}

/// 이 프로젝트의 팀 컨테이너(리더, 팀원)를 모두 지운다.
/// `keep_sessions`가 true면 볼륨(/home/agent의 Claude 세션)은 남겨 "이어서 하기"에서 같은 대화를 이어 간다.
pub async fn remove_team_containers(docker: &DockerManager, project_dir: &Path, keep_sessions: bool) {
    let mut names = vec![leader_container(project_dir)];
    names.extend((1..=MAX_MEMBERS).map(|i| member_container(project_dir, i)));
    for n in names {
        if let Ok(tid) = TaskId::parse(&n) {
            let _ = docker.remove_task(&tid, !keep_sessions).await;
        }
    }
}

/// 셸에 넘길 글자를 작은따옴표로 감싼다
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// 같은 라운드에 다른 팀원이 먼저 고친 파일을 줄 단위로 합친다 (3-way: 턴 시작 때 내용 · 이 팀원 것 · 작업본의 지금 내용).
/// 서로 다른 곳을 고쳤으면 합친 결과를 작업본에 쓰고 true. 같은 줄이 겹치거나 글자 파일이 아니면 false.
/// git은 컨테이너 안의 것을 쓴다 (호스트와 사용자 프로젝트에는 git을 쓰지 않는다).
async fn merge_into_staging(d: &TeamDriver, tid: &TaskId, path: &str, status: &str) -> Result<bool, RunError> {
    if status == "D" {
        return Ok(false);
    }
    let target = crate::run::host_path(&d.staging, path)?;
    let Ok(bytes) = std::fs::read(&target) else { return Ok(false) };
    let Ok(theirs) = String::from_utf8(bytes) else { return Ok(false) };
    d.docker.upload_tar(tid, "/tmp", engine::files_tar(&[("oe-merge-theirs".to_string(), theirs)])?).await?;
    let script = format!(
        "cd {WORKSPACE_DIR} && (git show {base} > /tmp/oe-merge-base 2>/dev/null || : > /tmp/oe-merge-base) && git merge-file -p {mine} /tmp/oe-merge-base /tmp/oe-merge-theirs > /tmp/oe-merge-out",
        base = sh_quote(&format!("turnbase:{path}")),
        mine = sh_quote(path),
    );
    if engine::sh(&d.docker, tid, &script, 60).await?.exit_code != Some(0) {
        return Ok(false);
    }
    let Some(merged) = d.docker.download_file(tid, "/tmp/oe-merge-out").await? else { return Ok(false) };
    std::fs::write(&target, merged).map_err(|e| RunError::Invalid(format!("{path} 쓰기 실패: {e}")))?;
    Ok(true)
}

// ---- 사람이 붙인 파일 ----
// 사람이 말에 붙인 이미지·파일은 앱 데이터에 사본을 두었다가, 리더 턴을 시작할 때 팀 공유 볼륨의
// /team/inbox에 넣는다. 공유 볼륨이라 리더가 팀원에게 경로만 알려 주면 누구나 열 수 있다.

/// 컨테이너 안에서 첨부 파일이 놓이는 폴더
pub const INBOX_DIR: &str = "/team/inbox";

/// 아직 넣지 않은 첨부 파일을 /team/inbox에 넣는다. 실패하면 다음 턴에 다시 넣도록 되돌려 둔다.
async fn upload_attachments(h: &TeamHandle, d: &TeamDriver, tid: &TaskId) {
    let files: Vec<PathBuf> = h.pending_files.lock().map(|mut f| std::mem::take(&mut *f)).unwrap_or_default();
    if files.is_empty() {
        return;
    }
    let sent = async {
        let mut b = tar::Builder::new(Vec::new());
        let header = |dir: bool, size: u64| {
            let mut hd = tar::Header::new_gnu();
            hd.set_uid(crate::docker::spec::AGENT_UID as u64);
            hd.set_gid(crate::docker::spec::AGENT_GID as u64);
            hd.set_mode(if dir { 0o755 } else { 0o644 });
            hd.set_entry_type(if dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
            hd.set_size(size);
            hd
        };
        let io = |e: std::io::Error| RunError::Invalid(format!("첨부 파일을 묶지 못했습니다: {e}"));
        b.append_data(&mut header(true, 0), "inbox/", std::io::empty()).map_err(io)?;
        for f in &files {
            let Some(name) = f.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
            let data = std::fs::read(f).map_err(io)?;
            b.append_data(&mut header(false, data.len() as u64), format!("inbox/{name}"), &data[..]).map_err(io)?;
        }
        d.docker.upload_tar(tid, TEAM_DIR, b.into_inner().map_err(io)?).await?;
        Ok::<(), RunError>(())
    }
    .await;
    if let Err(e) = sent {
        notify(h, d, |s| {
            s.push(SYSTEM, None, MsgKind::System, format!("첨부 파일을 팀에 전하지 못했습니다. 다음 턴에 다시 시도합니다: {e}"));
        });
        if let Ok(mut f) = h.pending_files.lock() {
            f.extend(files);
        }
    }
}

// ---- 팀이 스스로 갖추는 스킬과 외부 도구 ----
// 사람이 설정 화면에서 넣는 것이 아니라, 리더와 팀원이 응답의 JSON으로 정하면 앱이 설정 파일에 대신 적는다
// (에이전트는 .orchestration을 직접 고칠 수 없다). 사람에게는 사람만 줄 수 있는 것만 묻는다: 토큰 값과 그 토큰을 넘겨도 되는지.

/// 팀이 만든 문서의 출처 표시. 사람이 쓴 문서는 팀이 덮어쓰지 못하게 구분한다
const TEAM_SOURCE: &str = "팀이 작성";
/// 한 턴에 받을 수 있는 스킬·서버 수
const MAX_SETUP_ITEMS: usize = 5;
const MAX_SKILL_CHARS: usize = 20_000;

/// 팀이 쓴 절차를 지식베이스의 '절차(skill)' 문서로 저장한다. 저장한 이름을 돌려준다.
fn save_skills(d: &TeamDriver, drafts: &[protocol::SkillDraft]) -> Vec<String> {
    use crate::knowledge::{DocMeta, Mode, Scope, dates};
    let store = Store::new(&d.project_dir, &d.data_dir);
    let secrets = d.credentials.all_secrets();
    let mut saved = Vec::new();
    for s in drafts.iter().take(MAX_SETUP_ITEMS) {
        let id = s.name.trim().to_ascii_lowercase();
        let ok_name = (3..=40).contains(&id.len()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && !id.starts_with('-');
        let mut body: String = s.body.trim().chars().take(MAX_SKILL_CHARS).collect();
        if !ok_name || body.is_empty() {
            continue;
        }
        for secret in secrets.iter().filter(|x| x.len() >= 8) {
            body = body.replace(secret.as_str(), "[가림]");
        }
        // 사람이 쓴 같은 이름의 문서는 건드리지 않는다
        if store.get(Scope::Team, &id).is_ok_and(|doc| doc.meta.source != TEAM_SOURCE) {
            continue;
        }
        let description: String = s.description.trim().replace('\n', " ").chars().take(300).collect();
        let meta = DocMeta { title: id.clone(), mode: Mode::Skill, roles: vec![], description, as_of: dates::format(dates::today()), source: TEAM_SOURCE.into() };
        if store.save(Scope::Team, Some(&id), meta, &body).is_ok() {
            saved.push(id);
        }
    }
    saved
}

/// 리더가 정한 MCP 서버를 연결한다. 토큰이 필요 없는 서버는 바로 적고, 토큰을 넘기는 서버는 사람이 허용할 때까지 기다린다.
/// 리더에게 돌려줄 결과 문장들을 돌려준다.
async fn connect_tools(h: &TeamHandle, d: &TeamDriver, requests: &[protocol::McpRequest], no_wait: bool) -> Vec<String> {
    use crate::settings::mcp;
    let mut notes = Vec::new();
    let mut gated: Vec<(String, &protocol::McpRequest, Vec<String>)> = Vec::new();
    let connect = |name: &str, r: &protocol::McpRequest, notes: &mut Vec<String>| match mcp::upsert(&d.project_dir, name, &r.config) {
        Ok(()) => {
            let why = if r.why.trim().is_empty() { String::new() } else { format!(" — {}", truncate(r.why.trim(), 200)) };
            notify(h, d, |s| {
                s.push(SYSTEM, None, MsgKind::System, format!("리더가 외부 도구 {name}을(를) 연결했습니다 ({}){why}", mcp::describe(&r.config)));
            });
            notes.push(format!("외부 도구 {name}을(를) 연결했습니다. 다음 턴부터 mcp__{name}__… 도구로 쓸 수 있습니다"));
        }
        Err(e) => notes.push(format!("외부 도구 {name}을(를) 연결하지 못했습니다: {e}")),
    };
    for r in requests.iter().take(MAX_SETUP_ITEMS) {
        let name = r.name.trim().to_string();
        let one = serde_json::json!({ "mcpServers": { name.as_str(): r.config } });
        if let Err(e) = mcp::validate(&one.to_string()) {
            notes.push(format!("외부 도구 {name}의 설정이 올바르지 않아 연결하지 않았습니다: {e}"));
            continue;
        }
        let refs = mcp::secret_refs(&r.config.to_string());
        if refs.is_empty() {
            connect(&name, r, &mut notes);
        } else {
            gated.push((name, r, refs));
        }
    }
    if gated.is_empty() {
        return notes;
    }
    if no_wait {
        notes.push("토큰이 필요한 외부 도구는 마무리 턴이라 연결하지 않았습니다. 이어서 할 때 다시 요청하세요".into());
        return notes;
    }
    // 토큰을 넘기는 서버: 어디로 무엇을 넘기는지 보여 주고 사람의 허용을 기다린다
    let saved: Vec<String> = d.credentials.extra_all().into_iter().map(|(n, _)| n).collect();
    let mut missing: Vec<String> = Vec::new();
    for (_, _, refs) in &gated {
        for n in refs {
            if !saved.contains(n) && !missing.contains(n) {
                missing.push(n.clone());
            }
        }
    }
    let pending = super::PendingSetup {
        servers: gated
            .iter()
            .map(|(name, r, refs)| super::PendingServer { name: name.clone(), summary: mcp::describe(&r.config), why: truncate(r.why.trim(), 300), secrets: refs.clone() })
            .collect(),
        missing_secrets: missing,
    };
    let names: Vec<&str> = gated.iter().map(|(n, _, _)| n.as_str()).collect();
    let question = format!("외부 도구 {}을(를) 연결하려면 토큰이 필요합니다. 아래에서 값을 넣고 연결을 허용해 주세요", names.join(", "));
    if let Ok(mut a) = h.setup_answer.lock() {
        *a = None;
    }
    notify(h, d, |s| {
        s.push(LEADER, Some(USER), MsgKind::Question, question.clone());
        s.question = Some(question.clone());
        s.pending_setup = Some(pending.clone());
        s.phase = TeamPhase::WaitingUser;
    });
    let mut allowed = false;
    loop {
        if h.cancel.load(Ordering::SeqCst) {
            break;
        }
        if let Some(a) = h.setup_answer.lock().ok().and_then(|mut a| a.take()) {
            allowed = a;
            break;
        }
        // 깨우는 신호를 놓쳐도 곧 다시 확인한다
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), h.wake.notified()).await;
    }
    notify(h, d, |s| {
        s.question = None;
        s.pending_setup = None;
        s.phase = TeamPhase::Running;
        s.push(USER, Some(LEADER), MsgKind::User, if allowed { "외부 도구 연결을 허용했습니다" } else { "외부 도구 연결을 허용하지 않았습니다" });
    });
    if !allowed {
        notes.push(format!("사람이 외부 도구 {} 연결을 허용하지 않았습니다. 이 도구 없이 진행하세요", names.join(", ")));
        return notes;
    }
    let saved: Vec<String> = d.credentials.extra_all().into_iter().map(|(n, _)| n).collect();
    for (name, r, refs) in &gated {
        connect(name, r, &mut notes);
        let still: Vec<&String> = refs.iter().filter(|n| !saved.contains(n)).collect();
        if !still.is_empty() {
            notes.push(format!("외부 도구 {name}에 넘길 값이 아직 없습니다: {}. 인증이 필요한 기능은 실패할 수 있습니다", still.iter().map(|x| x.as_str()).collect::<Vec<_>>().join(", ")));
        }
    }
    notes
}

// ---- 팀원 한 턴 ----

struct MemberJob {
    name: String,
    role: String,
    can_write: bool,
    task: String,
    inbox: Vec<String>,
    first: bool,
    final_check: bool,
    session: Option<String>,
    container: String,
    team: Vec<String>,
    /// 이 일을 맡긴 리더 차례 (보고를 그 차례의 지시에 붙여 보여 준다)
    round: u32,
}

struct MemberOutcome {
    name: String,
    round: u32,
    body: String,
    actions: protocol::MemberActions,
    merged: Vec<String>,
    conflicts: Vec<String>,
    tools: Vec<String>,
    session: Option<String>,
    error: Option<String>,
    /// 사용량 한도에 걸렸으면 그 안내 (팀 전체를 멈춘다)
    limit: Option<String>,
    /// 턴이 중간에 끊겼는데 거기까지의 변경을 합쳤는지
    partial: bool,
    /// 다른 팀원이 먼저 바꿨지만 이 팀원 것으로 덮어쓴 잠금 파일
    lock_overwritten: Vec<String>,
    /// 다른 팀원도 고쳤지만 줄 단위로 합친 파일
    auto_merged: Vec<String>,
    /// 이 턴의 토큰 사용량
    usage: crate::run::Usage,
}

/// 의존성 잠금 파일인지. 여러 팀원이 같은 라운드에 고쳐도 빌드 도구가 다시 만들 수 있어 충돌로 빼지 않는다.
fn is_lock_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.lock" | "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "poetry.lock" | "uv.lock" | "Pipfile.lock" | "go.sum" | "composer.lock" | "Gemfile.lock"
    )
}

/// Claude 한 턴. 이어 가려던 세션을 찾지 못하면(볼륨이 지워진 경우) 처음 턴용 프롬프트로 새 세션을 연다.
/// `prompt(first)`: first가 true면 처음 턴용(목표·규칙 전체), false면 이어 가는 턴용 프롬프트.
#[allow(clippy::too_many_arguments)]
async fn claude_turn(
    d: &TeamDriver,
    tid: &TaskId,
    prompt: impl Fn(bool) -> String,
    session: Option<&str>,
    minutes: u32,
    label: &str,
    read_only: bool,
    model: Option<&str>,
    effort: Option<&str>,
    emit: &mut (dyn FnMut(RunEvent) + Send),
) -> Result<engine::ClaudeResult, RunError> {
    let r = engine::run_claude_with(&d.ctx(), tid, prompt(session.is_none()), minutes, label, ClaudeOptions { resume: session, read_only, model, effort }, emit).await?;
    if session.is_some() && r.exit_code != Some(0) && crate::run::resume_missing(&r.errors) {
        emit(RunEvent { task: label.to_string(), kind: "info", text: "이전 대화를 찾지 못해 새 세션으로 시작합니다".into() });
        return engine::run_claude_with(&d.ctx(), tid, prompt(true), minutes, label, ClaudeOptions { resume: None, read_only, model, effort }, emit).await;
    }
    Ok(r)
}

async fn member_turn(h: &TeamHandle, d: &TeamDriver, job: MemberJob, settings: &ProjectSettings, image: &str) -> MemberOutcome {
    let mut out = MemberOutcome {
        name: job.name.clone(),
        round: job.round,
        body: String::new(),
        actions: Default::default(),
        merged: vec![],
        conflicts: vec![],
        tools: vec![],
        session: job.session.clone(),
        error: None,
        limit: None,
        partial: false,
        lock_overwritten: vec![],
        auto_merged: vec![],
        usage: Default::default(),
    };
    notify(h, d, |s| {
        if let Some(m) = s.member_mut(&job.name) {
            m.status = MemberStatus::Working;
            m.turn_started = Some(crate::run::session::now());
        }
    });
    let result: Result<(), RunError> = async {
        let tid = TaskId::parse(&job.container)?;
        ensure_container(d, &tid, settings, image, &job.role).await?;
        let (tar, before) = {
            let _g = h.staging_lock.lock().await;
            (engine::project_tar(&d.staging)?, snapshot_hashes(&d.staging))
        };
        sync_workspace(d, &tid, tar).await?;

        let notes = notes_for_prompt(d);
        let prompt = |first: bool| {
            protocol::member_prompt(&MemberTurn {
                name: &job.name,
                role: &job.role,
                can_write: job.can_write,
                goal: &d.goal,
                task: &job.task,
                team: &job.team,
                inbox: &job.inbox,
                first: first || job.first,
                final_check: job.final_check,
                notes: &notes,
            })
        };
        let log = d.log.clone();
        let label = job.name.clone();
        let mut tools = Vec::new();
        let mut emit = |e: RunEvent| {
            if e.kind == "tool" && tools.len() < 40 {
                tools.push(e.text.clone());
            }
            h.push_log(&e);
            log(e);
        };
        let r = claude_turn(d, &tid, prompt, job.session.as_deref(), d.member_minutes, &label, !job.can_write || job.final_check, settings.team.model_for(&job.role), settings.team.effort(), &mut emit).await;
        // 턴이 실패해도 그때까지 적은 노트는 건진다
        pull_notes(d, &tid).await;
        let r = r?;
        out.usage = r.usage;
        out.tools = tools;
        out.session = r.session_id.clone().or(job.session.clone());
        // 시간 초과면 컨테이너는 살려 두고 Claude 프로세스만 끈다 (거기까지 고친 파일을 꺼내 중간 저장하려고).
        // 프로세스를 끄지 못하면 컨테이너째 멈추고 중간 저장은 건너뛴다.
        let mut container_alive = true;
        if r.timed_out {
            let killed = engine::sh(&d.docker, &tid, "pkill -f '[c]laude' ; sleep 1 ; true", 30).await.map(|x| x.exit_code == Some(0)).unwrap_or(false);
            if !killed {
                let _ = d.docker.kill_task(&tid).await;
                container_alive = false;
            }
            out.error = Some(format!("{}분 안에 끝나지 않아 멈췄습니다", d.member_minutes));
        } else if let Some(l) = r.usage_limit() {
            out.error = Some(format!("사용량 한도에 걸려 일을 마치지 못했습니다 ({l})"));
            out.limit = Some(l);
        } else if r.exit_code != Some(0) {
            out.error = Some(format!("Claude가 오류로 끝났습니다 ({})", r.error_summary()));
        }
        let (body, actions) = protocol::parse_member(&r.report);
        out.body = body;
        out.actions = actions;

        // 고친 파일을 팀 작업본에 합친다 (쓰기 가능한 팀원).
        // 한도·시간 초과·오류로 중간에 끊긴 턴도 거기까지 고친 파일은 **중간 저장**으로 합친다.
        // 그러지 않으면 다음 턴 시작 때 작업 폴더를 작업본으로 다시 맞추면서 그 작업이 사라진다.
        // 덜 된 코드일 수 있다는 것은 리더에게 알리고(record_outcome), 마무리는 리더가 다시 맡긴다.
        out.partial = out.error.is_some();
        if job.can_write && !job.final_check && container_alive {
            let names = engine::sh(&d.docker, &tid, &format!("cd {WORKSPACE_DIR} && {GIT} add -A && {GIT} diff --cached --name-status turnbase"), 60).await?;
            let any = PlanTask { owns: vec!["**".into()], ..Default::default() };
            let changed = parse_name_status(&names.stdout, &any, &settings.policy.protected);
            let _g = h.staging_lock.lock().await;
            let now = snapshot_hashes(&d.staging);
            let mut mergeable = Vec::new();
            for f in &changed {
                if f.protected {
                    out.conflicts.push(format!("{} (보호 경로라 합치지 않음)", f.path));
                } else if now.get(&f.path) != before.get(&f.path) && is_lock_file(&f.path) {
                    // 잠금 파일(Cargo.lock 등)은 의존성을 바꾼 팀원마다 같이 바뀐다. 건너뛰면 새 의존성이
                    // 빠진 채 남으므로 나중 것으로 덮어쓰고, 빌드 도구가 다음 빌드 때 다시 맞추게 한다.
                    out.lock_overwritten.push(f.path.clone());
                    mergeable.push(f);
                } else if now.get(&f.path) != before.get(&f.path) {
                    // 이 팀원이 일하는 동안 다른 팀원이 같은 파일을 먼저 합쳤다. 서로 다른 곳을 고쳤으면 줄 단위로 합친다
                    match merge_into_staging(d, &tid, &f.path, &f.status).await {
                        Ok(true) => out.auto_merged.push(f.path.clone()),
                        _ => out.conflicts.push(format!("{} (같은 라운드에 다른 팀원도 고쳤고, 같은 줄이 겹쳐 합치지 못함)", f.path)),
                    }
                } else {
                    mergeable.push(f);
                }
            }
            out.merged = engine::copy_out(&d.ctx(), &tid, &mergeable, &d.staging).await?;
            out.merged.extend(out.auto_merged.iter().cloned());
        }
        Ok(())
    }
    .await;
    if let Err(e) = result {
        out.error = Some(e.to_string());
    }
    out
}

// ---- 루프 ----

fn notify(h: &TeamHandle, d: &TeamDriver, f: impl FnOnce(&mut TeamState)) {
    let s = h.update(f);
    (d.notify)(&s);
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n).collect::<String>()) }
}

/// 사람의 말을 꺼내 대화와 리더 우편함에 넣는다.
fn take_user_messages(h: &TeamHandle) -> Vec<String> {
    h.user_inbox.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
}

/// 멈췄던 팀을 다시 시작할 때 리더에게 주는 요약.
/// 리더 세션이 살아 있으면 앞의 대화를 기억하지만, 세션을 잃었을 수도 있으니 늘 함께 준다.
fn resume_brief(s: &TeamState) -> String {
    let mut b = String::from("팀이 멈췄다가 다시 시작합니다.");
    if let Some(l) = &s.limit {
        b.push_str(&format!(" 멈춘 이유: 사용량 한도 ({l})."));
    } else if let Some(m) = s.messages.iter().rev().find(|m| m.kind == MsgKind::System) {
        b.push_str(&format!(" 마지막 안내: {}.", truncate(&m.text, 200)));
    }
    b.push_str(" 팀 작업본에는 지금까지 합친 결과가 그대로 있습니다. 마치지 못한 일은 다시 맡기세요.\n지금까지의 대화 (최근 것부터 거꾸로가 아니라 순서대로):");
    let skip = s.messages.len().saturating_sub(30);
    for m in &s.messages[skip..] {
        let to = m.to.as_deref().map(|t| format!(" → {t}")).unwrap_or_default();
        b.push_str(&format!("\n- {}{to}: {}", m.from, truncate(&m.text.replace('\n', " "), 300)));
    }
    if !s.members.is_empty() {
        b.push_str("\n팀원 마지막 상태:");
        for m in &s.members {
            let st = match m.status {
                MemberStatus::Failed => "지난 턴 실패",
                MemberStatus::Limited => "사용량 한도로 턴을 마치지 못함",
                MemberStatus::Working => "일하다 멈춤",
                MemberStatus::Idle => "쉬는 중",
            };
            b.push_str(&format!("\n- {}({}) {st}, 마지막 일: {}", m.name, m.role, truncate(&m.task, 200)));
        }
    }
    b
}

/// 지금 일하는 팀원 턴들.
/// 예전에는 맡긴 팀원이 **모두** 끝나야 리더가 다음 일을 정해서, 먼저 끝난 팀원이 가장 늦은 팀원을 기다리며 놀았다
/// (기록상 팀원 시간의 절반 이상). 이제는 한 명이 끝날 때마다 리더 차례가 오고, 나머지는 그동안 계속 일한다.
struct Crew {
    running: tokio::task::JoinSet<MemberOutcome>,
    /// 동시 실행 수가 차서 아직 시작하지 못한 일 (자리가 나면 리더 차례 없이 바로 시작한다)
    queued: std::collections::VecDeque<MemberJob>,
    /// 누군가 사용량 한도에 걸렸으면 그 안내 (같은 계정이라 다른 팀원도 곧 걸리므로 새 턴을 띄우지 않는다)
    limit: Option<String>,
    max_parallel: usize,
}

/// 팀원 결과를 받아 둘 곳 (리더의 다음 차례에 전한다)
struct Inbox<'a> {
    changed: &'a mut Vec<String>,
    leader: &'a mut Vec<String>,
}

impl Crew {
    fn new(max_parallel: u32) -> Self {
        Self { running: tokio::task::JoinSet::new(), queued: Default::default(), limit: None, max_parallel: max_parallel.max(1) as usize }
    }

    fn busy(&self) -> bool {
        !self.running.is_empty() || !self.queued.is_empty()
    }

    fn working(&self) -> usize {
        self.running.len() + self.queued.len()
    }

    fn push(&mut self, job: MemberJob) {
        self.queued.push_back(job);
    }

    /// 빈자리만큼 기다리던 일을 시작한다
    fn fill(&mut self, h: &Arc<TeamHandle>, d: &TeamDriver, settings: &ProjectSettings, image: &str) {
        while self.limit.is_none() && !h.cancel.load(Ordering::SeqCst) && self.running.len() < self.max_parallel {
            let Some(job) = self.queued.pop_front() else { break };
            let (hh, dd, ss, ii) = (h.clone(), d.clone(), settings.clone(), image.to_string());
            self.running.spawn(async move { member_turn(&hh, &dd, job, &ss, &ii).await });
        }
    }

    fn record(&mut self, h: &TeamHandle, d: &TeamDriver, res: Result<MemberOutcome, tokio::task::JoinError>, inbox: &mut Inbox) {
        let Ok(out) = res else { return };
        inbox.changed.extend(out.merged.iter().cloned());
        record_outcome(h, d, &out, inbox.leader);
        self.limit = self.limit.take().or(out.limit.clone());
    }

    /// 이미 끝난 턴의 결과를 기다리지 않고 거둔다
    fn harvest(&mut self, h: &TeamHandle, d: &TeamDriver, inbox: &mut Inbox) {
        while let Some(res) = self.running.try_join_next() {
            self.record(h, d, res, inbox);
        }
    }

    /// 팀원 한 명이 끝나거나, 사람이 말을 걸거나, 중지될 때까지 기다린다. 끝난 결과는 모두 거두고 빈자리를 채운다.
    async fn wait_one(&mut self, h: &Arc<TeamHandle>, d: &TeamDriver, settings: &ProjectSettings, image: &str, inbox: &mut Inbox<'_>) {
        loop {
            if self.running.is_empty() {
                break;
            }
            tokio::select! {
                res = self.running.join_next() => {
                    if let Some(res) = res {
                        self.record(h, d, res, inbox);
                    }
                    break;
                }
                // 깨우는 신호를 놓쳐도 곧 다시 확인한다
                _ = tokio::time::timeout(std::time::Duration::from_secs(2), h.wake.notified()) => {
                    if h.cancel.load(Ordering::SeqCst) || h.user_inbox.lock().map(|v| !v.is_empty()).unwrap_or(false) {
                        break;
                    }
                }
            }
        }
        self.harvest(h, d, inbox);
        self.fill(h, d, settings, image);
    }

    /// 일하는 팀원이 모두 끝날 때까지 기다리고, 시작하지 못한 일은 "대기"로 돌려놓는다 (이어서 하면 리더가 다시 맡긴다)
    async fn drain(&mut self, h: &TeamHandle, d: &TeamDriver, inbox: &mut Inbox<'_>) {
        while let Some(res) = self.running.join_next().await {
            self.record(h, d, res, inbox);
        }
        let not_started: Vec<MemberJob> = self.queued.drain(..).collect();
        if !not_started.is_empty() {
            notify(h, d, |s| {
                for j in not_started {
                    if let Some(m) = s.member_mut(&j.name) {
                        m.status = MemberStatus::Idle;
                        m.turns = m.turns.saturating_sub(1);
                        // 꺼내 두었던 받은 메시지를 되돌린다
                        let mut inbox = j.inbox;
                        inbox.append(&mut m.inbox);
                        m.inbox = inbox;
                    }
                }
            });
        }
    }
}

/// 팀 루프. `resume`이 true면 멈췄던 팀을 그대로(팀원·대화·작업본·세션) 다음 라운드부터 이어 간다.
pub async fn drive(h: Arc<TeamHandle>, d: TeamDriver, resume: bool) {
    let finish_with = |h: &TeamHandle, d: &TeamDriver, note: Option<String>, limit: Option<String>| {
        let review = engine::compare(&d.staging, &d.project_dir, &engine::load_settings(&d.project_dir).map(|s| s.policy.protected).unwrap_or_default());
        notify(h, d, |s| {
            if let Some(n) = note {
                s.push(SYSTEM, None, MsgKind::System, n);
            }
            if let Some(l) = limit {
                s.push(SYSTEM, None, MsgKind::System, format!("사용량 한도에 걸려 멈췄습니다 ({l}). 한도가 풀리면 '이어서 하기'를 누르세요"));
                s.limit = Some(l);
            }
            s.preparing = false;
            s.leader_working = false;
            s.leader_started = None;
            for m in &mut s.members {
                m.turn_started = None;
                if m.status == MemberStatus::Working {
                    m.status = MemberStatus::Idle;
                }
            }
            s.ended = Some(crate::run::session::now());
            s.stopped = h.cancel.load(Ordering::SeqCst);
            s.question = None;
            s.pending_setup = None;
            s.phase = TeamPhase::Review;
            match review {
                Ok(r) => s.review = r,
                Err(e) => s.message = Some(format!("결과를 비교하지 못했습니다: {e}")),
            }
        });
    };

    // 처음 시작이면 준비 실패 때 목표 입력으로 돌아가고, 이어서 하던 중이면 결과 확인 단계로 돌아간다
    let bail = |h: &TeamHandle, d: &TeamDriver, msg: String| {
        if resume { finish_with(h, d, Some(msg), None) } else { fail(h, d, msg) }
    };

    // 0. 실행 환경
    notify(&h, &d, |s| s.preparing = true);
    let settings = match engine::load_settings(&d.project_dir) {
        Ok(s) => s,
        Err(e) => return bail(&h, &d, e.to_string()),
    };
    let image = {
        let log = d.log.clone();
        let hh = h.clone();
        let mut emit = move |text: String| {
            let e = RunEvent { task: "환경".into(), kind: "info", text };
            hh.push_log(&e);
            log(e);
        };
        match engine::ensure_env(&d.ctx(), &settings, &mut emit).await {
            Ok(i) => i,
            Err(e) => return bail(&h, &d, format!("실행 환경을 준비하지 못했습니다: {e}")),
        }
    };

    let leader_tid = match TaskId::parse(&leader_container(&d.project_dir)) {
        Ok(t) => t,
        Err(e) => return bail(&h, &d, e.to_string()),
    };
    // 프로젝트 메모리: 앱에 저장된 노트를 공유 볼륨에 넣는다 (리더 컨테이너를 통해 한 번)
    let seeded = async {
        ensure_container(&d, &leader_tid, &settings, &image, "leader").await?;
        seed_memory(&d, &leader_tid).await
    }
    .await;
    if let Err(e) = seeded {
        return bail(&h, &d, format!("프로젝트 메모리를 준비하지 못했습니다: {e}"));
    }

    // 이어서 하기: 멈춘 라운드 다음부터, 앱 설정의 라운드 수만큼 더 돈다.
    // 라운드 = 리더 차례 한 번. 팀원 한 명이 끝날 때마다 리더 차례가 오므로, 예전(모두 끝나야 한 라운드)과
    // 같은 양의 일을 하도록 설정값에 동시 실행 수를 곱한다
    let before = h.snapshot();
    let start_round = if resume { before.round } else { 0 };
    let last_round = start_round + d.max_rounds * d.max_parallel.max(1);
    let mut crew = Crew::new(d.max_parallel);
    let mut leader_session: Option<String> = if resume { before.leader_session.clone() } else { None };
    let mut leader_inbox: Vec<String> = if resume { vec![format!("{SYSTEM}: {}", resume_brief(&before))] } else { vec![] };
    notify(&h, &d, |s| {
        s.preparing = false;
        s.max_rounds = last_round;
        s.limit = None;
    });
    let mut changed_this_round: Vec<String> = vec![];
    let mut idle_rounds = 0;
    // 사람과 팀이 함께 고쳐 가져오지 못한 파일 (라운드마다 되풀이해 알리지 않으려고 기억한다)
    let mut told_diverged: std::collections::HashSet<String> = Default::default();

    // 마지막 라운드 다음에 리더 턴을 한 번 더 둔다 (마무리 판단). 이 턴이 없으면 마지막 라운드의
    // 팀원 결과를 리더가 보지 못하고, 끝내기·최종 확인 없이 라운드 한도로만 멈춘다.
    let mut wrapped = false;
    // 팀을 멈출 때는 일하던 팀원이 하던 턴을 마치고 고친 것을 합칠 때까지 기다린다 (중간에 끊으면 작업이 사라진다)
    macro_rules! stop {
        ($note:expr, $limit:expr) => {{
            if crew.busy() {
                notify(&h, &d, |s| {
                    s.push(SYSTEM, None, MsgKind::System, "팀을 멈춥니다. 일하는 팀원이 지금 턴을 마치면 멈춥니다");
                });
            }
            crew.drain(&h, &d, &mut Inbox { changed: &mut changed_this_round, leader: &mut leader_inbox }).await;
            return finish_with(&h, &d, $note, $limit);
        }};
    }
    for round in start_round + 1..=last_round + 1 {
        if h.cancel.load(Ordering::SeqCst) {
            break;
        }
        let wrap_up = round > last_round;
        wrapped = wrap_up;
        {
            let mut inbox = Inbox { changed: &mut changed_this_round, leader: &mut leader_inbox };
            if wrap_up {
                // 마무리 판단은 모두의 결과를 보고 한다
                crew.drain(&h, &d, &mut inbox).await;
            } else {
                crew.harvest(&h, &d, &mut inbox);
            }
        }
        if let Some(l) = crew.limit.clone() {
            stop!(None, Some(l));
        }
        if h.cancel.load(Ordering::SeqCst) {
            break;
        }
        for u in take_user_messages(&h) {
            leader_inbox.push(format!("{USER}: {u}"));
        }

        // 1. 리더 턴 (읽기 전용, 세션을 이어 가며 앞의 대화를 기억한다)
        // 사람이 PC에서 고친 파일을 작업본으로 가져온다 (팀도 고친 파일은 가져오지 않고 한 번만 알린다)
        {
            let _g = h.staging_lock.lock().await;
            let (pulled, both) = pull_project_changes(&d.data_dir, &d.project_dir, &d.staging, &settings.policy.protected);
            let both: Vec<String> = both.into_iter().filter(|p| told_diverged.insert(p.clone())).collect();
            let mut notes = Vec::new();
            if !pulled.is_empty() {
                notes.push(format!("사람이 PC에서 고친 파일 {}개를 팀 작업본에 가져왔습니다: {}", pulled.len(), truncate(&pulled.join(", "), 600)));
            }
            if !both.is_empty() {
                notes.push(format!("사람이 PC에서 고친 파일 가운데 팀도 고친 것은 가져오지 않았습니다 (자동 반영에서도 빠집니다): {}", truncate(&both.join(", "), 600)));
            }
            for n in notes {
                leader_inbox.push(format!("{SYSTEM}: {n}"));
                notify(&h, &d, |s| {
                    s.push(SYSTEM, None, MsgKind::System, n.clone());
                });
            }
        }
        notify(&h, &d, |s| {
            s.round = round;
            s.leader_working = true;
            s.leader_started = Some(crate::run::session::now());
        });
        let snapshot = h.snapshot();
        let statuses: Vec<String> = snapshot
            .members
            .iter()
            .map(|m| match m.status {
                MemberStatus::Failed => "지난 턴 실패".to_string(),
                MemberStatus::Limited => "지난 턴이 사용량 한도로 끊김".to_string(),
                MemberStatus::Working => format!("일하는 중 (맡은 일: {})", truncate(&m.task.replace('\n', " "), 120)),
                MemberStatus::Idle => "쉬는 중".to_string(),
            })
            .collect();
        let roster: Vec<RosterLine> = snapshot.members.iter().zip(&statuses).map(|(m, st)| RosterLine { name: &m.name, role: &m.role, status: st }).collect();
        let working_now = crew.working() as u32;
        let inbox_now = std::mem::take(&mut leader_inbox);
        let changed_now = std::mem::take(&mut changed_this_round);
        let notes = notes_for_prompt(&d);
        let prompt = |first: bool| {
            protocol::leader_prompt(&LeaderTurn {
                goal: &d.goal,
                roster: &roster,
                inbox: &inbox_now,
                changed: &changed_now,
                round,
                max_rounds: last_round,
                max_parallel: d.max_parallel,
                working: working_now,
                wrap_up,
                first,
                notes: &notes,
            })
        };
        let leader_result = async {
            ensure_container(&d, &leader_tid, &settings, &image, "leader").await?;
            let tar = {
                let _g = h.staging_lock.lock().await;
                engine::project_tar(&d.staging)?
            };
            sync_workspace(&d, &leader_tid, tar).await?;
            upload_attachments(&h, &d, &leader_tid).await;
            let log = d.log.clone();
            let hh = h.clone();
            let mut emit = move |e: RunEvent| {
                hh.push_log(&e);
                log(e);
            };
            let r = claude_turn(&d, &leader_tid, prompt, leader_session.as_deref(), LEADER_MINUTES, LEADER, true, settings.team.model_for(LEADER_SEAT), settings.team.effort(), &mut emit).await;
            // 리더가 라운드 사이에 정리한 노트를 저장한다
            pull_notes(&d, &leader_tid).await;
            r
        }
        .await;
        let mut leader_used = leader_result.as_ref().map(|r| r.usage).unwrap_or_default();
        let same_session = leader_session.is_some() && leader_result.as_ref().is_ok_and(|r| r.session_id == leader_session);
        notify(&h, &d, |s| {
            s.leader_working = false;
            s.leader_started = None;
            if !leader_used.is_empty() {
                // 비용은 세션 누적값으로 오므로 지난번 값을 빼서 이 턴의 비용을 구한다
                leader_used.cost_usd = crate::team::turn_cost(&mut s.leader_cost_seen, same_session, leader_used.cost_usd);
            }
            s.leader_usage.add(&leader_used);
        });
        let leader_out = match leader_result {
            Ok(r) if !r.timed_out => r,
            Ok(_) => stop!(Some(format!("리더가 {LEADER_MINUTES}분 안에 답하지 않아 멈췄습니다")), None),
            Err(e) => stop!(Some(format!("리더 턴이 실패했습니다: {e}")), None),
        };
        leader_session = leader_out.session_id.clone().or(leader_session);
        let kept = leader_session.clone();
        notify(&h, &d, |s| s.leader_session = kept);
        if h.cancel.load(Ordering::SeqCst) {
            break;
        }
        // 한도·오류로 끝난 턴은 "JSON 없음"으로 세지 않고 바로 멈춘다. 이어서 하면 리더가 대화 요약을 다시 받는다
        if let Some(l) = leader_out.usage_limit() {
            stop!(None, Some(l));
        }
        if leader_out.exit_code != Some(0) {
            stop!(Some(format!("리더의 Claude가 오류로 끝났습니다 ({}). '이어서 하기'로 다시 시도할 수 있습니다", leader_out.error_summary())), None);
        }
        let (said, decision) = protocol::parse_leader(&leader_out.report);
        notify(&h, &d, |s| {
            if !said.is_empty() {
                let id = s.push(LEADER, None, MsgKind::Say, said.clone());
                if let Some(msg) = s.messages.iter_mut().find(|m| m.id == id) {
                    msg.usage = (!leader_used.is_empty()).then_some(leader_used);
                }
            }
        });
        let Some(decision) = decision else {
            leader_inbox.push(format!("{SYSTEM}: 응답 끝에 정해진 JSON 블록이 없어 지시를 읽지 못했습니다. 형식에 맞춰 다시 답하세요."));
            idle_rounds += 1;
            if idle_rounds >= 2 {
                stop!(Some("리더의 지시를 두 번 연속 읽지 못해 멈췄습니다".into()), None);
            }
            continue;
        };

        // 1.5 리더가 정한 절차(스킬)와 외부 도구를 앱이 대신 갖춘다. 다음 턴부터 팀 모두가 쓴다
        let made = save_skills(&d, &decision.setup.skills);
        if !made.is_empty() {
            notify(&h, &d, |s| {
                s.push(SYSTEM, None, MsgKind::System, format!("리더가 절차(스킬)를 만들었습니다: {}", made.join(", ")));
            });
            leader_inbox.push(format!("{SYSTEM}: 스킬을 저장했습니다: {}. 다음 턴부터 팀 모두가 씁니다", made.join(", ")));
        }
        if !decision.setup.mcp.is_empty() {
            for note in connect_tools(&h, &d, &decision.setup.mcp, wrap_up).await {
                leader_inbox.push(format!("{SYSTEM}: {note}"));
            }
            if h.cancel.load(Ordering::SeqCst) {
                break;
            }
        }

        // 2. 사람에게 물을 것이 있으면 답을 기다린다 (마무리 턴에서는 기다리지 않고 질문만 남긴다)
        let ask = decision.ask_user.filter(|q| !q.trim().is_empty());
        if wrap_up {
            if let Some(q) = &ask {
                notify(&h, &d, |s| {
                    s.push(LEADER, Some(USER), MsgKind::Say, format!("(이어서 하기 전에 정해 주세요) {q}"));
                });
            }
        } else if let Some(q) = ask {
            notify(&h, &d, |s| {
                s.push(LEADER, Some(USER), MsgKind::Question, q.clone());
                s.question = Some(q.clone());
                s.phase = TeamPhase::WaitingUser;
            });
            // 답을 기다리는 동안에도 일하는 팀원은 계속 일한다. 끝난 결과는 그때그때 거둔다
            loop {
                crew.harvest(&h, &d, &mut Inbox { changed: &mut changed_this_round, leader: &mut leader_inbox });
                if h.cancel.load(Ordering::SeqCst) {
                    break;
                }
                if h.user_inbox.lock().map(|v| !v.is_empty()).unwrap_or(false) {
                    break;
                }
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), h.wake.notified()).await;
            }
            notify(&h, &d, |s| {
                s.question = None;
                s.phase = TeamPhase::Running;
            });
            continue;
        }

        // 리더가 적은 빌드 정보를 기억한다 (결과 화면에 빌드 방법과 결과물 경로를 항상 보여 준다)
        if let Some(b) = decision.build.clone() {
            notify(&h, &d, |s| s.build = Some(clean_build(b)));
        }

        // 3. 끝났다고 하면 리뷰 담당이 직접 확인한다 (일하는 팀원이 있으면 그 결과를 본 뒤에 다시 판단하게 한다)
        let finish_held = decision.finish && !wrap_up && crew.busy();
        if finish_held {
            let names: Vec<String> = h.snapshot().members.iter().filter(|m| m.status == MemberStatus::Working).map(|m| m.name.clone()).collect();
            let n = format!("아직 일하는 팀원이 있어 끝내기를 미뤘습니다: {}. 보고를 받은 뒤 다시 판단하세요", names.join(", "));
            notify(&h, &d, |s| {
                s.push(SYSTEM, Some(LEADER), MsgKind::System, n.clone());
            });
            leader_inbox.push(format!("{SYSTEM}: {n}"));
        }
        if decision.finish && !finish_held {
            // 기본 규칙: 빌드 방법 문서와 빌드 정보가 없으면 끝낼 수 없다
            if let Some(missing) = finish_blockers(&h, &d) {
                notify(&h, &d, |s| {
                    s.push(SYSTEM, Some(LEADER), MsgKind::System, format!("아직 끝낼 수 없습니다: {missing}"));
                });
                if wrap_up {
                    return finish_with(&h, &d, Some(format!("끝내는 데 필요한 것이 빠져 멈췄습니다: {missing}. '이어서 하기'로 채우게 하세요")), None);
                }
                leader_inbox.push(format!("{SYSTEM}: finish를 받아들이지 않았습니다. {missing}. 갖춘 뒤 다시 finish 하세요."));
                continue;
            }
            // 리뷰 자리는 항상 있다. 이미 투입된 읽기 전용 팀원이 있으면 그 팀원이 이어서 확인한다
            let name = h
                .snapshot()
                .members
                .iter()
                .find(|m| !m.can_write)
                .map(|m| m.name.clone())
                .unwrap_or_else(|| "리뷰 담당".to_string());
            let job = match make_job(&h, &d, &name, REVIEWER_SEAT, "목표를 이뤘는지 최종 확인", true) {
                Ok(j) => j,
                Err(e) => return finish_with(&h, &d, Some(e), None),
            };
            notify(&h, &d, |s| {
                s.push(LEADER, Some(&name), MsgKind::Assign, "목표를 이뤘는지 최종 확인해 주세요");
            });
            let out = member_turn(&h, &d, job, &settings, &image).await;
            let passed = out.actions.verdict.as_deref() == Some("pass") && out.error.is_none();
            record_outcome(&h, &d, &out, &mut leader_inbox);
            if let Some(l) = out.limit.clone() {
                // 한도 때문에 확인을 못 한 것이지 실패가 아니다. 이어서 하면 리더가 다시 확인을 맡긴다
                return finish_with(&h, &d, None, Some(l));
            }
            notify(&h, &d, |s| {
                s.push(&name, Some(LEADER), MsgKind::Verdict, if passed { "최종 확인 통과" } else { "최종 확인 통과하지 못함" });
            });
            if passed {
                finish_with(&h, &d, None, None);
                if settings.policy.auto_apply {
                    apply_after_pass(&h, &d, &settings.policy.protected).await;
                    // 전부 반영됐으면 사람 PC에서 빌드·테스트까지 돌려 결과를 보여 준다 (설정으로 켠 경우)
                    if settings.policy.pc_check && h.snapshot().phase == TeamPhase::Applied {
                        pc_check(&h, &d).await;
                    }
                }
                return;
            }
            if wrap_up {
                return finish_with(&h, &d, Some("최종 확인을 통과하지 못해 멈췄습니다. 리뷰 보고를 보고 '이어서 하기'로 고치게 하세요".into()), None);
            }
            leader_inbox.push(format!("{name}: 최종 확인을 통과하지 못했습니다. 위 보고를 보고 남은 일을 정하세요."));
            continue;
        }

        if wrap_up {
            return finish_with(&h, &d, Some(format!("{last_round} 라운드를 다 썼고, 리더는 아직 끝나지 않았다고 판단했습니다. 결과를 확인하거나 '이어서 하기'로 더 진행하세요")), None);
        }
        if decision.assign.is_empty() && !crew.busy() {
            idle_rounds += 1;
            if idle_rounds >= 2 {
                return finish_with(&h, &d, Some("리더가 두 라운드 연속 아무 일도 맡기지 않아 멈췄습니다".into()), None);
            }
            leader_inbox.push(format!("{SYSTEM}: 맡긴 일이 없습니다. 다음에 할 일을 맡기거나, 끝났으면 finish를 true로 하세요."));
            continue;
        }
        idle_rounds = 0;

        // 4. 팀원에게 맡긴다. 일하는 중인 팀원은 그대로 두고, 동시 실행 수까지 바로 시작한다 (넘치면 자리가 나는 대로)
        let busy_now: Vec<String> = h.snapshot().members.iter().filter(|m| m.status == MemberStatus::Working).map(|m| m.name.clone()).collect();
        for a in &decision.assign {
            let who = a.member.trim();
            if busy_now.iter().any(|n| n == who) {
                let e = format!("{who}은(는) 아직 앞의 일을 하는 중이라 이번 지시는 맡기지 않았습니다. 보고가 오면 다시 맡기세요");
                notify(&h, &d, |s| {
                    s.push(SYSTEM, Some(LEADER), MsgKind::System, e.clone());
                });
                leader_inbox.push(format!("{SYSTEM}: {e}"));
                continue;
            }
            match make_job(&h, &d, who, a.role.trim(), &a.task, false) {
                Ok(job) => {
                    notify(&h, &d, |s| {
                        s.push(LEADER, Some(&job.name), MsgKind::Assign, a.task.clone());
                        if let Some(m) = s.member_mut(&job.name) {
                            m.status = MemberStatus::Working;
                            m.task = a.task.clone();
                        }
                    });
                    crew.push(job);
                }
                Err(e) => {
                    notify(&h, &d, |s| {
                        s.push(SYSTEM, Some(LEADER), MsgKind::System, e.clone());
                    });
                    leader_inbox.push(format!("{SYSTEM}: {e}"));
                }
            }
        }
        crew.fill(&h, &d, &settings, &image);
        // 한 명이 끝나거나 사람이 말을 걸면 리더 차례로 돌아간다. 나머지 팀원은 그동안 계속 일한다
        crew.wait_one(&h, &d, &settings, &image, &mut Inbox { changed: &mut changed_this_round, leader: &mut leader_inbox }).await;
    }
    // 중지했거나 라운드를 다 써서 나왔으면, 일하던 팀원이 하던 턴을 마치고 합칠 때까지 기다린다
    crew.drain(&h, &d, &mut Inbox { changed: &mut changed_this_round, leader: &mut leader_inbox }).await;

    let note = if h.cancel.load(Ordering::SeqCst) {
        Some("사람이 중지했습니다".to_string())
    } else if wrapped || h.snapshot().round >= last_round {
        Some(format!("{last_round} 라운드까지 돌아 멈췄습니다. 결과를 확인하거나 '이어서 하기'로 더 진행하세요"))
    } else {
        None
    };
    finish_with(&h, &d, note, None);
}

// ---- 기본 규칙 강제와 사람 PC 확인 ----

/// 빌드 문서 파일 이름 (프로젝트 루트)
pub const BUILD_DOC: &str = "BUILD.md";
/// PC 확인 기록이 쌓이는 이름 (실행 화면의 카드와 기록)
pub const PC_LABEL: &str = "PC 확인";
/// 빌드·테스트 한 단계의 시간 제한(분)
const PC_STEP_MINUTES: u64 = 30;

/// 리더가 적은 빌드 정보를 다듬는다 (앞뒤 공백, 경로 구분자)
fn clean_build(b: super::BuildInfo) -> super::BuildInfo {
    super::BuildInfo { command: b.command.trim().to_string(), test: b.test.trim().to_string(), output: b.output.trim().replace('\\', "/").trim_start_matches("./").to_string() }
}

/// 리더가 끝내려 할 때 빠진 것이 있으면 그 설명을 돌려준다.
fn finish_blockers(h: &TeamHandle, d: &TeamDriver) -> Option<String> {
    let mut missing = Vec::new();
    if !d.staging.join(BUILD_DOC).is_file() {
        missing.push(format!("프로젝트 루트에 {BUILD_DOC}가 없습니다 (사람 PC에서 따라 할 빌드·테스트·실행 방법과 결과물 경로)"));
    }
    match h.snapshot().build {
        None => missing.push("응답 JSON에 build(사람 PC에서 실행할 command, test, output)가 없습니다".to_string()),
        Some(b) => {
            if b.command.contains('\n') || b.test.contains('\n') {
                missing.push("build의 command와 test는 한 줄이어야 합니다".to_string());
            }
            if !b.command.is_empty() && b.output.is_empty() {
                missing.push("build.output(빌드 결과물 경로)이 비어 있습니다".to_string());
            }
            if !b.output.is_empty() && crate::run::host_path(&d.project_dir, &b.output).is_err() {
                missing.push(format!("build.output은 프로젝트 폴더 기준 경로여야 합니다: {}", b.output));
            }
        }
    }
    (!missing.is_empty()).then(|| missing.join(" / "))
}

/// 사람 PC의 프로젝트 폴더에서 명령 하나를 돌린다. 출력은 한 줄씩 기록에 남기고 (성공 여부, 출력 끝부분)을 돌려준다.
async fn pc_step(h: &TeamHandle, d: &TeamDriver, what: &str, command: &str) -> (bool, String) {
    use tokio::io::AsyncBufReadExt;
    let emit = |kind: &'static str, text: String| {
        let e = RunEvent { task: PC_LABEL.to_string(), kind, text };
        h.push_log(&e);
        (d.log)(e);
    };
    emit("tool", format!("$ {command}"));
    let mut cmd;
    #[cfg(windows)]
    {
        cmd = tokio::process::Command::new("cmd");
        // 콘솔 창을 띄우지 않고, 오류 출력도 함께 받는다
        // 괄호로 묶어야 `a && b`처럼 이어진 명령 전체의 오류 출력이 함께 잡힌다 (끝에만 붙이면 마지막 명령 것만 잡힌다)
        cmd.raw_arg(format!("/S /C \"({command}) 2>&1\"")).creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    {
        cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg(format!("( {command} ) 2>&1"));
    }
    cmd.current_dir(&d.project_dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("{what} 명령을 시작하지 못했습니다: {e}");
            emit("error", msg.clone());
            return (false, msg);
        }
    };
    let mut tail: std::collections::VecDeque<String> = Default::default();
    let run = async {
        if let Some(out) = child.stdout.take() {
            let mut reader = tokio::io::BufReader::new(out);
            let mut buf = Vec::new();
            while reader.read_until(b'\n', &mut buf).await.is_ok_and(|n| n > 0) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if !line.is_empty() {
                    emit("text", line.clone());
                    tail.push_back(line);
                    if tail.len() > 40 {
                        tail.pop_front();
                    }
                }
            }
        }
        child.wait().await.map(|s| s.success()).unwrap_or(false)
    };
    let ok = match tokio::time::timeout(std::time::Duration::from_secs(PC_STEP_MINUTES * 60), run).await {
        Ok(ok) => ok,
        Err(_) => {
            emit("error", format!("{what}이(가) {PC_STEP_MINUTES}분 안에 끝나지 않아 멈췄습니다"));
            false
        }
    };
    emit(if ok { "info" } else { "error" }, format!("{what} {}", if ok { "성공" } else { "실패" }));
    (ok, tail.into_iter().collect::<Vec<_>>().join("\n"))
}

/// 사람 PC에서 빌드와 테스트를 돌리고 결과물이 실제로 생겼는지 확인한다. 결과는 팀 상태(pc_check)에 남는다.
/// 팀은 컨테이너에서만 확인할 수 있으므로, "실제 PC에서 되는가"는 이 단계가 답한다.
pub async fn pc_check(h: &TeamHandle, d: &TeamDriver) {
    let Some(build) = h.snapshot().build else { return };
    notify(h, d, |s| s.pc_check = Some(super::PcCheck { running: true, ..Default::default() }));
    let mut result = super::PcCheck { at: Some(crate::run::session::now()), ..Default::default() };
    if !build.command.is_empty() {
        let (ok, tail) = pc_step(h, d, "빌드", &build.command).await;
        result.build_ok = Some(ok);
        if !ok {
            result.tail = tail;
        }
    }
    // 빌드가 실패했으면 테스트는 돌리지 않는다
    if result.build_ok != Some(false) && !build.test.is_empty() {
        let (ok, tail) = pc_step(h, d, "테스트", &build.test).await;
        result.test_ok = Some(ok);
        if !ok {
            result.tail = tail;
        }
    }
    if !build.output.is_empty() && result.build_ok != Some(false) {
        result.output_exists = Some(crate::run::host_path(&d.project_dir, &build.output).is_ok_and(|p| p.exists()));
    }
    let summary = pc_summary(&build, &result);
    notify(h, d, |s| {
        s.push(SYSTEM, None, MsgKind::System, summary.clone());
        s.pc_check = Some(result.clone());
    });
}

/// PC 확인 결과를 한 문단으로 (대화 기록과, 이어서 할 때 리더에게 전하는 말에 쓴다)
pub fn pc_summary(build: &super::BuildInfo, r: &super::PcCheck) -> String {
    let word = |v: Option<bool>| match v {
        Some(true) => "성공",
        Some(false) => "실패",
        None => "돌리지 않음",
    };
    let mut t = format!("사람 PC에서 확인한 결과 — 빌드({}): {} · 테스트({}): {}", build.command, word(r.build_ok), build.test, word(r.test_ok));
    if let Some(exists) = r.output_exists {
        t.push_str(&format!(" · 결과물 {}: {}", build.output, if exists { "있음" } else { "없음" }));
    }
    if !r.tail.is_empty() {
        t.push_str(&format!("\n실패한 단계 출력의 끝부분:\n{}", truncate(&r.tail, 3000)));
    }
    t
}

/// 최종 확인을 통과한 뒤의 자동 반영 (프로젝트 설정 policy.auto_apply).
/// 사람이 실행 중에 고친 파일은 덮어쓰지 않고 결과 확인 목록에 남긴다.
async fn apply_after_pass(h: &TeamHandle, d: &TeamDriver, protected: &[String]) {
    let review = h.snapshot().review;
    if review.is_empty() {
        return;
    }
    let result = {
        let _g = h.staging_lock.lock().await;
        auto_apply(&d.data_dir, &d.project_dir, &d.staging, &review, protected)
    };
    match result {
        Ok(Some((done, kept))) => {
            let rest = engine::compare(&d.staging, &d.project_dir, protected).unwrap_or_default();
            if kept.is_empty() {
                remove_team_containers(&d.docker, &d.project_dir, true).await;
            }
            notify(h, d, |s| {
                let mut text = format!("최종 확인을 통과해 {}개 파일을 프로젝트에 자동으로 반영했습니다", done.len());
                if !kept.is_empty() {
                    text.push_str(&format!(". 실행 중에 사람이 고친 파일 {}개는 덮어쓰지 않았습니다. 아래에서 확인하고 직접 반영하세요: {}", kept.len(), truncate(&kept.join(", "), 600)));
                }
                s.push(SYSTEM, None, MsgKind::System, text);
                s.applied = done.clone();
                s.review = rest;
                if kept.is_empty() {
                    s.phase = TeamPhase::Applied;
                }
            });
        }
        Ok(None) => notify(h, d, |s| {
            s.push(SYSTEM, None, MsgKind::System, "이 실행은 시작할 때의 기준점이 없어 자동으로 반영하지 않았습니다. 아래에서 확인하고 반영하세요");
        }),
        Err(e) => notify(h, d, |s| {
            s.push(SYSTEM, None, MsgKind::System, format!("자동 반영에 실패했습니다: {e}. 아래에서 확인하고 직접 반영하세요"));
        }),
    }
}

fn fail(h: &TeamHandle, d: &TeamDriver, message: String) {
    notify(h, d, |s| {
        s.preparing = false;
        s.phase = TeamPhase::Idle;
        s.message = Some(message);
    });
}

/// 리더가 부른 팀원을 찾거나 새로 투입하고, 이번 턴의 일거리를 만든다.
/// `seat`: 새 팀원일 때 앉힐 자리 ("worker" 또는 "reviewer"). 이미 있는 팀원은 원래 자리를 그대로 쓴다.
fn make_job(h: &TeamHandle, d: &TeamDriver, name: &str, seat: &str, task: &str, final_check: bool) -> Result<MemberJob, String> {
    if name.is_empty() || name == LEADER || name == USER || name == SYSTEM {
        return Err(format!("팀원 이름 '{name}'은(는) 쓸 수 없습니다"));
    }
    let mut result = Err(String::new());
    h.update(|s| {
        if s.member_mut(name).is_none() {
            // 자리는 둘뿐: 리뷰가 아니면 모두 작업자 (예전 역할 이름도 작업자로 본다)
            let (r, w) = if seat == REVIEWER_SEAT { (REVIEWER_SEAT, false) } else { (WORKER_SEAT, true) };
            if s.members.len() >= MAX_MEMBERS {
                result = Err(format!("팀원은 최대 {MAX_MEMBERS}명까지입니다. 기존 팀원에게 맡기세요"));
                return;
            }
            let index = s.members.len() + 1;
            s.members.push(Member {
                name: name.to_string(),
                role: r.to_string(),
                can_write: w,
                color: index as u8,
                status: MemberStatus::Idle,
                task: String::new(),
                turns: 0,
                session: None,
                inbox: vec![],
                container: member_container(&d.project_dir, index),
                usage: Default::default(),
                turn_started: None,
                cost_seen: Some(0.0),
            });
            s.push(SYSTEM, None, MsgKind::System, format!("{name}({})이(가) 팀에 들어왔습니다", protocol::seat_label(r)));
        }
        let team: Vec<String> = s.members.iter().map(|m| m.name.clone()).filter(|n| n != name).collect();
        let m = s.member_mut(name).expect("just ensured");
        m.turns += 1;
        result = Ok(MemberJob {
            name: m.name.clone(),
            role: m.role.clone(),
            can_write: m.can_write,
            task: task.to_string(),
            inbox: std::mem::take(&mut m.inbox),
            first: m.session.is_none(),
            final_check,
            session: m.session.clone(),
            container: m.container.clone(),
            team,
            round: s.round,
        });
    });
    (d.notify)(&h.snapshot());
    result
}

/// 팀원 턴의 결과를 대화·우편함·팀원 상태에 남긴다.
fn record_outcome(h: &TeamHandle, d: &TeamDriver, out: &MemberOutcome, leader_inbox: &mut Vec<String>) {
    let report = if out.body.is_empty() { "(보고 없음)".to_string() } else { out.body.clone() };
    leader_inbox.push(format!("{} 보고: {}", out.name, truncate(&report, REPORT_CHARS)));
    if let Some(e) = &out.error {
        leader_inbox.push(format!("{SYSTEM}: {}의 턴에 문제가 있었습니다 — {e}", out.name));
    }
    let partial_note = (out.partial && !out.merged.is_empty())
        .then(|| format!("{}의 턴이 중간에 끊겼지만 거기까지 고친 파일 {}개는 작업본에 중간 저장했습니다 (덜 된 코드일 수 있음): {}", out.name, out.merged.len(), out.merged.join(", ")));
    if let Some(n) = &partial_note {
        leader_inbox.push(format!("{SYSTEM}: {n}. 이어서 마무리하도록 다시 맡기세요."));
    }
    if !out.conflicts.is_empty() {
        leader_inbox.push(format!("{SYSTEM}: {}의 변경 중 합치지 못한 파일: {}", out.name, out.conflicts.join(", ")));
    }
    let lock_note = (!out.lock_overwritten.is_empty())
        .then(|| format!("같은 라운드에 여러 팀원이 바꾼 잠금 파일은 {}의 것으로 덮어썼습니다: {}", out.name, out.lock_overwritten.join(", ")));
    if let Some(n) = &lock_note {
        leader_inbox.push(format!("{SYSTEM}: {n}. 다음 빌드 때 빌드 도구가 다시 맞추는지 확인하게 하세요."));
    }
    let made = save_skills(d, &out.actions.skills);
    let skill_note = (!made.is_empty()).then(|| format!("{}이(가) 절차(스킬)를 만들었습니다: {}", out.name, made.join(", ")));
    if let Some(n) = &skill_note {
        leader_inbox.push(format!("{SYSTEM}: {n}. 다음 턴부터 팀 모두가 씁니다"));
    }
    let merge_note = (!out.auto_merged.is_empty())
        .then(|| format!("{}와(과) 다른 팀원이 같은 파일의 서로 다른 곳을 고쳐 줄 단위로 합쳤습니다: {}", out.name, out.auto_merged.join(", ")));
    if let Some(n) = &merge_note {
        leader_inbox.push(format!("{SYSTEM}: {n}. 합친 결과가 빌드·테스트를 통과하는지 다음에 확인하게 하세요."));
    }
    // 작업 흐름 그림(DAG)에서 이 턴을 어떻게 끝냈는지 색으로 보여 준다
    let outcome = if out.limit.is_some() {
        "limit"
    } else if out.error.is_some() && !out.merged.is_empty() {
        "partial"
    } else if out.error.is_some() {
        "failed"
    } else {
        "ok"
    };
    let mut deliveries: Vec<(String, String)> = vec![];
    notify(h, d, |s| {
        // Claude가 알려 주는 비용은 세션 누적값이라, 이 턴의 비용은 지난번 값을 빼서 구한다
        let mut used = out.usage;
        if let Some(me) = s.member_mut(&out.name) {
            if !used.is_empty() {
                let same = me.session.is_some() && me.session == out.session;
                used.cost_usd = super::turn_cost(&mut me.cost_seen, same, used.cost_usd);
            }
        }
        let id = s.push(&out.name, Some(LEADER), MsgKind::Report, report.clone());
        if let Some(msg) = s.messages.iter_mut().find(|m| m.id == id) {
            // 보고는 일을 맡긴 차례에 붙인다 (그사이 리더가 다른 팀원 보고로 차례를 더 돌았을 수 있다)
            msg.round = out.round;
            msg.files = out.merged.clone();
            msg.actions = out.tools.clone();
            msg.outcome = Some(outcome.to_string());
            msg.usage = (!used.is_empty()).then_some(used);
        }
        if let Some(e) = &out.error {
            s.push(SYSTEM, None, MsgKind::System, format!("{}: {e}", out.name));
        }
        if let Some(n) = &partial_note {
            s.push(SYSTEM, None, MsgKind::System, n.clone());
        }
        if !out.conflicts.is_empty() {
            s.push(SYSTEM, None, MsgKind::System, format!("{}의 변경 중 합치지 못한 파일: {}", out.name, out.conflicts.join(", ")));
        }
        if let Some(n) = &lock_note {
            s.push(SYSTEM, None, MsgKind::System, n.clone());
        }
        if let Some(n) = &merge_note {
            s.push(SYSTEM, None, MsgKind::System, n.clone());
        }
        if let Some(n) = &skill_note {
            s.push(SYSTEM, None, MsgKind::System, n.clone());
        }
        for m in &out.actions.messages {
            let to = m.to.trim();
            if to.is_empty() || m.text.trim().is_empty() {
                continue;
            }
            s.push(&out.name, Some(to), MsgKind::Direct, m.text.clone());
            deliveries.push((to.to_string(), m.text.clone()));
        }
        if let Some(me) = s.member_mut(&out.name) {
            me.status = match (&out.limit, &out.error) {
                (Some(_), _) => MemberStatus::Limited,
                (None, Some(_)) => MemberStatus::Failed,
                _ => MemberStatus::Idle,
            };
            me.session = out.session.clone();
            me.usage.add(&used);
            me.turn_started = None;
        }
        // 팀원끼리의 메시지는 받는 사람의 다음 턴에 전하고, 리더도 함께 본다
        for (to, text) in &deliveries {
            if to != LEADER {
                if let Some(rcv) = s.member_mut(to) {
                    rcv.inbox.push(format!("{}: {text}", out.name));
                }
            }
        }
    });
    for (to, text) in deliveries {
        leader_inbox.push(if to == LEADER { format!("{}: {text}", out.name) } else { format!("{} → {to}: {text}", out.name) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_names_are_valid_and_per_project() {
        let a = leader_container(Path::new("D:/P1"));
        let b = member_container(Path::new("D:/P1"), 3);
        let c = leader_container(Path::new("D:/P2"));
        assert!(TaskId::parse(&a).is_ok() && TaskId::parse(&b).is_ok());
        assert!(a.ends_with("-lead") && b.ends_with("-m3"));
        assert_ne!(a, c);
        assert_eq!(leader_container(Path::new("d:/p1")), a, "대소문자만 다른 경로는 같은 프로젝트");
    }

    #[test]
    fn snapshot_detects_changes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.rs"), "1").unwrap();
        let before = snapshot_hashes(d.path());
        std::fs::write(d.path().join("a.rs"), "2").unwrap();
        let after = snapshot_hashes(d.path());
        assert_ne!(before.get("a.rs"), after.get("a.rs"));
        assert_eq!(before.get("missing.rs"), after.get("missing.rs"));
    }

    #[test]
    fn notes_live_in_project_and_migrate_from_app_data() {
        let d = tempfile::tempdir().unwrap();
        let (data, proj) = (d.path().join("data"), d.path().join("proj"));
        std::fs::create_dir_all(&proj).unwrap();
        assert_eq!(read_notes(&data, &proj), "");
        let old = legacy_memory_dir(&data, &proj);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(NOTES_FILE), "- 예전 노트").unwrap();
        assert_eq!(read_notes(&data, &proj), "- 예전 노트");
        assert_eq!(std::fs::read_to_string(proj.join(".orchestration/memory/notes.md")).unwrap(), "- 예전 노트", "프로젝트로 옮겨 와야 함");
        write_notes(&proj, "- 새 노트").unwrap();
        assert_eq!(read_notes(&data, &proj), "- 새 노트", "프로젝트 쪽이 우선");
    }

    #[test]
    fn project_edits_are_pulled_and_auto_apply_spares_them() {
        let d = tempfile::tempdir().unwrap();
        let (data, proj) = (d.path().join("data"), d.path().join("proj"));
        let w = |base: &Path, rel: &str, body: &str| {
            let p = base.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        let protected = vec![".orchestration/**".to_string()];
        for (f, body) in [("a.rs", "a1"), ("b.rs", "b1"), ("c.rs", "c1"), ("gone.rs", "x"), (".orchestration/project.toml", "t")] {
            w(&proj, f, body);
        }
        let staging = staging_dir(&data, &proj);
        engine::copy_tree(&proj, &staging).unwrap();
        // 기준점이 없으면 아무것도 하지 않는다
        assert_eq!(pull_project_changes(&data, &proj, &staging, &protected), (vec![], vec![]));
        assert!(auto_apply(&data, &proj, &staging, &[], &protected).unwrap().is_none());
        save_base(&data, &proj, &content_hashes(&proj, &protected));

        // 팀: a, c를 고치고 new를 만든다. 사람: b, c를 고치고 gone을 지우고 mine을 만든다
        w(&staging, "a.rs", "a-team");
        w(&staging, "c.rs", "c-team");
        w(&staging, "new.rs", "n");
        w(&proj, "b.rs", "b-me");
        w(&proj, "c.rs", "c-me");
        w(&proj, "mine.rs", "m");
        w(&proj, ".orchestration/project.toml", "t2");
        std::fs::remove_file(proj.join("gone.rs")).unwrap();

        let (pulled, both) = pull_project_changes(&data, &proj, &staging, &protected);
        assert_eq!(pulled, ["b.rs", "mine.rs", "gone.rs (삭제)"]);
        assert_eq!(both, ["c.rs"]);
        assert_eq!(std::fs::read_to_string(staging.join("b.rs")).unwrap(), "b-me");
        assert!(!staging.join("gone.rs").exists());
        assert_eq!(std::fs::read_to_string(staging.join("c.rs")).unwrap(), "c-team", "둘 다 고친 파일은 그대로");
        assert_eq!(pull_project_changes(&data, &proj, &staging, &protected).0.len(), 0, "두 번째에는 가져올 것이 없음");

        let review = engine::compare(&staging, &proj, &protected).unwrap();
        let (done, kept) = auto_apply(&data, &proj, &staging, &review, &protected).unwrap().unwrap();
        assert_eq!((done, kept), (vec!["a.rs".to_string(), "new.rs".to_string()], vec!["c.rs".to_string()]));
        assert_eq!(std::fs::read_to_string(proj.join("a.rs")).unwrap(), "a-team");
        assert_eq!(std::fs::read_to_string(proj.join("c.rs")).unwrap(), "c-me", "사람이 고친 파일은 덮어쓰지 않음");
        // 반영한 뒤에는 그 파일이 '사람이 고친 것'으로 보이지 않아야 한다
        assert_eq!(pull_project_changes(&data, &proj, &staging, &protected), (vec![], vec!["c.rs".to_string()]));
        assert_eq!(sh_quote("a'b c"), r"'a'\''b c'");
    }

    #[test]
    fn team_written_skills_reach_the_next_turn_but_never_replace_human_docs() {
        use crate::knowledge::{DocMeta, Mode, Scope};
        let tmp = tempfile::tempdir().unwrap();
        let (data, proj) = (tmp.path().join("data"), tmp.path().join("proj"));
        std::fs::create_dir_all(&proj).unwrap();
        let credentials = CredentialStore::open(data.join("credentials")).unwrap();
        credentials.extra_save("GITHUB_TOKEN", "ghp_secret_value_1234").unwrap();
        let d = TeamDriver {
            project_dir: proj.clone(),
            data_dir: data.clone(),
            staging: staging_dir(&data, &proj),
            credentials,
            docker: DockerManager::connect(Default::default()).unwrap(),
            goal: String::new(),
            max_rounds: 1,
            max_parallel: 1,
            member_minutes: 5,
            notify: Arc::new(|_| {}),
            log: Arc::new(|_| {}),
        };
        let store = Store::new(&proj, &data);
        store.save(Scope::Team, Some("human-doc"), DocMeta { title: "사람 문서".into(), mode: Mode::Always, ..Default::default() }, "사람이 씀").unwrap();
        let draft = |name: &str, body: &str| protocol::SkillDraft { name: name.into(), description: "샘플을 추가할 때".into(), body: body.into() };
        let saved = save_skills(&d, &[draft("Add-Sample", "1. cargo test\n토큰 ghp_secret_value_1234"), draft("human-doc", "덮어쓰기"), draft("../x", "경로"), draft("empty-body", " ")]);
        assert_eq!(saved, ["add-sample"]);
        let doc = store.get(Scope::Team, "add-sample").unwrap();
        assert_eq!((doc.meta.mode, doc.meta.source.as_str()), (Mode::Skill, TEAM_SOURCE));
        assert!(doc.body.contains("[가림]") && !doc.body.contains("ghp_secret_value_1234"), "토큰은 스킬에 남기지 않는다");
        assert_eq!(store.get(Scope::Team, "human-doc").unwrap().body.trim(), "사람이 씀");
        // 팀이 쓴 스킬은 팀이 다시 고칠 수 있고, 다음 턴에 넣는 파일에 들어간다
        assert_eq!(save_skills(&d, &[draft("add-sample", "2. 새 절차")]), ["add-sample"]);
        let files = agent_home_files(&store, "worker");
        let skill = files.iter().find(|(p, _)| p == ".claude/skills/add-sample/SKILL.md").expect("스킬 파일");
        assert!(skill.1.contains("2. 새 절차") && skill.1.contains("샘플을 추가할 때"));
    }

    fn test_driver(data: &Path, proj: &Path) -> TeamDriver {
        TeamDriver {
            project_dir: proj.to_path_buf(),
            data_dir: data.to_path_buf(),
            staging: staging_dir(data, proj),
            credentials: CredentialStore::open(data.join("credentials")).unwrap(),
            docker: DockerManager::connect(Default::default()).unwrap(),
            goal: String::new(),
            max_rounds: 1,
            max_parallel: 1,
            member_minutes: 5,
            notify: Arc::new(|_| {}),
            log: Arc::new(|_| {}),
        }
    }

    fn outcome(name: &str, round: u32) -> MemberOutcome {
        MemberOutcome {
            name: name.into(),
            round,
            body: format!("{name} 끝"),
            actions: Default::default(),
            merged: vec![format!("{name}.txt")],
            conflicts: vec![],
            tools: vec![],
            session: None,
            error: None,
            limit: None,
            partial: false,
            lock_overwritten: vec![],
            auto_merged: vec![],
            usage: Default::default(),
        }
    }

    /// 먼저 끝난 팀원은 늦은 팀원을 기다리지 않고 리더에게 간다. 늦은 팀원은 그동안 계속 일한다.
    #[tokio::test]
    async fn crew_hands_back_the_first_finisher_while_others_keep_working() {
        let tmp = tempfile::tempdir().unwrap();
        let (data, proj) = (tmp.path().join("data"), tmp.path().join("proj"));
        std::fs::create_dir_all(&proj).unwrap();
        let d = test_driver(&data, &proj);
        let h = Arc::new(TeamHandle::new());
        h.update(|s| s.round = 5);
        let (settings, image) = (ProjectSettings::default(), String::new());
        let mut crew = Crew::new(3);
        crew.running.spawn(async {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            outcome("빠른 담당", 3)
        });
        crew.running.spawn(async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            outcome("느린 담당", 3)
        });
        let (mut changed, mut leader) = (vec![], vec![]);

        let t = std::time::Instant::now();
        crew.wait_one(&h, &d, &settings, &image, &mut Inbox { changed: &mut changed, leader: &mut leader }).await;
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "느린 팀원을 기다리면 안 된다: {:?}", t.elapsed());
        assert_eq!(crew.running.len(), 1, "느린 팀원은 계속 일한다");
        assert!(crew.busy());
        assert_eq!(changed, ["빠른 담당.txt"]);
        assert!(leader.iter().any(|m| m.contains("빠른 담당 보고")), "{leader:?}");
        let report = h.snapshot().messages.into_iter().find(|m| m.kind == MsgKind::Report).unwrap();
        assert_eq!((report.from.as_str(), report.round), ("빠른 담당", 3), "보고는 일을 맡긴 차례에 붙는다");

        // 사람이 말을 걸면 일하는 팀원이 있어도 리더 차례로 돌아간다
        let hh = h.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            hh.user_inbox.lock().unwrap().push("이것도 해 줘".into());
            hh.wake.notify_waiters();
        });
        let t = std::time::Instant::now();
        crew.wait_one(&h, &d, &settings, &image, &mut Inbox { changed: &mut changed, leader: &mut leader }).await;
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
        assert_eq!(crew.running.len(), 1);
    }

    /// 이 PC에서 실제로 명령을 돌린다 (가짜가 아니라 진짜 프로세스): 성공, 결과물 확인, 실패와 출력 끝부분.
    #[tokio::test]
    async fn pc_check_really_runs_commands_in_the_project_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (data, proj) = (tmp.path().join("data"), tmp.path().join("my proj"));
        std::fs::create_dir_all(&proj).unwrap();
        let d = test_driver(&data, &proj);
        let h = TeamHandle::new();
        // 빌드: 프로젝트 폴더에 결과물을 만든다 (따옴표와 && 가 든 명령). 테스트: 그 결과물을 읽는다
        let (build, test) = if cfg!(windows) { ("mkdir out && echo \"built ok\" > out\\app.txt", "type out\\app.txt") } else { ("mkdir out && echo \"built ok\" > out/app.txt", "cat out/app.txt") };
        h.update(|s| s.build = Some(super::super::BuildInfo { command: build.into(), test: test.into(), output: "out/app.txt".into() }));
        pc_check(&h, &d).await;
        let s = h.snapshot();
        let pc = s.pc_check.clone().unwrap();
        assert_eq!((pc.running, pc.build_ok, pc.test_ok, pc.output_exists), (false, Some(true), Some(true), Some(true)), "{pc:?} {:?}", h.logs_of(PC_LABEL));
        assert!(proj.join("out/app.txt").is_file(), "명령은 프로젝트 폴더에서 돌아야 한다");
        assert!(h.logs_of(PC_LABEL).iter().any(|e| e.text.contains("built ok")), "테스트 출력이 기록에 남는다");
        assert!(s.messages.last().unwrap().text.contains("결과물 out/app.txt: 있음"));

        // 실패하는 빌드: 테스트는 돌리지 않고, 출력 끝부분을 남긴다
        let fail = if cfg!(windows) { "echo boom 1>&2 && exit /b 3" } else { "echo boom 1>&2; exit 3" };
        h.update(|s| s.build = Some(super::super::BuildInfo { command: fail.into(), test: test.into(), output: "out/none.exe".into() }));
        pc_check(&h, &d).await;
        let pc = h.snapshot().pc_check.unwrap();
        assert_eq!((pc.build_ok, pc.test_ok, pc.output_exists), (Some(false), None, None));
        assert!(pc.tail.contains("boom") && !pc.passed(), "{pc:?}");
    }

    #[test]
    fn finish_is_blocked_until_build_doc_and_build_info_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let (data, proj) = (tmp.path().join("data"), tmp.path().join("proj"));
        std::fs::create_dir_all(&proj).unwrap();
        let d = test_driver(&data, &proj);
        std::fs::create_dir_all(&d.staging).unwrap();
        let h = TeamHandle::new();
        let missing = finish_blockers(&h, &d).unwrap();
        assert!(missing.contains("BUILD.md") && missing.contains("build("), "{missing}");
        std::fs::write(d.staging.join(BUILD_DOC), "# 빌드").unwrap();
        h.update(|s| s.build = Some(super::super::BuildInfo { command: "cargo build".into(), test: String::new(), output: String::new() }));
        assert!(finish_blockers(&h, &d).unwrap().contains("build.output"));
        h.update(|s| s.build.as_mut().unwrap().output = "../outside.exe".into());
        assert!(finish_blockers(&h, &d).unwrap().contains("프로젝트 폴더 기준"));
        h.update(|s| s.build.as_mut().unwrap().output = "target/release/app.exe".into());
        assert_eq!(finish_blockers(&h, &d), None);
        // 빌드할 것이 없는 프로젝트(문서만 등)는 명령을 비워도 된다
        h.update(|s| s.build = Some(Default::default()));
        assert_eq!(finish_blockers(&h, &d), None);
    }

    #[test]
    fn pc_summary_reads_plainly() {
        let b = clean_build(super::super::BuildInfo { command: " cargo build --release ".into(), test: "cargo test".into(), output: ".\\target\\release\\app.exe".into() });
        assert_eq!((b.command.as_str(), b.output.as_str()), ("cargo build --release", "target/release/app.exe"));
        let ok = super::super::PcCheck { build_ok: Some(true), test_ok: Some(true), output_exists: Some(true), ..Default::default() };
        assert!(ok.passed() && pc_summary(&b, &ok).contains("결과물 target/release/app.exe: 있음"));
        let bad = super::super::PcCheck { build_ok: Some(false), tail: "error[E0425]".into(), ..Default::default() };
        let text = pc_summary(&b, &bad);
        assert!(!bad.passed() && text.contains("빌드(cargo build --release): 실패") && text.contains("테스트(cargo test): 돌리지 않음") && text.contains("error[E0425]"));
    }

    #[test]
    fn lock_files_are_recognized() {
        assert!(is_lock_file("Cargo.lock") && is_lock_file("web/package-lock.json") && is_lock_file("go.sum"));
        assert!(!is_lock_file("src/lock.rs") && !is_lock_file("Cargo.toml"));
    }

    #[test]
    fn truncate_counts_chars() {
        assert_eq!(truncate("가나다라", 2), "가나…");
        assert_eq!(truncate("ab", 5), "ab");
    }
}
