//! 프로젝트 설정. 저장소의 `.orchestration/project.toml`에 두고 git으로 공유한다 (기획서 20.1~20.2).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::SettingsError;
use crate::credentials::Provider;

pub const SETTINGS_DIR: &str = ".orchestration";
pub const PROJECT_FILE: &str = "project.toml";
/// 에이전트가 절대 고치지 못하는 기본 보호 경로
pub const ALWAYS_PROTECTED: &str = ".orchestration/**";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectInfo {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Environment {
    /// digest로 고정한 이미지 (예: node:22@sha256:...)
    pub image: String,
    /// 컨테이너가 접속할 수 있는 호스트 이름
    pub network: Vec<String>,
    /// 예: "4GiB", "512MiB"
    pub memory: String,
    pub cpus: f64,
}

impl Default for Environment {
    fn default() -> Self {
        Self { image: String::new(), network: Vec::new(), memory: "4GiB".into(), cpus: 2.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MergeMode {
    /// 결과를 새 브랜치로 남긴다
    #[default]
    Branch,
    /// 결과를 패치 파일로만 남긴다
    Patch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub protected: Vec<String>,
    pub merge: MergeMode,
}

impl Default for Policy {
    fn default() -> Self {
        Self { protected: vec![ALWAYS_PROTECTED.into(), ".git/**".into()], merge: MergeMode::Branch }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Role {
    pub name: String,
    pub provider: Provider,
    pub can_write: bool,
}

impl Default for Role {
    fn default() -> Self {
        Self { name: String::new(), provider: Provider::Claude, can_write: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Meta {
    /// 자동으로 채웠지만 사용자가 아직 확인하지 않은 항목 (예: "environment.image")
    pub unconfirmed: Vec<String>,
}

impl Meta {
    fn is_empty(&self) -> bool {
        self.unconfirmed.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProjectSettings {
    pub project: ProjectInfo,
    pub environment: Environment,
    pub policy: Policy,
    pub roles: Vec<Role>,
    #[serde(skip_serializing_if = "Meta::is_empty")]
    pub meta: Meta,
}

impl ProjectSettings {
    pub fn parse(text: &str) -> Result<Self, SettingsError> {
        toml::from_str(text).map_err(|e| SettingsError::Parse(e.to_string()))
    }

    pub fn render(&self) -> Result<String, SettingsError> {
        let body = toml::to_string_pretty(self).map_err(|e| SettingsError::Parse(e.to_string()))?;
        Ok(format!(
            "# OrchestrationEditor 프로젝트 설정. 앱의 설정 화면이나 이 파일에서 직접 고칠 수 있습니다.\n{body}"
        ))
    }

    /// 저장 전에 항상 지키는 규칙을 맞춘다.
    pub fn normalize(&mut self) {
        if !self.policy.protected.iter().any(|p| p == ALWAYS_PROTECTED) {
            self.policy.protected.insert(0, ALWAYS_PROTECTED.into());
        }
        for list in [&mut self.policy.protected, &mut self.environment.network] {
            for item in list.iter_mut() {
                *item = item.trim().to_string();
            }
            list.retain(|s| !s.is_empty());
            list.dedup();
        }
        for role in &mut self.roles {
            role.name = role.name.trim().to_string();
        }
        self.meta.unconfirmed.sort();
        self.meta.unconfirmed.dedup();
    }

    pub fn confirm(&mut self, field: &str) {
        self.meta.unconfirmed.retain(|f| f != field);
    }
}

pub fn project_file(project_dir: &Path) -> PathBuf {
    project_dir.join(SETTINGS_DIR).join(PROJECT_FILE)
}

/// 파일이 있으면 읽어서 돌려준다. 없으면 None.
pub fn load(project_dir: &Path) -> Result<Option<(ProjectSettings, String)>, SettingsError> {
    match fs::read_to_string(project_file(project_dir)) {
        Ok(raw) => Ok(Some((ProjectSettings::parse(&raw)?, raw))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// 폼에서 저장: 규칙을 맞춘 뒤 TOML로 다시 쓴다.
pub fn save(project_dir: &Path, settings: &mut ProjectSettings) -> Result<String, SettingsError> {
    ensure_dir(project_dir)?;
    settings.normalize();
    let raw = settings.render()?;
    super::write_atomic(&project_file(project_dir), &raw)?;
    Ok(raw)
}

/// 원문에서 저장: 문법을 확인한 뒤 사용자가 쓴 그대로(주석 포함) 저장한다.
pub fn save_raw(project_dir: &Path, raw: &str) -> Result<ProjectSettings, SettingsError> {
    let settings = ProjectSettings::parse(raw)?;
    ensure_dir(project_dir)?;
    super::write_atomic(&project_file(project_dir), raw)?;
    Ok(settings)
}

fn ensure_dir(project_dir: &Path) -> Result<(), SettingsError> {
    if !project_dir.is_dir() {
        return Err(SettingsError::Invalid(format!("프로젝트 폴더가 없습니다: {}", project_dir.display())));
    }
    fs::create_dir_all(project_dir.join(SETTINGS_DIR))?;
    Ok(())
}

/// "4GiB", "512MiB", "2G", "1024" (바이트) 같은 표기를 바이트로 바꾼다.
pub fn parse_memory(text: &str) -> Option<i64> {
    let t = text.trim();
    let split = t.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(t.len());
    let (num, unit) = t.split_at(split);
    let value: f64 = num.parse().ok()?;
    let mult: f64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = value * mult;
    (bytes.is_finite() && bytes >= 1.0).then_some(bytes as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
# 팀 공용 설정
[project]
name = "shop-api"

[environment]
image = "node:22@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
network = ["registry.npmjs.org"]
memory = "2GiB"
cpus = 1.5

[[roles]]
name = "backend"
provider = "claude"

[[roles]]
name = "reviewer"
can_write = false
"#;

    #[test]
    fn parses_sample_with_defaults() {
        let s = ProjectSettings::parse(SAMPLE).unwrap();
        assert_eq!(s.project.name, "shop-api");
        assert_eq!(s.environment.cpus, 1.5);
        assert_eq!(s.roles.len(), 2);
        assert_eq!(s.roles[1].provider, Provider::Claude);
        assert!(!s.roles[1].can_write);
        assert_eq!(s.policy.merge, MergeMode::Branch);
    }

    #[test]
    fn render_parse_roundtrip() {
        let mut s = ProjectSettings::parse(SAMPLE).unwrap();
        s.meta.unconfirmed = vec!["environment.image".into()];
        let raw = s.render().unwrap();
        assert_eq!(ProjectSettings::parse(&raw).unwrap(), s);
    }

    #[test]
    fn parse_error_mentions_location() {
        let err = ProjectSettings::parse("[project\nname = 1").unwrap_err().to_string();
        assert!(err.contains("line") || err.contains("줄") || err.contains('1'), "{err}");
    }

    #[test]
    fn normalize_always_protects_settings_dir() {
        let mut s = ProjectSettings::default();
        s.policy.protected = vec![" src/** ".into(), "".into()];
        s.normalize();
        assert_eq!(s.policy.protected, vec![ALWAYS_PROTECTED.to_string(), "src/**".to_string()]);
    }

    #[test]
    fn save_and_save_raw_write_project_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = ProjectSettings::parse(SAMPLE).unwrap();
        save(dir.path(), &mut s).unwrap();
        let (loaded, _) = load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded, s);

        save_raw(dir.path(), SAMPLE).unwrap();
        let (_, raw) = load(dir.path()).unwrap().unwrap();
        assert!(raw.contains("# 팀 공용 설정"), "원문 저장은 주석을 보존해야 함");
        assert!(save_raw(dir.path(), "[[[").is_err());
    }

    #[test]
    fn memory_units() {
        assert_eq!(parse_memory("4GiB"), Some(4 * 1024 * 1024 * 1024));
        assert_eq!(parse_memory("512 MiB"), Some(512 * 1024 * 1024));
        assert_eq!(parse_memory("1.5g"), Some(1610612736));
        assert_eq!(parse_memory("2048"), Some(2048));
        assert_eq!(parse_memory("lots"), None);
        assert_eq!(parse_memory("4TB"), None);
    }
}
