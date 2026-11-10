//! 실행 한 번(목표 하나)의 상태와 자동 진행 (기획서 4장, 6.1).
//!
//! 단계: 목표 → 계획(planning/planned) → 진행(running) → 결과 확인(review) → 반영(applied).
//! 진행 중에는 선행 작업이 끝난 작업을 동시 실행 수만큼 자동으로 시작하고, 끝난 작업의 결과
//! (고칠 수 있는 경로 안의 변경)를 임시 사본에 합친다. 사용자 프로젝트는 마지막에 확인받고 바꾼다.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use super::engine::{self, ReviewFile, RunContext};
use super::plan::Plan;
use super::{RunError, RunEvent};
use crate::credentials::CredentialStore;
use crate::docker::DockerManager;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// 아직 아무것도 안 함 (목표 입력 대기)
    Idle,
    Planning,
    Planned,
    Running,
    /// 작업이 모두 끝나 결과를 확인할 차례
    Review,
    Applied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Waiting,
    Running,
    Done,
    Failed,
    /// 선행 작업이 실패해서 시작하지 못함
    Blocked,
    /// 사용자가 중지함
    Stopped,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskRun {
    pub id: String,
    pub title: String,
    pub role: String,
    pub deps: Vec<String>,
    pub owns: Vec<String>,
    pub done: Vec<String>,
    pub status: TaskStatus,
    pub started: Option<u64>,
    pub ended: Option<u64>,
    pub report: String,
    /// 임시 사본에 합친 파일
    pub merged: Vec<String>,
    /// 고칠 수 있는 경로 밖이라 합치지 않은 파일
    pub outside: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunState {
    pub phase: Phase,
    pub goal: String,
    pub plan_file: Option<String>,
    pub assumptions: Vec<String>,
    pub goal_done: Vec<String>,
    pub max_parallel: u32,
    pub started: Option<u64>,
    pub ended: Option<u64>,
    pub tasks: Vec<TaskRun>,
    pub review: Vec<ReviewFile>,
    pub applied: Vec<String>,
    /// 화면 맨 위에 보여줄 한 줄 (오류 등)
    pub message: Option<String>,
    /// 사용자가 중지했는지
    pub stopped: bool,
    /// 실행 환경(이미지)을 준비하는 중인지
    pub preparing: bool,
}

impl Default for RunState {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            goal: String::new(),
            plan_file: None,
            assumptions: vec![],
            goal_done: vec![],
            max_parallel: 1,
            started: None,
            ended: None,
            tasks: vec![],
            review: vec![],
            applied: vec![],
            message: None,
            stopped: false,
            preparing: false,
        }
    }
}

impl RunState {
    pub fn from_plan(file: &str, plan: &Plan) -> Self {
        Self {
            phase: Phase::Planned,
            goal: plan.goal.clone(),
            plan_file: Some(file.to_string()),
            assumptions: plan.assumptions.clone(),
            goal_done: plan.goal_done.clone(),
            max_parallel: plan.limits.max_parallel.max(1),
            tasks: plan
                .tasks
                .iter()
                .map(|t| TaskRun {
                    id: t.id.clone(),
                    title: t.title.clone(),
                    role: t.role.clone(),
                    deps: t.deps.clone(),
                    owns: t.owns.clone(),
                    done: t.done.clone(),
                    status: TaskStatus::Waiting,
                    started: None,
                    ended: None,
                    report: String::new(),
                    merged: vec![],
                    outside: vec![],
                    error: None,
                })
                .collect(),
            ..Self::default()
        }
    }

    /// 지금 시작할 수 있는 작업 (선행 작업이 모두 끝난 대기 작업)
    pub fn ready(&self) -> Vec<String> {
        let done: HashSet<&str> = self.tasks.iter().filter(|t| t.status == TaskStatus::Done).map(|t| t.id.as_str()).collect();
        self.tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Waiting && t.deps.iter().all(|d| done.contains(d.as_str())))
            .map(|t| t.id.clone())
            .collect()
    }

    pub fn running(&self) -> usize {
        self.tasks.iter().filter(|t| t.status == TaskStatus::Running).count()
    }

    /// 실패한 작업에 (직간접으로) 기대는 대기 작업을 막힘으로 바꾼다.
    pub fn block_dependents(&mut self) {
        loop {
            let bad: HashSet<String> = self
                .tasks
                .iter()
                .filter(|t| matches!(t.status, TaskStatus::Failed | TaskStatus::Blocked | TaskStatus::Stopped))
                .map(|t| t.id.clone())
                .collect();
            let mut changed = false;
            for t in &mut self.tasks {
                if t.status == TaskStatus::Waiting && t.deps.iter().any(|d| bad.contains(d)) {
                    t.status = TaskStatus::Blocked;
                    t.error = Some("선행 작업이 끝나지 못해 시작하지 않았습니다".into());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    fn task_mut(&mut self, id: &str) -> Option<&mut TaskRun> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 프로젝트 하나의 실행 상태. 앱이 켜져 있는 동안 메모리에 둔다.
pub struct RunHandle {
    pub state: Mutex<RunState>,
    pub cancel: AtomicBool,
    pub logs: Mutex<HashMap<String, Vec<RunEvent>>>,
    /// 임시 사본에 쓰는 동안 다른 작업이 사본을 읽지 않게 막는다
    pub staging_lock: tokio::sync::Mutex<()>,
}

const MAX_LOG_LINES: usize = 3000;

impl RunHandle {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RunState::default()),
            cancel: AtomicBool::new(false),
            logs: Mutex::new(HashMap::new()),
            staging_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn snapshot(&self) -> RunState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn update(&self, f: impl FnOnce(&mut RunState)) -> RunState {
        let mut s = self.state.lock().expect("run state lock");
        f(&mut s);
        s.clone()
    }

    pub fn push_log(&self, e: &RunEvent) {
        if let Ok(mut logs) = self.logs.lock() {
            let v = logs.entry(e.task.clone()).or_default();
            v.push(e.clone());
            if v.len() > MAX_LOG_LINES {
                let cut = v.len() - MAX_LOG_LINES;
                v.drain(..cut);
            }
        }
    }

    pub fn logs_of(&self, task: &str) -> Vec<RunEvent> {
        self.logs.lock().ok().and_then(|l| l.get(task).cloned()).unwrap_or_default()
    }

    pub fn clear_logs(&self) {
        if let Ok(mut l) = self.logs.lock() {
            l.clear();
        }
    }
}

impl Default for RunHandle {
    fn default() -> Self {
        Self::new()
    }
}

/// 실행에 필요한 것들 (백그라운드 작업이 가질 수 있게 모두 소유)
#[derive(Clone)]
pub struct Driver {
    pub project_dir: PathBuf,
    pub data_dir: PathBuf,
    pub staging: PathBuf,
    pub credentials: CredentialStore,
    pub docker: DockerManager,
    pub plan: Plan,
    pub plan_file: String,
    pub protected: Vec<String>,
    pub notify: Arc<dyn Fn(&RunState) + Send + Sync>,
    pub log: Arc<dyn Fn(RunEvent) + Send + Sync>,
}

/// 임시 사본 위치: 앱 데이터/runs/<계획 이름>/workspace
pub fn staging_dir(data_dir: &Path, project_dir: &Path, plan_file: &str) -> PathBuf {
    let key = project_dir.to_string_lossy().to_lowercase();
    let h = key.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    data_dir.join("runs").join(format!("{:08x}", h as u32)).join(plan_file.trim_end_matches(".json")).join("workspace")
}

pub const ENV_LABEL: &str = "환경";

/// 진행: 실행 환경을 준비한 뒤, 작업이 모두 끝나거나 중지될 때까지 돈다.
pub async fn drive(handle: Arc<RunHandle>, d: Driver) {
    // 0. 실행 환경 (없으면 자동으로 불러오거나 빌드)
    let s = handle.update(|s| s.preparing = true);
    (d.notify)(&s);
    let prepared = {
        let ctx = RunContext { project_dir: &d.project_dir, data_dir: &d.data_dir, credentials: &d.credentials, docker: &d.docker };
        let settings = engine::load_settings(&d.project_dir);
        match settings {
            Ok(settings) => {
                let log = d.log.clone();
                let h = handle.clone();
                let mut emit = move |text: String| {
                    let e = RunEvent { task: ENV_LABEL.into(), kind: "info", text };
                    h.push_log(&e);
                    log(e);
                };
                engine::ensure_env(&ctx, &settings, &mut emit).await.map(|_| ())
            }
            Err(e) => Err(e),
        }
    };
    if let Err(e) = prepared {
        let s = handle.update(|s| {
            s.preparing = false;
            s.phase = Phase::Planned;
            s.started = None;
            s.message = Some(format!("실행 환경을 준비하지 못했습니다: {e}"));
        });
        (d.notify)(&s);
        return;
    }
    let s = handle.update(|s| s.preparing = false);
    (d.notify)(&s);

    let mut set: tokio::task::JoinSet<(String, Result<engine::TaskOutcome, RunError>)> = tokio::task::JoinSet::new();
    loop {
        if !handle.cancel.load(Ordering::SeqCst) {
            let state = handle.snapshot();
            let slots = (state.max_parallel as usize).saturating_sub(state.running());
            for id in state.ready().into_iter().take(slots) {
                let Some(task) = d.plan.tasks.iter().find(|t| t.id == id).cloned() else { continue };
                let s = handle.update(|s| {
                    if let Some(t) = s.task_mut(&id) {
                        t.status = TaskStatus::Running;
                        t.started = Some(now());
                    }
                });
                (d.notify)(&s);
                let (h, d2) = (handle.clone(), d.clone());
                set.spawn(async move {
                    let result = run_one(&h, &d2, &task).await;
                    (task.id.clone(), result)
                });
            }
        }
        let Some(joined) = set.join_next().await else { break };
        let (id, result) = match joined {
            Ok(v) => v,
            Err(e) => (String::new(), Err(RunError::Invalid(format!("작업이 비정상 종료됐습니다: {e}")))),
        };
        let cancelled = handle.cancel.load(Ordering::SeqCst);
        let s = handle.update(|s| {
            if let Some(t) = s.task_mut(&id) {
                t.ended = Some(now());
                match result {
                    Ok(o) => {
                        t.report = o.report.clone();
                        let ok = !o.timed_out && o.exit_code == Some(0);
                        t.outside = o.files.iter().filter(|f| !f.owned && !f.protected).map(|f| f.path.clone()).collect();
                        if ok {
                            t.status = TaskStatus::Done;
                        } else if cancelled {
                            t.status = TaskStatus::Stopped;
                        } else {
                            t.status = TaskStatus::Failed;
                            t.error = Some(if o.timed_out { "시간 제한을 넘었습니다".into() } else { format!("Claude가 오류로 끝났습니다 (종료 코드 {:?})", o.exit_code) });
                        }
                    }
                    Err(e) => {
                        t.status = if cancelled { TaskStatus::Stopped } else { TaskStatus::Failed };
                        t.error = Some(e.to_string());
                    }
                }
            }
            if cancelled {
                for t in &mut s.tasks {
                    if t.status == TaskStatus::Waiting {
                        t.status = TaskStatus::Stopped;
                    }
                }
            }
            s.block_dependents();
        });
        (d.notify)(&s);
    }

    // 결과 확인 단계
    let review = engine::compare(&d.staging, &d.project_dir, &d.protected);
    let s = handle.update(|s| {
        s.ended = Some(now());
        s.stopped = handle.cancel.load(Ordering::SeqCst);
        s.phase = Phase::Review;
        match review {
            Ok(r) => s.review = r,
            Err(e) => s.message = Some(format!("결과를 비교하지 못했습니다: {e}")),
        }
    });
    (d.notify)(&s);
}

/// 작업 하나: 임시 사본을 묶어 넣고 실행한 뒤, 고칠 수 있는 경로 안의 변경을 사본에 합친다.
async fn run_one(handle: &RunHandle, d: &Driver, task: &super::plan::PlanTask) -> Result<engine::TaskOutcome, RunError> {
    let ctx = RunContext { project_dir: &d.project_dir, data_dir: &d.data_dir, credentials: &d.credentials, docker: &d.docker };
    let tar = {
        let _g = handle.staging_lock.lock().await;
        engine::project_tar(&d.staging)?
    };
    let log = d.log.clone();
    let mut emit = |e: RunEvent| {
        handle.push_log(&e);
        log(e);
    };
    let outcome = engine::run_task(&ctx, &d.plan, &d.plan_file, task, tar, &mut emit).await?;
    if !outcome.timed_out && outcome.exit_code == Some(0) {
        let tid = engine::task_container_id(&d.plan_file, &task.id)?;
        let mergeable: Vec<&super::ChangedFile> = outcome.files.iter().filter(|f| f.owned && !f.protected).collect();
        let merged = {
            let _g = handle.staging_lock.lock().await;
            engine::copy_out(&ctx, &tid, &mergeable, &d.staging).await?
        };
        let skipped = outcome.files.iter().filter(|f| !f.owned && !f.protected).count();
        emit(RunEvent {
            task: task.id.clone(),
            kind: "info",
            text: format!("결과 {}개 파일을 합쳤습니다{}", merged.len(), if skipped > 0 { format!(" · 범위 밖 {skipped}개는 합치지 않음") } else { String::new() }),
        });
        handle.update(|s| {
            if let Some(t) = s.task_mut(&task.id) {
                t.merged = merged;
            }
        });
        let _ = d.docker.remove_task(&tid, true).await;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::plan::PlanTask;

    fn plan() -> Plan {
        let t = |id: &str, deps: &[&str]| PlanTask { id: id.into(), title: id.into(), role: "developer".into(), deps: deps.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        Plan { goal: "g".into(), tasks: vec![t("T1", &[]), t("T2", &[]), t("T3", &["T1"]), t("T4", &["T1", "T3"])], limits: super::super::plan::Limits { max_parallel: 2, ..Default::default() }, ..Default::default() }
    }

    #[test]
    fn ready_follows_deps() {
        let mut s = RunState::from_plan("p.json", &plan());
        assert_eq!(s.ready(), vec!["T1", "T2"]);
        s.task_mut("T1").unwrap().status = TaskStatus::Done;
        assert_eq!(s.ready(), vec!["T2", "T3"]);
        s.task_mut("T3").unwrap().status = TaskStatus::Done;
        assert!(s.ready().contains(&"T4".to_string()));
    }

    #[test]
    fn failure_blocks_dependents_transitively() {
        let mut s = RunState::from_plan("p.json", &plan());
        s.task_mut("T1").unwrap().status = TaskStatus::Failed;
        s.block_dependents();
        let st: Vec<_> = s.tasks.iter().map(|t| (t.id.as_str(), t.status)).collect();
        assert_eq!(st, vec![("T1", TaskStatus::Failed), ("T2", TaskStatus::Waiting), ("T3", TaskStatus::Blocked), ("T4", TaskStatus::Blocked)]);
    }

    #[test]
    fn staging_dir_is_per_project_and_plan() {
        let a = staging_dir(Path::new("C:/data"), Path::new("D:/P1"), "01.json");
        let b = staging_dir(Path::new("C:/data"), Path::new("d:/p1"), "01.json");
        let c = staging_dir(Path::new("C:/data"), Path::new("D:/P2"), "01.json");
        assert_eq!(a, b, "대소문자만 다른 경로는 같은 프로젝트");
        assert_ne!(a, c);
        assert!(a.ends_with("01/workspace"));
    }

    #[test]
    fn logs_are_capped_per_task() {
        let h = RunHandle::new();
        for i in 0..(MAX_LOG_LINES + 10) {
            h.push_log(&RunEvent { task: "T1".into(), kind: "info", text: i.to_string() });
        }
        let l = h.logs_of("T1");
        assert_eq!(l.len(), MAX_LOG_LINES);
        assert_eq!(l[0].text, "10");
    }
}
