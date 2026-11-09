//! 계획 파일 (기획서 6.3). 프로젝트의 `.orchestration/plans/*.json`.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::RunError;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Limits {
    pub max_parallel: u32,
    pub max_rounds: u32,
    pub budget_minutes: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PlanTask {
    pub id: String,
    pub title: String,
    pub role: String,
    /// 이 작업이 고칠 수 있는 경로 (glob: `**`, `*`)
    pub owns: Vec<String>,
    pub deps: Vec<String>,
    /// 에이전트에게 주는 작업 설명
    pub brief: String,
    /// 검사 가능한 완료 조건
    pub done: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Plan {
    pub goal: String,
    pub assumptions: Vec<String>,
    pub tasks: Vec<PlanTask>,
    pub goal_done: Vec<String>,
    pub limits: Limits,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanInfo {
    /// 파일 이름 (예: 01-foundation.json)
    pub file: String,
    pub goal: String,
    pub tasks: usize,
    pub problem: Option<String>,
}

pub fn plans_dir(project_dir: &Path) -> PathBuf {
    project_dir.join(".orchestration").join("plans")
}

pub fn list(project_dir: &Path) -> Vec<PlanInfo> {
    let Ok(entries) = fs::read_dir(plans_dir(project_dir)) else { return vec![] };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let file = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match load_path(&p) {
                Ok(plan) => PlanInfo { file, goal: plan.goal, tasks: plan.tasks.len(), problem: None },
                Err(e) => PlanInfo { file, goal: String::new(), tasks: 0, problem: Some(e.to_string()) },
            }
        })
        .collect()
}

pub fn load(project_dir: &Path, file: &str) -> Result<Plan, RunError> {
    if file.contains(['/', '\\']) || file.starts_with('.') {
        return Err(RunError::Invalid(format!("계획 파일 이름이 올바르지 않습니다: {file}")));
    }
    load_path(&plans_dir(project_dir).join(file))
}

fn load_path(path: &Path) -> Result<Plan, RunError> {
    let text = fs::read_to_string(path).map_err(|e| RunError::Invalid(format!("계획 파일을 읽지 못했습니다: {e}")))?;
    let plan: Plan = serde_json::from_str(&text).map_err(|e| RunError::Invalid(format!("계획 JSON 형식 오류: {e}")))?;
    validate(&plan)?;
    Ok(plan)
}

pub fn validate(plan: &Plan) -> Result<(), RunError> {
    let mut ids = std::collections::HashSet::new();
    for t in &plan.tasks {
        if t.id.trim().is_empty() || !t.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(RunError::Invalid(format!("작업 ID가 올바르지 않습니다: {:?}", t.id)));
        }
        if !ids.insert(t.id.to_ascii_lowercase()) {
            return Err(RunError::Invalid(format!("작업 ID가 겹칩니다: {}", t.id)));
        }
    }
    for t in &plan.tasks {
        for d in &t.deps {
            if !ids.contains(&d.to_ascii_lowercase()) {
                return Err(RunError::Invalid(format!("{}의 선행 작업 {}가 계획에 없습니다", t.id, d)));
            }
        }
    }
    Ok(())
}

/// 간단한 glob: `**`는 폴더를 넘어 무엇이든, `*`는 `/` 빼고 무엇이든.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p {
            [] => s.is_empty(),
            [b'*', b'*', rest @ ..] => {
                let rest = rest.strip_prefix(b"/").unwrap_or(rest);
                (0..=s.len()).any(|i| go(rest, &s[i..]))
            }
            [b'*', rest @ ..] => (0..=s.len()).take_while(|&i| i == 0 || s[i - 1] != b'/').any(|i| go(rest, &s[i..])),
            [c, rest @ ..] => s.first() == Some(c) && go(rest, &s[1..]),
        }
    }
    go(pattern.as_bytes(), path.as_bytes())
}

pub fn owned_by(task: &PlanTask, path: &str) -> bool {
    task.owns.iter().any(|p| glob_match(p, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob() {
        assert!(glob_match("crates/dc-loader/**", "crates/dc-loader/src/lib.rs"));
        assert!(glob_match("crates/*/Cargo.toml", "crates/dc-ir/Cargo.toml"));
        assert!(!glob_match("crates/*/Cargo.toml", "crates/a/b/Cargo.toml"));
        assert!(glob_match("Cargo.toml", "Cargo.toml"));
        assert!(!glob_match("Cargo.toml", "crates/x/Cargo.toml"));
        assert!(glob_match("tests/corpus/**", "tests/corpus/src/hello.c"));
        assert!(glob_match("**/*.md", "docs/a/b.md"));
        assert!(glob_match("**/*.md", "README.md"));
    }

    #[test]
    fn validate_ids_and_deps() {
        let t = |id: &str, deps: &[&str]| PlanTask { id: id.into(), deps: deps.iter().map(|d| d.to_string()).collect(), ..Default::default() };
        assert!(validate(&Plan { tasks: vec![t("T1", &[]), t("T2", &["T1"])], ..Default::default() }).is_ok());
        assert!(validate(&Plan { tasks: vec![t("T1", &[]), t("t1", &[])], ..Default::default() }).is_err());
        assert!(validate(&Plan { tasks: vec![t("T1", &["T9"])], ..Default::default() }).is_err());
        assert!(validate(&Plan { tasks: vec![t("T 1", &[])], ..Default::default() }).is_err());
    }
}
