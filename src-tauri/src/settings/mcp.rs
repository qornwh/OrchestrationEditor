//! 외부 MCP 서버 설정. 프로젝트의 `.orchestration/mcp.json`에 두어 프로젝트 폴더와 함께 옮겨 다닌다.
//!
//! 형식은 Claude Code의 MCP 설정과 같다: `{"mcpServers": {"이름": {"command": …} 또는 {"type": "http", "url": …}}}`.
//! 토큰 같은 비밀값은 파일에 적지 않고 `${이름}`으로만 적는다. 실제 값은 앱의 토큰 저장소(앱 설정 화면)에 두고,
//! 턴을 실행할 때 컨테이너의 메모리 전용 폴더에만 풀어서 넣는다.

use std::fs;
use std::path::{Path, PathBuf};

use super::SettingsError;

pub const MCP_FILE: &str = "mcp.json";

pub fn mcp_file(project_dir: &Path) -> PathBuf {
    project_dir.join(super::project::SETTINGS_DIR).join(MCP_FILE)
}

/// 설정을 확인하고 서버 이름 목록을 돌려준다.
pub fn validate(raw: &str) -> Result<Vec<String>, SettingsError> {
    let v: serde_json::Value = serde_json::from_str(raw).map_err(|e| SettingsError::Parse(format!("MCP 설정이 올바른 JSON이 아닙니다: {e}")))?;
    let servers = v
        .get("mcpServers")
        .and_then(|s| s.as_object())
        .ok_or_else(|| SettingsError::Invalid("MCP 설정 맨 위에 \"mcpServers\": { … } 가 있어야 합니다".into()))?;
    for (name, s) in servers {
        let ok_name = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok_name {
            return Err(SettingsError::Invalid(format!("MCP 서버 이름은 영문·숫자·-·_ 만 쓸 수 있습니다: {name:?}")));
        }
        let has = |k: &str| s.get(k).and_then(|x| x.as_str()).is_some_and(|x| !x.trim().is_empty());
        if !has("command") && !has("url") {
            return Err(SettingsError::Invalid(format!("MCP 서버 {name}에 command(실행 명령) 또는 url(주소)이 있어야 합니다")));
        }
    }
    Ok(servers.keys().cloned().collect())
}

/// 저장된 설정 (원문, 서버 이름). 파일이 없으면 None. 문법이 틀리면 오류.
pub fn load(project_dir: &Path) -> Result<Option<(String, Vec<String>)>, SettingsError> {
    match fs::read_to_string(mcp_file(project_dir)) {
        Ok(raw) if raw.trim().is_empty() => Ok(None),
        Ok(raw) => {
            let names = validate(&raw)?;
            Ok(Some((raw, names)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 저장한다. 빈 문자열이면 파일을 지운다 (MCP를 쓰지 않음).
pub fn save(project_dir: &Path, raw: &str) -> Result<Vec<String>, SettingsError> {
    let path = mcp_file(project_dir);
    if raw.trim().is_empty() {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        return Ok(vec![]);
    }
    let names = validate(raw)?;
    super::write_atomic(&path, raw)?;
    Ok(names)
}

/// 서버 하나를 설정에 더하거나 바꾼다 (다른 서버는 그대로 둔다). 팀의 리더가 정한 서버를 앱이 대신 적을 때 쓴다.
pub fn upsert(project_dir: &Path, name: &str, config: &serde_json::Value) -> Result<(), SettingsError> {
    let mut root: serde_json::Value = match load(project_dir)? {
        Some((raw, _)) => serde_json::from_str(&raw).map_err(|e| SettingsError::Parse(e.to_string()))?,
        None => serde_json::json!({ "mcpServers": {} }),
    };
    root["mcpServers"][name] = config.clone();
    let raw = serde_json::to_string_pretty(&root).map_err(|e| SettingsError::Parse(e.to_string()))?;
    save(project_dir, &raw)?;
    Ok(())
}

/// 서버 설정을 사람이 읽을 한 줄로 (주소 또는 실행 명령)
pub fn describe(config: &serde_json::Value) -> String {
    let text = |k: &str| config.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    if !text("url").is_empty() {
        return format!("주소 {}", text("url"));
    }
    let args: Vec<String> = config.get("args").and_then(|a| a.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    format!("명령 {} {}", text("command"), args.join(" ")).trim().to_string()
}

/// 설정에 적힌 `${이름}` 목록 (중복 없이, 나온 순서대로)
pub fn secret_refs(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = raw;
    while let Some(i) = rest.find("${") {
        rest = &rest[i + 2..];
        let Some(end) = rest.find('}') else { break };
        let name = &rest[..end];
        if is_secret_name(name) && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
        rest = &rest[end + 1..];
    }
    out
}

/// 비밀값 이름: 환경변수처럼 영문 대문자·숫자·_ (첫 글자는 숫자가 아님)
pub fn is_secret_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// `${이름}`을 저장된 값으로 바꾼다. (바꾼 설정, 값이 없어 바꾸지 못한 이름들)
/// 값은 JSON 문자열 안에 들어가므로 따옴표·역슬래시를 이스케이프한다.
pub fn expand(raw: &str, secrets: &[(String, String)]) -> (String, Vec<String>) {
    let mut out = raw.to_string();
    let mut missing = Vec::new();
    for name in secret_refs(raw) {
        match secrets.iter().find(|(n, _)| *n == name) {
            Some((_, value)) => {
                let quoted = serde_json::to_string(value).unwrap_or_default();
                let inner = quoted.trim_start_matches('"').trim_end_matches('"');
                out = out.replace(&format!("${{{name}}}"), inner);
            }
            None => missing.push(name),
        }
    }
    (out, missing)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"mcpServers": {
        "github": {"type": "http", "url": "https://api.example.com/mcp", "headers": {"Authorization": "Bearer ${GITHUB_TOKEN}"}},
        "files": {"command": "npx", "args": ["-y", "some-mcp"], "env": {"KEY": "${API_KEY}", "AGAIN": "${GITHUB_TOKEN}"}}
    }}"#;

    #[test]
    fn validates_shape_and_lists_servers() {
        let mut names = validate(SAMPLE).unwrap();
        names.sort();
        assert_eq!(names, ["files", "github"]);
        assert!(validate("{").is_err());
        assert!(validate(r#"{"servers": {}}"#).is_err());
        assert!(validate(r#"{"mcpServers": {"bad name": {"command": "x"}}}"#).is_err());
        assert!(validate(r#"{"mcpServers": {"x": {"args": []}}}"#).is_err());
        assert_eq!(validate(r#"{"mcpServers": {}}"#).unwrap().len(), 0);
    }

    #[test]
    fn finds_and_expands_secret_refs() {
        assert_eq!(secret_refs(SAMPLE), ["GITHUB_TOKEN", "API_KEY"]);
        assert!(secret_refs("${lower} ${1X} ${").is_empty());
        let (out, missing) = expand(SAMPLE, &[("GITHUB_TOKEN".into(), "gh\"p\\1".into())]);
        assert_eq!(missing, ["API_KEY"]);
        assert!(out.contains(r#"Bearer gh\"p\\1"#) && out.contains("${API_KEY}") && !out.contains("${GITHUB_TOKEN}"));
        assert!(serde_json::from_str::<serde_json::Value>(&out).is_ok(), "바꾼 뒤에도 올바른 JSON");
    }

    #[test]
    fn upsert_adds_and_replaces_one_server() {
        let d = tempfile::tempdir().unwrap();
        upsert(d.path(), "docs", &serde_json::json!({"command": "npx", "args": ["-y", "docs-mcp"]})).unwrap();
        upsert(d.path(), "github", &serde_json::json!({"type": "http", "url": "https://a/mcp"})).unwrap();
        upsert(d.path(), "docs", &serde_json::json!({"command": "uvx", "args": ["docs"]})).unwrap();
        let (raw, mut names) = load(d.path()).unwrap().unwrap();
        names.sort();
        assert_eq!(names, ["docs", "github"]);
        assert!(raw.contains("uvx") && !raw.contains("docs-mcp"));
        assert!(upsert(d.path(), "bad name", &serde_json::json!({"command": "x"})).is_err());
        assert_eq!(load(d.path()).unwrap().unwrap().1.len(), 2, "틀린 서버는 파일을 바꾸지 않는다");
        assert_eq!(describe(&serde_json::json!({"command": "npx", "args": ["-y", "p"]})), "명령 npx -y p");
        assert_eq!(describe(&serde_json::json!({"url": "https://a/mcp"})), "주소 https://a/mcp");
    }

    #[test]
    fn save_load_and_delete() {
        let d = tempfile::tempdir().unwrap();
        assert!(load(d.path()).unwrap().is_none());
        assert!(save(d.path(), "not json").is_err());
        assert_eq!(save(d.path(), SAMPLE).unwrap().len(), 2);
        assert_eq!(load(d.path()).unwrap().unwrap().1.len(), 2);
        save(d.path(), "  ").unwrap();
        assert!(load(d.path()).unwrap().is_none() && !mcp_file(d.path()).exists());
    }
}
