//! 설정 (기획서 20장): 앱 설정, 프로젝트 설정, 초안 자동 감지, 실행 전 점검.

pub mod app;
pub mod detect;
pub mod mcp;
pub mod preflight;
pub mod project;

use std::fs;
use std::io::Write;
use std::path::Path;

use serde::Serializer;

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("설정 파일을 읽거나 쓸 수 없습니다: {0}")]
    Io(#[from] std::io::Error),
    #[error("설정 문법 오류: {0}")]
    Parse(String),
    #[error("{0}")]
    Invalid(String),
}

impl serde::Serialize for SettingsError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

/// 임시 파일에 쓴 뒤 이름을 바꿔서, 중간에 꺼져도 반쯤 쓴 설정 파일이 남지 않게 한다.
pub(crate) fn write_atomic(path: &Path, text: &str) -> Result<(), SettingsError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("toml.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
