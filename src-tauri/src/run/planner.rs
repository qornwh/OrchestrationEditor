//! 계획 에이전트: 한 줄 목표 → 작업 계획 JSON (기획서 4장 3단계, 6.3).
//!
//! 실행 환경 컨테이너에서 Claude가 프로젝트 사본과 지식 문서를 보고 계획을 쓴다.
//! 결과는 `.orchestration/plans/<날짜-시각>.json`으로 저장한다.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use super::engine::{RunContext, ensure_env, load_settings, prepare, project_tar, run_claude};
use super::plan::{self, Plan};
use super::{RunError, RunEvent};
use crate::docker::TaskId;
use crate::knowledge::dates;

pub const PLANNER_LABEL: &str = "계획";

/// 계획을 세우는 데 줄 지시
pub fn planner_prompt(goal: &str, roles: &[(String, bool)], feedback: Option<&str>, previous: Option<&Plan>, max_parallel: u32) -> String {
    let roles_text = roles
        .iter()
        .filter(|(_, write)| *write)
        .map(|(r, _)| format!("- {r}"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut p = format!(
        "당신은 이 프로젝트의 계획 담당입니다. 아래 목표를 이룰 작업 계획을 세우세요.\n\n\
         # 목표\n{goal}\n\n\
         # 쓸 수 있는 역할 (작업마다 하나)\n{roles_text}\n\n\
         # 계획 규칙\n\
         - /workspace의 프로젝트와 지식 문서(CLAUDE.md, /home/agent/docs)를 먼저 읽고 현재 상태에 맞게 세운다.\n\
         - 작업은 2~6개. 각 작업은 한 사람이 한 번에 끝낼 수 있는 크기.\n\
         - 인터페이스·공통 타입처럼 다른 작업이 기대는 것은 첫 작업(계약)으로 둔다.\n\
         - 작업마다 고칠 수 있는 경로(owns)를 glob으로 정하고, **작업끼리 겹치지 않게** 한다.\n\
         - deps에는 먼저 끝나야 하는 작업 ID만 넣는다. 서로 독립인 작업은 동시에 돌 수 있다 (동시 실행 {max_parallel}개).\n\
         - done(완료 조건)은 명령이나 파일로 확인할 수 있게 쓴다. 예: \"cargo test -p dc-loader 통과\".\n\
         - 제목·설명은 한국어로 짧게.\n\
         - 파일은 만들거나 고치지 않는다. 계획만 쓴다.\n\n\
         # 출력 형식\n\
         마지막 응답은 아래 형식의 JSON **하나만** ```json 코드 블록에 담는다. 다른 설명은 붙이지 않는다.\n\
         ```json\n\
         {{\n  \"goal\": \"목표 한 줄\",\n  \"assumptions\": [\"계획이 기대는 가정\"],\n  \"tasks\": [\n    {{\"id\": \"T1\", \"title\": \"짧은 제목\", \"role\": \"역할\", \"owns\": [\"경로/**\"], \"deps\": [], \"brief\": \"무엇을 어떻게\", \"done\": [\"확인 가능한 조건\"]}}\n  ],\n  \"goal_done\": [\"목표 전체 완료 조건\"]\n}}\n\
         ```\n"
    );
    if let Some(prev) = previous {
        p.push_str(&format!(
            "\n# 이전 계획\n```json\n{}\n```\n",
            serde_json::to_string_pretty(prev).unwrap_or_default()
        ));
    }
    if let Some(f) = feedback.filter(|f| !f.trim().is_empty()) {
        p.push_str(&format!("\n# 사람의 수정 요청 (이전 계획을 이렇게 고쳐서 다시 쓴다)\n{f}\n"));
    }
    p
}

/// 응답에서 계획 JSON을 꺼낸다: ```json 블록이 있으면 그 안, 없으면 첫 `{`부터 마지막 `}`까지.
pub fn extract_json(text: &str) -> Option<&str> {
    if let Some(start) = text.find("```json") {
        let rest = &text[start + 7..];
        if let Some(end) = rest.find("```") {
            return Some(rest[..end].trim());
        }
    }
    let s = text.find('{')?;
    let e = text.rfind('}')?;
    (e > s).then(|| &text[s..=e])
}

/// 계획이 프로젝트에 맞는지 확인한다 (ID, 선행 작업, 역할, 경로 겹침).
pub fn check(plan: &Plan, roles: &[(String, bool)]) -> Result<(), RunError> {
    plan::validate(plan)?;
    if plan.tasks.is_empty() {
        return Err(RunError::Invalid("계획에 작업이 없습니다".into()));
    }
    let known: HashSet<&str> = roles.iter().map(|(r, _)| r.as_str()).collect();
    for t in &plan.tasks {
        if !known.contains(t.role.as_str()) {
            return Err(RunError::Invalid(format!("{}의 역할 '{}'가 프로젝트 설정에 없습니다", t.id, t.role)));
        }
        if t.owns.is_empty() {
            return Err(RunError::Invalid(format!("{}에 고칠 수 있는 경로(owns)가 없습니다", t.id)));
        }
    }
    // 같은 경로 패턴을 두 작업이 가지면 겹침으로 본다
    let mut seen: Vec<(&str, &str)> = Vec::new();
    for t in &plan.tasks {
        for o in &t.owns {
            if let Some((other, _)) = seen.iter().find(|(_, p)| *p == o.as_str() || plan::glob_match(p, o) || plan::glob_match(o, p)) {
                return Err(RunError::Invalid(format!("{}와 {}의 고칠 경로가 겹칩니다: {o}", other, t.id)));
            }
            seen.push((t.id.as_str(), o.as_str()));
        }
    }
    if cycle(plan) {
        return Err(RunError::Invalid("선행 작업이 서로를 기다리는 순환이 있습니다".into()));
    }
    Ok(())
}

fn cycle(plan: &Plan) -> bool {
    let mut done: HashSet<String> = HashSet::new();
    loop {
        let before = done.len();
        for t in &plan.tasks {
            if !done.contains(&t.id) && t.deps.iter().all(|d| done.contains(d)) {
                done.insert(t.id.clone());
            }
        }
        if done.len() == plan.tasks.len() {
            return false;
        }
        if done.len() == before {
            return true;
        }
    }
}

/// 저장할 파일 이름: 20261110-031215.json (UTC)
pub fn plan_file_name() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let day = secs.div_euclid(86_400);
    let t = secs.rem_euclid(86_400);
    format!("{}-{:02}{:02}{:02}.json", dates::format(day).replace('-', ""), t / 3600, (t % 3600) / 60, t % 60)
}

pub struct PlanRequest<'a> {
    pub goal: &'a str,
    pub feedback: Option<&'a str>,
    pub previous: Option<&'a str>,
    pub max_parallel: u32,
    pub budget_minutes: u32,
    pub max_rounds: u32,
}

/// 계획을 세워 저장하고 (파일 이름, 계획)을 돌려준다.
pub async fn make_plan(ctx: &RunContext<'_>, req: PlanRequest<'_>, emit: &mut (dyn FnMut(RunEvent) + Send)) -> Result<(String, Plan), RunError> {
    if req.goal.trim().is_empty() {
        return Err(RunError::Invalid("목표를 입력하세요".into()));
    }
    let settings = load_settings(ctx.project_dir)?;
    let roles: Vec<(String, bool)> = settings.roles.iter().map(|r| (r.name.clone(), r.can_write)).collect();
    if !roles.iter().any(|(_, w)| *w) {
        return Err(RunError::Invalid("파일을 고칠 수 있는 역할이 없습니다. 프로젝트 설정에서 역할을 추가하세요".into()));
    }
    let previous = match req.previous {
        Some(f) => Some(plan::load(ctx.project_dir, f)?),
        None => None,
    };
    let image = ensure_env(ctx, &settings, &mut |text: String| emit(RunEvent { task: PLANNER_LABEL.into(), kind: "info", text })).await?;
    let tid = TaskId::parse("planner")?;
    let mut log = |kind: &'static str, text: String| emit(RunEvent { task: PLANNER_LABEL.into(), kind, text });
    prepare(ctx, &tid, &settings, &image, project_tar(ctx.project_dir)?, "architect", &mut log).await?;
    emit(RunEvent { task: PLANNER_LABEL.into(), kind: "info", text: "계획을 세우는 중".into() });

    let prompt = planner_prompt(req.goal, &roles, req.feedback, previous.as_ref(), req.max_parallel);
    let result = run_claude(ctx, &tid, prompt, 20, PLANNER_LABEL, emit).await;
    let _ = ctx.docker.remove_task(&tid, true).await;
    let result = result?;
    if result.timed_out {
        return Err(RunError::Invalid("계획이 20분 안에 끝나지 않았습니다".into()));
    }
    let json = extract_json(&result.report).ok_or_else(|| RunError::Invalid("계획 에이전트가 JSON을 내지 않았습니다. 다시 세워 보세요".into()))?;
    let mut plan: Plan = serde_json::from_str(json).map_err(|e| RunError::Invalid(format!("계획 JSON을 읽지 못했습니다: {e}")))?;
    if plan.goal.trim().is_empty() {
        plan.goal = req.goal.trim().to_string();
    }
    plan.limits.max_parallel = req.max_parallel.max(1);
    plan.limits.budget_minutes = req.budget_minutes.max(1);
    plan.limits.max_rounds = req.max_rounds.max(1);
    check(&plan, &roles)?;

    let file = plan_file_name();
    let dir = plan::plans_dir(ctx.project_dir);
    std::fs::create_dir_all(&dir).map_err(|e| RunError::Invalid(e.to_string()))?;
    std::fs::write(dir.join(&file), serde_json::to_string_pretty(&plan).unwrap_or_default())
        .map_err(|e| RunError::Invalid(format!("계획을 저장하지 못했습니다: {e}")))?;
    emit(RunEvent { task: PLANNER_LABEL.into(), kind: "info", text: format!("계획 저장: {file}") });
    Ok((file, plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::plan::PlanTask;

    fn roles() -> Vec<(String, bool)> {
        vec![("architect".into(), true), ("developer".into(), true), ("reviewer".into(), false)]
    }

    fn task(id: &str, role: &str, owns: &[&str], deps: &[&str]) -> PlanTask {
        PlanTask {
            id: id.into(),
            role: role.into(),
            owns: owns.iter().map(|s| s.to_string()).collect(),
            deps: deps.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn prompt_lists_writable_roles_and_feedback() {
        let p = planner_prompt("CLI 만들기", &roles(), Some("작업을 3개로"), None, 2);
        assert!(p.contains("- architect") && p.contains("- developer"));
        assert!(!p.contains("- reviewer"), "읽기 전용 역할은 작업에 쓰지 않음");
        assert!(p.contains("작업을 3개로") && p.contains("동시 실행 2개"));
    }

    #[test]
    fn extracts_json_block_or_braces() {
        assert_eq!(extract_json("설명\n```json\n{\"a\":1}\n```\n끝"), Some("{\"a\":1}"));
        assert_eq!(extract_json("앞 {\"a\":{\"b\":2}} 뒤"), Some("{\"a\":{\"b\":2}}"));
        assert_eq!(extract_json("없음"), None);
    }

    #[test]
    fn check_catches_bad_plans() {
        let ok = Plan { tasks: vec![task("T1", "architect", &["Cargo.toml"], &[]), task("T2", "developer", &["crates/a/**"], &["T1"])], ..Default::default() };
        assert!(check(&ok, &roles()).is_ok());
        let unknown_role = Plan { tasks: vec![task("T1", "designer", &["x/**"], &[])], ..Default::default() };
        assert!(check(&unknown_role, &roles()).is_err());
        let overlap = Plan { tasks: vec![task("T1", "developer", &["crates/**"], &[]), task("T2", "developer", &["crates/a/**"], &[])], ..Default::default() };
        assert!(check(&overlap, &roles()).unwrap_err().to_string().contains("겹칩니다"));
        let cyc = Plan { tasks: vec![task("T1", "developer", &["a/**"], &["T2"]), task("T2", "developer", &["b/**"], &["T1"])], ..Default::default() };
        assert!(check(&cyc, &roles()).unwrap_err().to_string().contains("순환"));
        assert!(check(&Plan::default(), &roles()).is_err());
    }

    #[test]
    fn file_name_shape() {
        let n = plan_file_name();
        assert_eq!(n.len(), "20261110-031215.json".len());
        assert!(n.ends_with(".json"));
    }
}
