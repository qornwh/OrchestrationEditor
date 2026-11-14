//! 공급자 토큰 파일 저장소 (기획서 5.4).
//!
//! 토큰은 호스트 앱 데이터 폴더(`%LOCALAPPDATA%\<앱 ID>\credentials\`)에 평문 파일로 둔다.
//! 암호화하지 않는 대신 위치 규칙을 지킨다: 저장소·볼륨·이미지·로그·팩 내보내기에는 넣지 않는다.
//! 토큰 하나를 모든 작업 컨테이너가 공유하고, 컨테이너에는 실행(exec) 시점에만 넣는다.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize, Serializer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
    Gemini,
    Grok,
}

impl Provider {
    pub const ALL: [Provider; 4] = [Provider::Claude, Provider::Codex, Provider::Gemini, Provider::Grok];

    fn file_name(self) -> &'static str {
        match self {
            Provider::Claude => "claude.token",
            Provider::Codex => "codex.auth",
            Provider::Gemini => "gemini.auth",
            Provider::Grok => "grok.token",
        }
    }

    /// 환경변수로 넣는 공급자의 변수 이름. 인증 파일 방식(Codex, Gemini)과 미정(Grok)은 None.
    pub fn env_var(self) -> Option<&'static str> {
        match self {
            Provider::Claude => Some("CLAUDE_CODE_OAUTH_TOKEN"),
            Provider::Codex | Provider::Gemini | Provider::Grok => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error("토큰 파일을 읽거나 쓸 수 없습니다: {0}")]
    Io(#[from] std::io::Error),
    #[error("토큰이 비어 있습니다")]
    Empty,
    #[error("토큰은 64KB를 넘을 수 없습니다")]
    TooLarge,
    #[error("저장 위치 규칙 위반: {0}")]
    Location(String),
    #[error("{0:?} 공급자는 환경변수 주입을 지원하지 않습니다 (인증 파일 방식)")]
    NoEnvInjection(Provider),
    #[error("{0:?} 토큰이 저장되어 있지 않습니다")]
    Missing(Provider),
}

impl Serialize for CredentialError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

pub type CredentialResult<T> = Result<T, CredentialError>;

/// UI에 보여주는 정보. 토큰 원문은 절대 담지 않는다.
#[derive(Debug, Clone, Serialize)]
pub struct CredentialInfo {
    pub provider: Provider,
    pub saved: bool,
    /// 유닉스 시간(초)
    pub saved_at: Option<u64>,
    /// 예: "••••3f9a"
    pub masked: Option<String>,
}

/// 외부 도구용 비밀값 한 줄 (화면용, 원문 없음)
#[derive(Debug, Clone, Serialize)]
pub struct ExtraSecretInfo {
    pub name: String,
    pub masked: String,
}

const MAX_SECRET_BYTES: usize = 64 * 1024;

#[derive(Clone)]
pub struct CredentialStore {
    dir: PathBuf,
}

impl CredentialStore {
    pub fn open(dir: impl Into<PathBuf>) -> CredentialResult<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, provider: Provider) -> PathBuf {
        self.dir.join(provider.file_name())
    }

    /// 앞뒤 공백을 지우고 저장한다. 임시 파일에 쓴 뒤 이름을 바꿔서, 중간에 꺼져도 반쯤 쓴 파일이 남지 않는다.
    pub fn save(&self, provider: Provider, secret: &str) -> CredentialResult<CredentialInfo> {
        let secret = secret.trim();
        if secret.is_empty() {
            return Err(CredentialError::Empty);
        }
        if secret.len() > MAX_SECRET_BYTES {
            return Err(CredentialError::TooLarge);
        }
        let target = self.path(provider);
        let tmp = target.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(secret.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &target)?;
        Ok(self.info(provider))
    }

    pub fn load(&self, provider: Provider) -> CredentialResult<Option<String>> {
        match fs::read_to_string(self.path(provider)) {
            Ok(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn delete(&self, provider: Provider) -> CredentialResult<()> {
        match fs::remove_file(self.path(provider)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn info(&self, provider: Provider) -> CredentialInfo {
        let path = self.path(provider);
        let saved_at = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let masked = self.load(provider).ok().flatten().map(|s| mask(&s));
        CredentialInfo {
            provider,
            saved: masked.is_some(),
            saved_at: masked.as_ref().and(saved_at),
            masked,
        }
    }

    pub fn list(&self) -> Vec<CredentialInfo> {
        Provider::ALL.iter().map(|p| self.info(*p)).collect()
    }

    /// exec에 넣을 (변수 이름, 토큰) 쌍.
    pub fn exec_env(&self, provider: Provider) -> CredentialResult<(String, String)> {
        let var = provider.env_var().ok_or(CredentialError::NoEnvInjection(provider))?;
        let secret = self.load(provider)?.ok_or(CredentialError::Missing(provider))?;
        Ok((var.to_string(), secret))
    }

    /// 출력에서 가려야 할 모든 저장된 토큰 (공급자 토큰 + 외부 도구용 비밀값).
    pub fn all_secrets(&self) -> Vec<String> {
        Provider::ALL
            .iter()
            .filter_map(|p| self.load(*p).ok().flatten())
            .chain(self.extra_all().into_iter().map(|(_, v)| v))
            .collect()
    }

    // ---- 외부 도구(MCP)용 비밀값 ----
    // 이름을 붙여 저장한다 (예: GITHUB_TOKEN). 프로젝트의 mcp.json에는 `${GITHUB_TOKEN}`으로만 적고,
    // 실제 값은 여기에만 둔다. 공급자 토큰과 같은 위치 규칙을 따른다.

    fn extra_dir(&self) -> PathBuf {
        self.dir.join("env")
    }

    fn extra_path(&self, name: &str) -> CredentialResult<PathBuf> {
        let reserved = name.starts_with("CLAUDE_") || name.starts_with("ANTHROPIC_");
        if !crate::settings::mcp::is_secret_name(name) || reserved {
            return Err(CredentialError::Location(format!(
                "비밀값 이름은 영문 대문자·숫자·_ 만 쓸 수 있고 CLAUDE_·ANTHROPIC_ 으로 시작할 수 없습니다: {name:?}"
            )));
        }
        Ok(self.extra_dir().join(format!("{name}.token")))
    }

    pub fn extra_save(&self, name: &str, secret: &str) -> CredentialResult<ExtraSecretInfo> {
        let secret = secret.trim();
        if secret.is_empty() {
            return Err(CredentialError::Empty);
        }
        if secret.len() > MAX_SECRET_BYTES {
            return Err(CredentialError::TooLarge);
        }
        let target = self.extra_path(name)?;
        fs::create_dir_all(self.extra_dir())?;
        let tmp = target.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(secret.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &target)?;
        Ok(ExtraSecretInfo { name: name.to_string(), masked: mask(secret) })
    }

    pub fn extra_delete(&self, name: &str) -> CredentialResult<()> {
        match fs::remove_file(self.extra_path(name)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// 저장된 (이름, 값) 전부. 이름순.
    pub fn extra_all(&self) -> Vec<(String, String)> {
        let Ok(entries) = fs::read_dir(self.extra_dir()) else { return vec![] };
        let mut out: Vec<(String, String)> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "token"))
            .filter_map(|p| {
                let name = p.file_stem()?.to_string_lossy().to_string();
                let value = fs::read_to_string(&p).ok()?.trim().to_string();
                (!value.is_empty() && crate::settings::mcp::is_secret_name(&name)).then_some((name, value))
            })
            .collect();
        out.sort();
        out
    }

    /// 화면용 목록. 값은 가려서 준다.
    pub fn extra_list(&self) -> Vec<ExtraSecretInfo> {
        self.extra_all().into_iter().map(|(name, v)| ExtraSecretInfo { name, masked: mask(&v) }).collect()
    }

    /// 저장 폴더가 `project_dir` 안에 있으면 거부한다. 프로젝트를 등록할 때 호출해서,
    /// 토큰 파일이 저장소에 섞여 커밋되는 일을 막는다.
    pub fn ensure_outside(&self, project_dir: &Path) -> CredentialResult<()> {
        if is_inside(&self.dir, project_dir) {
            return Err(CredentialError::Location(format!(
                "토큰 폴더({})가 프로젝트 폴더({}) 안에 있습니다",
                self.dir.display(),
                project_dir.display()
            )));
        }
        Ok(())
    }
}

fn mask(secret: &str) -> String {
    let tail: String = secret.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    format!("••••{tail}")
}

/// `child`가 `parent`와 같거나 그 아래에 있는지. 가능하면 실제 경로로 비교한다.
pub fn is_inside(child: &Path, parent: &Path) -> bool {
    let canon = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (c, p) = (canon(child), canon(parent));
    // Windows는 대소문자를 구분하지 않으므로 소문자로 맞춰 비교한다.
    let norm = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    norm(&c).starts_with(norm(&p))
}

/// 출력에 비밀값이 있으면 `[REDACTED]`로 바꾼다. 하나라도 바꿨으면 true (유출 감시).
/// 8자 미만 값은 일반 단어와 겹칠 수 있어 대상에서 뺀다.
pub fn redact_secrets(text: &str, secrets: &[String]) -> (String, bool) {
    let mut out = text.to_string();
    let mut found = false;
    for s in secrets.iter().filter(|s| s.len() >= 8) {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "[REDACTED]");
            found = true;
        }
    }
    (out, found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, CredentialStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore::open(dir.path().join("credentials")).unwrap();
        (dir, store)
    }

    #[test]
    fn save_load_delete_roundtrip() {
        let (_d, s) = store();
        assert_eq!(s.load(Provider::Claude).unwrap(), None);
        let info = s.save(Provider::Claude, "  sk-ant-oat01-abcdef123456\n").unwrap();
        assert!(info.saved);
        assert_eq!(info.masked.as_deref(), Some("••••3456"));
        assert_eq!(s.load(Provider::Claude).unwrap().as_deref(), Some("sk-ant-oat01-abcdef123456"));
        s.delete(Provider::Claude).unwrap();
        assert_eq!(s.load(Provider::Claude).unwrap(), None);
        s.delete(Provider::Claude).unwrap();
    }

    #[test]
    fn rejects_empty_and_oversized() {
        let (_d, s) = store();
        assert!(matches!(s.save(Provider::Claude, "   "), Err(CredentialError::Empty)));
        assert!(matches!(s.save(Provider::Claude, &"a".repeat(MAX_SECRET_BYTES + 1)), Err(CredentialError::TooLarge)));
    }

    #[test]
    fn list_never_contains_raw_secret() {
        let (_d, s) = store();
        s.save(Provider::Claude, "secret-value-123456").unwrap();
        let json = serde_json::to_string(&s.list()).unwrap();
        assert!(!json.contains("secret-value-123456"));
        assert!(json.contains("••••3456"));
    }

    #[test]
    fn exec_env_only_for_env_providers() {
        let (_d, s) = store();
        assert!(matches!(s.exec_env(Provider::Claude), Err(CredentialError::Missing(_))));
        s.save(Provider::Claude, "tok-abcdefgh").unwrap();
        assert_eq!(
            s.exec_env(Provider::Claude).unwrap(),
            ("CLAUDE_CODE_OAUTH_TOKEN".to_string(), "tok-abcdefgh".to_string())
        );
        s.save(Provider::Codex, "{\"auth\":1}").unwrap();
        assert!(matches!(s.exec_env(Provider::Codex), Err(CredentialError::NoEnvInjection(_))));
    }

    #[test]
    fn extra_secrets_are_named_masked_and_redacted() {
        let (_d, s) = store();
        assert!(s.extra_list().is_empty());
        assert!(s.extra_save("lower", "x").is_err() && s.extra_save("../X", "x").is_err() && s.extra_save("CLAUDE_CODE_OAUTH_TOKEN", "x").is_err());
        s.extra_save("GITHUB_TOKEN", " ghp_abcdefgh1234 ").unwrap();
        s.extra_save("API_KEY", "key-00000000").unwrap();
        let list = s.extra_list();
        assert_eq!(list.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["API_KEY", "GITHUB_TOKEN"]);
        assert!(!serde_json::to_string(&list).unwrap().contains("ghp_abcdefgh1234"));
        assert!(s.all_secrets().contains(&"ghp_abcdefgh1234".to_string()), "출력에서 가릴 목록에 들어가야 함");
        s.extra_delete("API_KEY").unwrap();
        assert_eq!(s.extra_all(), vec![("GITHUB_TOKEN".to_string(), "ghp_abcdefgh1234".to_string())]);
    }

    #[test]
    fn refuses_store_inside_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("Project");
        fs::create_dir_all(&project).unwrap();
        let inside = CredentialStore::open(project.join("secrets")).unwrap();
        assert!(inside.ensure_outside(&project).is_err());
        // 대소문자만 다른 경로도 같은 폴더로 본다
        assert!(inside.ensure_outside(&dir.path().join("project")).is_err());
        let outside = CredentialStore::open(dir.path().join("appdata")).unwrap();
        assert!(outside.ensure_outside(&project).is_ok());
    }

    #[test]
    fn redacts_secrets_and_flags_leak() {
        let secrets = vec!["abcdefgh1234".to_string(), "short".to_string()];
        let (out, leaked) = redact_secrets("token=abcdefgh1234 short", &secrets);
        assert_eq!(out, "token=[REDACTED] short");
        assert!(leaked);
        let (_, leaked) = redact_secrets("nothing here", &secrets);
        assert!(!leaked);
    }
}
