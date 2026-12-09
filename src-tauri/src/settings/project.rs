//! 프로젝트 설정. 저장소의 `.orchestration/project.toml`에 두고 git으로 공유한다 (기획서 20.1~20.2).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::SettingsError;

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
    /// 리뷰 담당의 최종 확인을 통과하면 사람이 누르지 않아도 결과를 프로젝트에 반영한다.
    /// 실행 중에 사람이 직접 고친 파일은 덮어쓰지 않고 남겨 둔다
    pub auto_apply: bool,
    /// 자동으로 반영한 뒤, 리더가 적은 빌드·테스트 명령을 이 PC의 프로젝트 폴더에서 바로 돌려 결과를 확인한다.
    /// 꺼 두면 결과 화면의 버튼을 눌렀을 때만 돌린다 (명령은 팀이 적은 것이므로 PC에서 실행하는 것은 사람이 정한다)
    pub pc_check: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self { protected: vec![ALWAYS_PROTECTED.into(), ".git/**".into()], merge: MergeMode::Branch, auto_apply: false, pc_check: false }
    }
}

// ---- 팀의 고정 자리 ----
// 예전에는 프로젝트마다 역할 목록(developer, architect …)을 짰지만, 역할 이름은 리더에게 주는 이름표일 뿐
// 실제 동작은 리더의 지시가 정했다. 그래서 자리를 셋으로 고정하고, 자리마다 쓸 모델만 고른다.

/// 리더: 판단과 지시만 한다 (읽기 전용, 항상 있음)
pub const LEADER_SEAT: &str = "leader";
/// 작업자: 코드를 고친다. 리더가 "로더 담당"처럼 이름을 붙여 필요한 만큼 투입한다
pub const WORKER_SEAT: &str = "worker";
/// 리뷰: 최종 확인만 한다 (읽기 전용)
pub const REVIEWER_SEAT: &str = "reviewer";
pub const SEATS: [&str; 3] = [LEADER_SEAT, WORKER_SEAT, REVIEWER_SEAT];

/// 팀이 쓸 Claude 모델. `model` 하나로 팀 전체를 정하고, 필요한 자리만 따로 바꾼다.
/// 값은 `claude --model`에 그대로 넘긴다 (opus, sonnet, haiku, 전체 모델 ID 등).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TeamSeats {
    /// 팀 공통 모델. 빈 값이면 계정 기본 모델
    pub model: String,
    /// 자리별 모델. 빈 값이면 팀 공통 모델을 따른다
    pub leader_model: String,
    pub worker_model: String,
    pub reviewer_model: String,
    /// 팀 전체의 작업 강도 (`claude --effort`: low, medium, high, xhigh, max). 빈 값이면 모델 기본값
    pub effort: String,
}

/// `claude --effort`가 받는 값
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

impl Default for TeamSeats {
    /// 기본은 팀 전체 Opus 하나로 통일 (자리별로 따로 바꾸지 않음)
    fn default() -> Self {
        Self { model: "opus".into(), leader_model: String::new(), worker_model: String::new(), reviewer_model: String::new(), effort: String::new() }
    }
}

impl TeamSeats {
    /// 작업 강도. 비었거나 모르는 값이면 None (모델 기본값으로 돈다)
    pub fn effort(&self) -> Option<&str> {
        let e = self.effort.trim();
        EFFORTS.contains(&e).then_some(e)
    }

    /// 자리에 맞는 모델: 자리 값 → 팀 공통 값 → 없음(계정 기본). 예전 실행의 역할 이름(developer 등)은 작업자로 본다
    pub fn model_for(&self, seat: &str) -> Option<&str> {
        let own = match seat {
            LEADER_SEAT => &self.leader_model,
            REVIEWER_SEAT => &self.reviewer_model,
            _ => &self.worker_model,
        };
        [own.trim(), self.model.trim()].into_iter().find(|m| !m.is_empty())
    }

    /// 검사용: 설정에 적힌 모든 모델 값 (화면에 보일 이름, 값)
    pub fn models(&self) -> [(&'static str, &str); 4] {
        [("팀 공통", &self.model), ("리더", &self.leader_model), ("작업자", &self.worker_model), ("리뷰", &self.reviewer_model)]
    }
}

/// 모델 이름에 쓸 수 있는 글자인지 (명령줄 인자로 넘기므로 좁게 허용)
pub fn is_model_name(s: &str) -> bool {
    s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '[' | ']'))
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
    /// 팀 자리별 모델 (예전 `[[roles]]` 항목은 읽을 때 무시한다)
    pub team: TeamSeats,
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
        for m in [&mut self.team.model, &mut self.team.leader_model, &mut self.team.worker_model, &mut self.team.reviewer_model, &mut self.team.effort] {
            *m = m.trim().to_string();
        }
        // 설정 화면에서 숫자만 적으면 GiB로 본다. 단위 없는 값은 바이트로 읽혀(16 → 16바이트) 다음 실행이 막혔다
        let mem = self.environment.memory.trim();
        self.environment.memory = if !mem.is_empty() && mem.chars().all(|c| c.is_ascii_digit() || c == '.') {
            format!("{mem}GiB")
        } else {
            mem.to_string()
        };
        // 역할 목록을 없앴으므로 예전 "확인 안 함" 표시도 지운다
        self.meta.unconfirmed.retain(|f| f != "roles");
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

[team]
worker_model = "claude-sonnet-5-5"

# 예전 형식의 역할 목록은 무시된다
[[roles]]
name = "backend"
provider = "claude"
"#;

    #[test]
    fn parses_sample_with_defaults() {
        let s = ProjectSettings::parse(SAMPLE).unwrap();
        assert_eq!(s.project.name, "shop-api");
        assert_eq!(s.environment.cpus, 1.5);
        assert_eq!(s.team.worker_model, "claude-sonnet-5-5");
        assert_eq!(s.team.model, "opus", "빠진 값은 기본값");
        assert_eq!(s.team.model_for(LEADER_SEAT), Some("opus"), "자리 값이 없으면 팀 공통 모델");
        assert_eq!(s.team.model_for(WORKER_SEAT), Some("claude-sonnet-5-5"), "자리 값이 있으면 그 값");
        assert_eq!(s.team.model_for("developer"), Some("claude-sonnet-5-5"), "예전 역할 이름은 작업자");
        let blank = TeamSeats { model: " ".into(), ..TeamSeats::default() };
        assert_eq!(blank.model_for(LEADER_SEAT), None, "모두 비우면 계정 기본 모델");
        assert!(is_model_name("claude-opus-5-5") && is_model_name("opus[1m]") && !is_model_name("opus; rm -rf /"));
        assert_eq!(s.team.effort(), None, "작업 강도를 안 적으면 모델 기본값");
        let high = TeamSeats { effort: " high ".into(), ..TeamSeats::default() };
        assert_eq!(high.effort(), Some("high"));
        assert_eq!(TeamSeats { effort: "very".into(), ..TeamSeats::default() }.effort(), None);
        assert_eq!(s.policy.merge, MergeMode::Branch);
        assert!(!s.policy.auto_apply, "자동 반영은 켜야만 동작");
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
    fn normalize_reads_bare_memory_number_as_gib() {
        let mut s = ProjectSettings::default();
        for (input, want) in [("16", "16GiB"), (" 1.5 ", "1.5GiB"), ("512MiB", "512MiB"), (" 8GiB ", "8GiB"), ("", "")] {
            s.environment.memory = input.into();
            s.normalize();
            assert_eq!(s.environment.memory, want, "입력 {input:?}");
        }
        s.environment.memory = "16".into();
        s.normalize();
        assert_eq!(parse_memory(&s.environment.memory), Some(16 * 1024 * 1024 * 1024));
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
