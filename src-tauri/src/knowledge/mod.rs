//! 지식베이스 (기획서 8장, 20.3).
//!
//! 문서는 Markdown + YAML 머리말 파일 하나다. 팀 문서는 저장소 `.orchestration/docs/`,
//! 개인 문서는 앱 데이터 `docs/`에 둔다. 에이전트에게는 나중에 읽기 전용 볼륨 `/docs`로 전달한다.

pub mod convert;
pub mod dates;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize, Serializer};

/// 문서가 에이전트에게 전달되는 방식 (기획서 8장)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// 짧고 항상 지켜야 하는 규칙. 세션마다 CLAUDE.md 등으로 넣는다
    Always,
    /// 특정 작업에서만 필요한 절차. SKILL.md로 넣는다
    Skill,
    /// 길거나 가끔 보는 자료. 에이전트가 필요할 때 검색해 읽는다
    #[default]
    Reference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// 저장소 .orchestration/docs/ (git으로 팀 공유)
    Team,
    /// 앱 데이터 docs/ (이 PC 전용)
    Personal,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DocMeta {
    pub title: String,
    pub mode: Mode,
    /// 비어 있으면 모든 역할이 받는다
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// 내용의 기준일 (YYYY-MM-DD)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub as_of: String,
    /// 원래 자료 (파일 이름, 주소 등)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub id: String,
    pub scope: Scope,
    pub meta: DocMeta,
    pub body: String,
}

/// 목록에 보여줄 요약 (본문 제외)
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DocSummary {
    pub id: String,
    pub scope: Scope,
    pub meta: DocMeta,
    pub path: String,
    /// 대략의 토큰 수 (always 문서 합계 경고용)
    pub tokens: usize,
    /// 기준일이 오래됐거나 없어서 최신성을 확인하지 못함
    pub stale: bool,
    /// 원본 파일(PDF 등)이 _source/에 있는지
    pub has_source: bool,
    /// 머리말을 읽지 못한 경우 그 이유
    pub problem: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum KbError {
    #[error("문서 파일을 읽거나 쓸 수 없습니다: {0}")]
    Io(#[from] std::io::Error),
    #[error("문서 머리말 형식이 올바르지 않습니다: {0}")]
    Meta(String),
    #[error("{0}")]
    Invalid(String),
    #[error("문서를 찾을 수 없습니다: {0}")]
    NotFound(String),
    #[error("가져오지 못했습니다 ({file}): {why}")]
    Import { file: String, why: String },
}

impl Serialize for KbError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

pub type KbResult<T> = Result<T, KbError>;

pub const SOURCE_DIR: &str = "_source";
/// 이 날수보다 오래된 기준일은 "최신성 미확인"
const STALE_DAYS: i64 = 180;

/// 팀 문서 폴더와 개인 문서 폴더
pub struct Store {
    pub team: PathBuf,
    pub personal: PathBuf,
}

impl Store {
    pub fn new(project_dir: &Path, app_data_dir: &Path) -> Self {
        Self {
            team: project_dir.join(".orchestration").join("docs"),
            personal: app_data_dir.join("docs"),
        }
    }

    pub fn dir(&self, scope: Scope) -> &Path {
        match scope {
            Scope::Team => &self.team,
            Scope::Personal => &self.personal,
        }
    }

    fn path(&self, scope: Scope, id: &str) -> KbResult<PathBuf> {
        validate_id(id)?;
        Ok(self.dir(scope).join(format!("{id}.md")))
    }

    pub fn list(&self) -> Vec<DocSummary> {
        let mut out = Vec::new();
        for scope in [Scope::Team, Scope::Personal] {
            let dir = self.dir(scope);
            let Ok(entries) = fs::read_dir(dir) else { continue };
            let mut files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md")))
                .collect();
            files.sort();
            for path in files {
                let id = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                let text = fs::read_to_string(&path).unwrap_or_default();
                let (meta, body, problem) = match parse(&text) {
                    Ok((m, b)) => (m, b, None),
                    Err(e) => (DocMeta { title: id.clone(), ..DocMeta::default() }, text.clone(), Some(e.to_string())),
                };
                let meta = DocMeta { title: if meta.title.trim().is_empty() { id.clone() } else { meta.title }, ..meta };
                out.push(DocSummary {
                    stale: is_stale(&meta.as_of, dates::today()),
                    tokens: estimate_tokens(&body),
                    has_source: has_source(dir, &id),
                    path: path.display().to_string(),
                    id,
                    scope,
                    meta,
                    problem,
                });
            }
        }
        out
    }

    pub fn get(&self, scope: Scope, id: &str) -> KbResult<Doc> {
        let path = self.path(scope, id)?;
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KbError::NotFound(id.into())),
            Err(e) => return Err(e.into()),
        };
        let (meta, body) = parse(&text)?;
        Ok(Doc { id: id.into(), scope, meta, body })
    }

    /// 저장. id가 없으면 제목으로 새 id를 만든다 (같은 이름이 있으면 -2, -3 …).
    pub fn save(&self, scope: Scope, id: Option<&str>, meta: DocMeta, body: &str) -> KbResult<Doc> {
        if meta.title.trim().is_empty() {
            return Err(KbError::Invalid("문서 제목을 입력하세요".into()));
        }
        if !meta.as_of.is_empty() && dates::parse(&meta.as_of).is_none() {
            return Err(KbError::Invalid(format!("기준일은 YYYY-MM-DD 형식이어야 합니다: {}", meta.as_of)));
        }
        let id = match id {
            Some(id) => {
                validate_id(id)?;
                id.to_string()
            }
            None => self.unique_id(scope, &slug(&meta.title)),
        };
        let text = render(&meta, body)?;
        let path = self.path(scope, &id)?;
        fs::create_dir_all(self.dir(scope))?;
        let tmp = path.with_extension("md.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path)?;
        Ok(Doc { id, scope, meta, body: body.to_string() })
    }

    /// 문서와 원본(_source)을 지운다.
    pub fn delete(&self, scope: Scope, id: &str) -> KbResult<()> {
        let path = self.path(scope, id)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(KbError::NotFound(id.into())),
            Err(e) => return Err(e.into()),
        }
        if let Some(src) = source_file(self.dir(scope), id) {
            let _ = fs::remove_file(src);
        }
        Ok(())
    }

    pub fn unique_id(&self, scope: Scope, base: &str) -> String {
        let dir = self.dir(scope);
        let taken = |id: &str| dir.join(format!("{id}.md")).exists();
        if !taken(base) {
            return base.to_string();
        }
        (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).expect("unbounded")
    }
}

/// 파일 이름으로 쓸 수 있는 id인지. 경로 구분자·상위 폴더·예약 이름을 막는다.
pub fn validate_id(id: &str) -> KbResult<()> {
    let bad = id.is_empty()
        || id.len() > 120
        || id.starts_with('.')
        || id == SOURCE_DIR
        || id.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control());
    if bad { Err(KbError::Invalid(format!("문서 이름으로 쓸 수 없습니다: {id:?}"))) } else { Ok(()) }
}

/// 제목으로 파일 이름을 만든다. 한글 등 글자는 살리고, 공백은 -로, 나머지 기호는 뺀다.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if (c.is_whitespace() || c == '-' || c == '_') && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(60).collect();
    if out.is_empty() { "doc".into() } else { out }
}

/// `---` 머리말 + 본문으로 나눈다. 머리말이 없으면 기본값과 전체 본문.
pub fn parse(text: &str) -> KbResult<(DocMeta, String)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let normalized;
    let text = if text.contains("\r\n") {
        normalized = text.replace("\r\n", "\n");
        normalized.as_str()
    } else {
        text
    };
    let Some(rest) = text.strip_prefix("---\n") else {
        return Ok((DocMeta::default(), text.to_string()));
    };
    let (yaml, body) = match rest.find("\n---\n") {
        Some(i) => (&rest[..i], &rest[i + 5..]),
        None if rest.ends_with("\n---") => (&rest[..rest.len() - 4], ""),
        None => return Err(KbError::Meta("머리말이 `---`로 닫히지 않았습니다".into())),
    };
    let meta: DocMeta = if yaml.trim().is_empty() {
        DocMeta::default()
    } else {
        serde_yaml_ng::from_str(yaml).map_err(|e| KbError::Meta(e.to_string()))?
    };
    Ok((meta, body.trim_start_matches('\n').to_string()))
}

pub fn render(meta: &DocMeta, body: &str) -> KbResult<String> {
    let yaml = serde_yaml_ng::to_string(meta).map_err(|e| KbError::Meta(e.to_string()))?;
    Ok(format!("---\n{}---\n\n{}\n", yaml, body.trim_end()))
}

/// 대략의 토큰 수: 영문 4글자, 그 밖의 글자(한글 등) 1.5글자에 1토큰 정도로 본다.
pub fn estimate_tokens(text: &str) -> usize {
    let (ascii, other) = text.chars().fold((0usize, 0usize), |(a, o), c| {
        if c.is_ascii() { (a + 1, o) } else { (a, o + 1) }
    });
    ascii / 4 + (other * 2) / 3
}

pub fn is_stale(as_of: &str, today_days: i64) -> bool {
    match dates::parse(as_of) {
        Some(d) => today_days - d > STALE_DAYS,
        None => true,
    }
}

fn source_file(dir: &Path, id: &str) -> Option<PathBuf> {
    let src = dir.join(SOURCE_DIR);
    fs::read_dir(&src).ok()?.filter_map(|e| e.ok().map(|e| e.path())).find(|p| {
        p.file_stem().is_some_and(|s| s.to_string_lossy() == id)
    })
}

fn has_source(dir: &Path, id: &str) -> bool {
    source_file(dir, id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let d = tempfile::tempdir().unwrap();
        let s = Store::new(&d.path().join("proj"), &d.path().join("app"));
        (d, s)
    }

    #[test]
    fn slug_keeps_korean_and_strips_symbols() {
        assert_eq!(slug("코딩 규칙 v2!"), "코딩-규칙-v2");
        assert_eq!(slug("  API / Error   Rules  "), "api-error-rules");
        assert_eq!(slug("???"), "doc");
    }

    #[test]
    fn id_validation_blocks_paths() {
        for bad in ["", "../x", "a/b", "a\\b", ".hidden", "_source", "c:x"] {
            assert!(validate_id(bad).is_err(), "{bad}");
        }
        assert!(validate_id("코딩-규칙").is_ok());
    }

    #[test]
    fn parse_and_render_roundtrip() {
        let meta = DocMeta {
            title: "코딩 규칙".into(),
            mode: Mode::Always,
            roles: vec!["developer".into()],
            as_of: "2026-11-10".into(),
            ..DocMeta::default()
        };
        let text = render(&meta, "본문\n\n- 하나").unwrap();
        assert!(text.starts_with("---\ntitle: 코딩 규칙\nmode: always\n"));
        let (m, b) = parse(&text).unwrap();
        assert_eq!(m, meta);
        assert_eq!(b, "본문\n\n- 하나\n");
    }

    #[test]
    fn parse_without_frontmatter_and_with_crlf() {
        let (m, b) = parse("그냥 본문").unwrap();
        assert_eq!(m.mode, Mode::Reference);
        assert_eq!(b, "그냥 본문");
        let (m, b) = parse("---\r\ntitle: T\r\nmode: skill\r\n---\r\n\r\n내용").unwrap();
        assert_eq!(m.title, "T");
        assert_eq!(m.mode, Mode::Skill);
        assert_eq!(b, "내용");
        assert!(parse("---\ntitle: T\n본문").is_err());
    }

    #[test]
    fn save_list_get_delete() {
        let (_d, s) = store();
        let a = s.save(Scope::Team, None, DocMeta { title: "코딩 규칙".into(), mode: Mode::Always, as_of: "2026-11-10".into(), ..Default::default() }, "규칙").unwrap();
        assert_eq!(a.id, "코딩-규칙");
        let b = s.save(Scope::Team, None, DocMeta { title: "코딩 규칙".into(), ..Default::default() }, "두 번째").unwrap();
        assert_eq!(b.id, "코딩-규칙-2");
        s.save(Scope::Personal, None, DocMeta { title: "개인 메모".into(), ..Default::default() }, "x").unwrap();

        let list = s.list();
        assert_eq!(list.len(), 3);
        assert_eq!(list.iter().filter(|d| d.scope == Scope::Team).count(), 2);
        assert!(list.iter().any(|d| d.id == "개인-메모" && d.scope == Scope::Personal && d.stale));

        let got = s.get(Scope::Team, "코딩-규칙").unwrap();
        assert_eq!(got.meta.mode, Mode::Always);
        assert_eq!(got.body, "규칙\n");

        s.delete(Scope::Team, "코딩-규칙").unwrap();
        assert!(matches!(s.get(Scope::Team, "코딩-규칙"), Err(KbError::NotFound(_))));
    }

    #[test]
    fn rejects_bad_input() {
        let (_d, s) = store();
        assert!(s.save(Scope::Team, None, DocMeta::default(), "x").is_err());
        assert!(s.save(Scope::Team, None, DocMeta { title: "t".into(), as_of: "11/10".into(), ..Default::default() }, "x").is_err());
        assert!(s.save(Scope::Team, Some("../escape"), DocMeta { title: "t".into(), ..Default::default() }, "x").is_err());
    }

    #[test]
    fn broken_frontmatter_still_listed_with_problem() {
        let (_d, s) = store();
        fs::create_dir_all(&s.team).unwrap();
        fs::write(s.team.join("broken.md"), "---\ntitle: [unclosed\n---\nbody").unwrap();
        let list = s.list();
        assert_eq!(list[0].id, "broken");
        assert!(list[0].problem.is_some());
    }

    #[test]
    fn token_estimate_and_staleness() {
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert_eq!(estimate_tokens("가나다"), 2);
        let today = dates::parse("2026-11-10").unwrap();
        assert!(!is_stale("2026-10-01", today));
        assert!(is_stale("2025-01-01", today));
        assert!(is_stale("", today));
    }
}
