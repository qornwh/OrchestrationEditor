use serde::Serializer;

/// Docker 관리 함수에서 나오는 오류. UI에는 문자열로 전달된다.
#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    #[error("Docker 엔진에 연결할 수 없습니다: {0}")]
    Connect(String),

    #[error("Docker API 오류: {0}")]
    Api(#[from] bollard::errors::Error),

    #[error("작업 ID가 올바르지 않습니다: {0:?} (영문 소문자·숫자·-·_ 만, 40자 이하, 영문이나 숫자로 시작)")]
    InvalidTaskId(String),

    #[error("정책 위반: {0}")]
    Policy(String),

    #[error("작업 컨테이너를 찾을 수 없습니다: {0}")]
    NotFound(String),

    #[error("작업 환경 준비 실패: {0}")]
    Prepare(String),
}

impl DockerError {
    /// Docker 서버가 돌려준 HTTP 상태 코드 (있을 때만).
    pub fn status_code(&self) -> Option<u16> {
        match self {
            DockerError::Api(e) => api_status(e),
            _ => None,
        }
    }
}

pub(crate) fn api_status(e: &bollard::errors::Error) -> Option<u16> {
    match e {
        bollard::errors::Error::DockerResponseServerError { status_code, .. } => Some(*status_code),
        _ => None,
    }
}

impl serde::Serialize for DockerError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

pub type DockerResult<T> = Result<T, DockerError>;
