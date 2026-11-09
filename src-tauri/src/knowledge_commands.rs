//! 지식 탭에서 부르는 Tauri 명령 (기획서 8장, 20.3).

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::State;

use crate::commands::{AppState, CmdResult};
use crate::knowledge::{Doc, DocMeta, DocSummary, KbError, Mode, Scope, Store, convert};

/// 항상(always) 문서 합계가 이 토큰 수를 넘으면 경고한다 (매 세션마다 읽히는 양).
pub const ALWAYS_TOKEN_BUDGET: usize = 4000;

fn store(state: &AppState, project: &str) -> CmdResult<Store> {
    let dir = PathBuf::from(project.trim());
    if !dir.is_dir() {
        return Err(KbError::Invalid(format!("프로젝트 폴더를 찾을 수 없습니다: {project}")).into());
    }
    Ok(Store::new(&dir, &state.data_dir))
}

#[derive(Debug, Serialize)]
pub struct KbOverview {
    pub docs: Vec<DocSummary>,
    pub team_dir: String,
    pub personal_dir: String,
    /// always 문서 토큰 합계와 경고 기준
    pub always_tokens: usize,
    pub always_budget: usize,
    pub supported: Vec<&'static str>,
}

#[tauri::command]
pub fn kb_list(state: State<'_, AppState>, project: String) -> CmdResult<KbOverview> {
    let s = store(&state, &project)?;
    let docs = s.list();
    let always_tokens = docs.iter().filter(|d| d.meta.mode == Mode::Always).map(|d| d.tokens).sum();
    Ok(KbOverview {
        team_dir: s.team.display().to_string(),
        personal_dir: s.personal.display().to_string(),
        docs,
        always_tokens,
        always_budget: ALWAYS_TOKEN_BUDGET,
        supported: convert::SUPPORTED.to_vec(),
    })
}

#[tauri::command]
pub fn kb_get(state: State<'_, AppState>, project: String, scope: Scope, id: String) -> CmdResult<Doc> {
    Ok(store(&state, &project)?.get(scope, &id)?)
}

/// 저장. `id`가 없으면 새 문서. 범위(팀↔개인)를 바꾸면 새 위치에 저장하고 원래 파일을 지운다.
#[tauri::command]
pub fn kb_save(
    state: State<'_, AppState>,
    project: String,
    scope: Scope,
    id: Option<String>,
    from_scope: Option<Scope>,
    meta: DocMeta,
    body: String,
) -> CmdResult<Doc> {
    let s = store(&state, &project)?;
    let moving = matches!((from_scope, &id), (Some(from), Some(_)) if from != scope);
    if moving {
        let old_id = id.clone().unwrap_or_default();
        let new_id = s.unique_id(scope, &old_id);
        let doc = s.save(scope, Some(&new_id), meta, &body)?;
        s.delete(from_scope.expect("checked"), &old_id)?;
        return Ok(doc);
    }
    Ok(s.save(scope, id.as_deref(), meta, &body)?)
}

#[tauri::command]
pub fn kb_delete(state: State<'_, AppState>, project: String, scope: Scope, id: String) -> CmdResult<()> {
    Ok(store(&state, &project)?.delete(scope, &id)?)
}

#[derive(Debug, Serialize)]
pub struct ImportReport {
    pub imported: Vec<DocSummary>,
    /// (파일 이름, 이유)
    pub failed: Vec<(String, String)>,
}

/// 여러 파일을 한 번에 가져온다. 하나가 실패해도 나머지는 계속한다.
#[tauri::command]
pub async fn kb_import(state: State<'_, AppState>, project: String, scope: Scope, files: Vec<String>) -> CmdResult<ImportReport> {
    let s = store(&state, &project)?;
    // PDF 변환은 오래 걸릴 수 있어 화면이 멈추지 않게 따로 돌린다
    let report = tauri::async_runtime::spawn_blocking(move || {
        let mut imported = Vec::new();
        let mut failed = Vec::new();
        for f in files {
            let path = Path::new(&f);
            match convert::import(&s, scope, path) {
                Ok(doc) => imported.push(doc),
                Err(e) => failed.push((
                    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or(f.clone()),
                    match e {
                        KbError::Import { why, .. } => why,
                        other => other.to_string(),
                    },
                )),
            }
        }
        ImportReport { imported, failed }
    })
    .await
    .map_err(|e| KbError::Invalid(format!("가져오기 작업이 중단됐습니다: {e}")))?;
    Ok(report)
}
