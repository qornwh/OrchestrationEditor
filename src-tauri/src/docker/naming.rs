//! 작업 ID와 Docker 리소스 이름 규칙.
//!
//! 컨테이너·볼륨 이름은 모두 작업 ID에서 기계적으로 만든다.
//! 같은 작업 ID는 언제나 같은 이름이 되므로, 앱을 다시 켜도 기존 리소스를 찾을 수 있다.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::error::DockerError;

/// 앱이 만든 리소스임을 표시하는 라벨. 목록 조회와 정리는 이 라벨이 붙은 것만 대상으로 한다.
pub const LABEL_MANAGED: &str = "com.orchestrationeditor.managed";
pub const LABEL_TASK: &str = "com.orchestrationeditor.task";
pub const LABEL_VOLUME_ROLE: &str = "com.orchestrationeditor.volume-role";
/// 앱 전용 라벨 접두사. 사용자 라벨이 이 접두사를 쓰면 거부한다.
pub const LABEL_PREFIX: &str = "com.orchestrationeditor.";

const NAME_PREFIX: &str = "oe";
const MAX_TASK_ID_LEN: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TaskId(String);

impl TaskId {
    /// 앞뒤 공백을 지우고 소문자로 바꾼 뒤 검사한다.
    pub fn parse(raw: &str) -> Result<Self, DockerError> {
        let id = raw.trim().to_ascii_lowercase();
        let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_';
        let valid = !id.is_empty()
            && id.len() <= MAX_TASK_ID_LEN
            && id.chars().all(allowed)
            && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
        if valid {
            Ok(Self(id))
        } else {
            Err(DockerError::InvalidTaskId(raw.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn container_name(&self) -> String {
        format!("{NAME_PREFIX}-task-{}", self.0)
    }

    pub fn workspace_volume(&self) -> String {
        format!("{NAME_PREFIX}-{}-workspace", self.0)
    }

    pub fn home_volume(&self) -> String {
        format!("{NAME_PREFIX}-{}-home", self.0)
    }
}

impl TryFrom<String> for TaskId {
    type Error = DockerError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        TaskId::parse(&value)
    }
}

impl From<TaskId> for String {
    fn from(value: TaskId) -> Self {
        value.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_accepts_valid_ids() {
        let id = TaskId::parse("  T1-Backend_2 ").unwrap();
        assert_eq!(id.as_str(), "t1-backend_2");
        assert_eq!(id.container_name(), "oe-task-t1-backend_2");
        assert_eq!(id.workspace_volume(), "oe-t1-backend_2-workspace");
        assert_eq!(id.home_volume(), "oe-t1-backend_2-home");
    }

    #[test]
    fn rejects_invalid_ids() {
        for bad in ["", "   ", "-t1", "_t1", "t1/../x", "t 1", "작업1", "a.b", &"a".repeat(41)] {
            assert!(TaskId::parse(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn accepts_max_length() {
        assert!(TaskId::parse(&"a".repeat(40)).is_ok());
    }
}
