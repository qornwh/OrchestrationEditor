//! 앱 설정 (내 PC 전용). `%LOCALAPPDATA%\<앱 ID>\settings.toml` (기획서 20.1).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::SettingsError;

/// 실행할 때마다 사용자에게 무엇을 확인받을지 (기획서 18.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmBeforeRun {
    /// 목표와 계획만 확인
    #[default]
    Plan,
    /// 목표·계획에 예산과 결과 반영 방식까지 확인
    PlanAndBudget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunDefaults {
    pub max_parallel: u32,
    pub max_rounds: u32,
    /// 목표 하나에 쓸 최대 시간(분)
    pub budget_minutes: u32,
}

impl Default for RunDefaults {
    fn default() -> Self {
        Self { max_parallel: 3, max_rounds: 5, budget_minutes: 60 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppSettings {
    /// 첫 실행 마법사를 끝냈는지
    pub setup_done: bool,
    pub run: RunDefaults,
    pub confirm_before_run: ConfirmBeforeRun,
    /// 열려 있는 프로젝트 탭 (탭 순서대로)
    pub recent_projects: Vec<String>,
    /// 마지막으로 보던 프로젝트. 앱을 다시 켜면 이 탭을 연다.
    pub last_project: Option<String>,
    /// 실행 환경 스냅샷(.tar)을 둘 폴더. 비어 있으면 앱 데이터 폴더의 `snapshots`.
    /// 프로젝트마다 1GB가 넘을 수 있어 C 드라이브가 아닌 곳에 두고 싶을 때 바꾼다.
    pub snapshot_dir: String,
    /// Docker 엔진 주소. 비어 있으면 `DOCKER_HOST`와 OS별 기본 자리에서 자동으로 찾는다.
    /// Docker Desktop이 아닌 엔진을 쓸 때만 적는다 (소켓 경로, pipe 이름, `tcp://` 주소).
    pub docker_host: String,
}

const MAX_RECENT: usize = 12;

impl AppSettings {
    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| SettingsError::Parse(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        self.validate()?;
        let text = toml::to_string_pretty(self).map_err(|e| SettingsError::Parse(e.to_string()))?;
        super::write_atomic(path, &text)
    }

    pub fn validate(&self) -> Result<(), SettingsError> {
        let r = &self.run;
        if !(1..=16).contains(&r.max_parallel) {
            return Err(SettingsError::Invalid("동시 실행 수는 1~16 사이여야 합니다".into()));
        }
        if !(1..=50).contains(&r.max_rounds) {
            return Err(SettingsError::Invalid("반복 횟수는 1~50 사이여야 합니다".into()));
        }
        if !(1..=24 * 60).contains(&r.budget_minutes) {
            return Err(SettingsError::Invalid("예산(분)은 1~1440 사이여야 합니다".into()));
        }
        let snap = self.snapshot_dir.trim();
        if !snap.is_empty() && !Path::new(snap).is_absolute() {
            return Err(SettingsError::Invalid("스냅샷 폴더는 D:\\vm 처럼 드라이브부터 적은 전체 경로여야 합니다".into()));
        }
        if !self.docker_host.trim().is_empty() {
            crate::docker::endpoint::normalize_host(&self.docker_host).map_err(SettingsError::Invalid)?;
        }
        Ok(())
    }

    /// 지금 쓰는 스냅샷 폴더 (설정이 비어 있으면 기본 위치)
    pub fn snapshot_dir_in(&self, data_dir: &Path) -> PathBuf {
        match self.snapshot_dir.trim() {
            "" => default_snapshot_dir(data_dir),
            s => PathBuf::from(s),
        }
    }

    /// 탭이 없으면 맨 뒤에 추가하고, 있으면 순서를 그대로 둔다 (탭이 옮겨 다니지 않게).
    pub fn remember_project(&mut self, dir: &Path) {
        let key = dir.display().to_string();
        if !self.recent_projects.iter().any(|p| p.eq_ignore_ascii_case(&key)) {
            self.recent_projects.push(key.clone());
            if self.recent_projects.len() > MAX_RECENT {
                self.recent_projects.remove(0);
            }
        }
        self.last_project = Some(key);
    }

    pub fn forget_project(&mut self, dir: &Path) {
        let key = dir.display().to_string();
        self.recent_projects.retain(|p| !p.eq_ignore_ascii_case(&key));
        if self.last_project.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&key)) {
            self.last_project = self.recent_projects.last().cloned();
        }
    }
}

pub fn app_settings_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("settings.toml")
}

pub fn default_snapshot_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("snapshots")
}

/// 앱 설정을 읽어 스냅샷 폴더를 정한다. 설정을 못 읽으면 기본 위치를 쓴다 (실행을 막지 않게).
pub fn snapshot_dir_for(app_data_dir: &Path) -> PathBuf {
    AppSettings::load(&app_settings_path(app_data_dir)).unwrap_or_default().snapshot_dir_in(app_data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_defaults_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = app_settings_path(dir.path());
        let mut s = AppSettings::load(&path).unwrap();
        assert_eq!(s, AppSettings::default());
        s.setup_done = true;
        s.run.max_parallel = 4;
        s.confirm_before_run = ConfirmBeforeRun::PlanAndBudget;
        s.save(&path).unwrap();
        assert_eq!(AppSettings::load(&path).unwrap(), s);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("confirm_before_run = \"plan_and_budget\""));
    }

    #[test]
    fn snapshot_dir_defaults_and_must_be_absolute() {
        // 절대 경로의 모양이 OS마다 다르다
        let (data, vm) = if cfg!(windows) { ("C:/data", "D:/vm") } else { ("/data", "/mnt/vm") };
        let data = Path::new(data);
        let mut s = AppSettings::default();
        assert_eq!(s.snapshot_dir_in(data), data.join("snapshots"));
        s.snapshot_dir = vm.into();
        assert_eq!(s.snapshot_dir_in(data), PathBuf::from(vm));
        assert!(s.validate().is_ok());
        s.snapshot_dir = "vm".into();
        assert!(s.validate().is_err(), "상대 경로는 막아야 함");
    }

    #[test]
    fn docker_host_is_optional_and_checked() {
        let mut s = AppSettings::default();
        assert!(s.docker_host.is_empty() && s.validate().is_ok());
        s.docker_host = "tcp://127.0.0.1:2375".into();
        assert!(s.validate().is_ok());
        s.docker_host = "docker".into();
        assert!(s.validate().is_err());
    }

    #[test]
    fn rejects_out_of_range_values() {
        let mut s = AppSettings::default();
        s.run.max_parallel = 0;
        assert!(s.validate().is_err());
    }

    #[test]
    fn tabs_keep_order_dedupe_and_cap() {
        let mut s = AppSettings::default();
        for i in 0..14 {
            s.remember_project(Path::new(&format!("D:/p{i}")));
        }
        assert_eq!(s.recent_projects.len(), MAX_RECENT);
        assert_eq!(s.recent_projects[0], "D:/p2");
        let before = s.recent_projects.clone();
        s.remember_project(Path::new("D:/P5"));
        assert_eq!(s.recent_projects, before, "이미 있는 탭은 순서가 바뀌지 않아야 함");
        assert_eq!(s.last_project.as_deref(), Some("D:/P5"));
    }

    #[test]
    fn forget_moves_last_project() {
        let mut s = AppSettings::default();
        s.remember_project(Path::new("D:/a"));
        s.remember_project(Path::new("D:/b"));
        s.forget_project(Path::new("D:/B"));
        assert_eq!(s.recent_projects, vec!["D:/a".to_string()]);
        assert_eq!(s.last_project.as_deref(), Some("D:/a"));
    }
}
