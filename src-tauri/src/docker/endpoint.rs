//! OS마다 다른 것: Docker 엔진에 붙는 자리와 Docker Desktop을 켜는 방법.
//!
//! - Windows: named pipe(`//./pipe/docker_engine`) 하나뿐이다.
//! - macOS: Docker Desktop은 기본 설정에서 `/var/run/docker.sock`을 만들지 않고 홈 폴더 아래에만 소켓을 둔다.
//!   Finder에서 연 앱은 셸의 `DOCKER_HOST`나 docker context도 물려받지 못하므로 소켓 자리를 직접 찾는다.
//! - Linux: `/var/run/docker.sock`이 기본이고, Docker Desktop과 rootless 엔진은 사용자 폴더에 둔다.
//!
//! Docker Desktop이 아닌 엔진(Podman, 직접 띄운 dockerd 등)은 자리가 다를 수 있어 앱 설정에서 주소를 직접 적을 수 있다.

use std::path::PathBuf;

use bollard::Docker;

/// 어디에 붙을지 정한다. 앞에 있을수록 먼저다.
/// 1. 앱 설정의 Docker 주소 (`setting`, 비어 있으면 건너뜀)
/// 2. `DOCKER_HOST` 환경 변수
/// 3. 이 OS의 기본 자리
pub fn resolve(setting: &str) -> Result<String, String> {
    if !setting.trim().is_empty() {
        return normalize_host(setting);
    }
    match std::env::var("DOCKER_HOST") {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => Ok(local_default()),
    }
}

/// `resolve`가 정한 주소에 연결한다. 실제 통신은 첫 호출 때 일어나지만, 소켓 주소는 파일이 없으면 여기서 실패한다.
pub fn connect(host: &str) -> Result<Docker, bollard::errors::Error> {
    Docker::connect_with_host(host)
}

/// 사람이 적은 주소를 `unix://`, `npipe://`, `tcp://`, `http://` 꼴로 맞춘다.
/// 소켓 경로(`/var/run/docker.sock`)나 pipe 이름(`\\.\pipe\docker_engine`)만 적어도 받는다.
/// 이 OS에서 쓸 수 없는 꼴이면 까닭을 돌려준다.
pub fn normalize_host(input: &str) -> Result<String, String> {
    let s = input.trim();
    if s.starts_with("tcp://") || s.starts_with("http://") {
        return if s.split_once("://").is_some_and(|(_, rest)| !rest.is_empty()) { Ok(s.to_string()) } else { Err("Docker 주소에 호스트가 없습니다 (예: tcp://127.0.0.1:2375)".into()) };
    }
    normalize_local(s)
}

#[cfg(unix)]
fn normalize_local(s: &str) -> Result<String, String> {
    let path = s.strip_prefix("unix://").unwrap_or(s);
    if path.starts_with('/') && path.len() > 1 {
        Ok(format!("unix://{path}"))
    } else {
        Err("Docker 주소는 /var/run/docker.sock 같은 소켓 전체 경로나 tcp://127.0.0.1:2375 꼴이어야 합니다".into())
    }
}

#[cfg(windows)]
fn normalize_local(s: &str) -> Result<String, String> {
    let pipe = s.strip_prefix("npipe://").unwrap_or(s).replace('\\', "/");
    if pipe.to_ascii_lowercase().starts_with("//./pipe/") && pipe.len() > "//./pipe/".len() {
        Ok(format!("npipe://{pipe}"))
    } else {
        Err(r"Docker 주소는 \\.\pipe\docker_engine 같은 pipe 이름이나 tcp://127.0.0.1:2375 꼴이어야 합니다".into())
    }
}

#[cfg(windows)]
fn local_default() -> String {
    "npipe:////./pipe/docker_engine".to_string()
}

#[cfg(unix)]
fn local_default() -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let socket = pick_socket(&socket_candidates(home, runtime), |p| p.exists());
    format!("unix://{}", socket.to_string_lossy())
}

/// 소켓이 있을 수 있는 자리. 앞에 있을수록 먼저 고른다.
/// 하나도 없을 때(Docker가 꺼져 있을 때)는 `pick_socket`이 `FALLBACK` 번째를 고른다:
/// Docker Desktop을 켜면 소켓이 생기는 자리라서, 켠 뒤 같은 연결로 기다릴 수 있다.
#[cfg(target_os = "macos")]
fn socket_candidates(home: Option<PathBuf>, _runtime: Option<PathBuf>) -> Vec<PathBuf> {
    let mut list = vec![PathBuf::from("/var/run/docker.sock")];
    if let Some(home) = home {
        list.extend(
            [
                ".docker/run/docker.sock",     // Docker Desktop
                ".orbstack/run/docker.sock",   // OrbStack
                ".colima/default/docker.sock", // Colima
                ".rd/docker.sock",             // Rancher Desktop
            ]
            .map(|rel| home.join(rel)),
        );
    }
    list
}

#[cfg(all(unix, not(target_os = "macos")))]
fn socket_candidates(home: Option<PathBuf>, runtime: Option<PathBuf>) -> Vec<PathBuf> {
    let mut list = vec![PathBuf::from("/var/run/docker.sock")];
    if let Some(home) = home {
        list.push(home.join(".docker/desktop/docker.sock")); // Docker Desktop for Linux
    }
    if let Some(runtime) = runtime {
        list.push(runtime.join("docker.sock")); // rootless
    }
    list
}

/// 소켓이 하나도 없을 때 고를 후보의 순서. macOS는 Docker Desktop 자리, 그 밖은 시스템 기본 자리.
#[cfg(target_os = "macos")]
const FALLBACK: usize = 1;
#[cfg(all(unix, not(target_os = "macos")))]
const FALLBACK: usize = 0;

#[cfg(unix)]
fn pick_socket(candidates: &[PathBuf], exists: impl Fn(&PathBuf) -> bool) -> PathBuf {
    candidates.iter().find(|p| exists(p)).or_else(|| candidates.get(FALLBACK)).or_else(|| candidates.first()).cloned().unwrap_or_else(|| PathBuf::from("/var/run/docker.sock"))
}

/// Docker Desktop이 설치된 자리. 없으면 None.
#[cfg(windows)]
fn docker_desktop() -> Option<PathBuf> {
    // 모든 사용자용 설치와 사용자별 설치(%LOCALAPPDATA%\Programs\DockerDesktop)를 차례로 본다
    let per_user = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Programs\DockerDesktop\Docker Desktop.exe"));
    std::iter::once(PathBuf::from(r"C:\Program Files\Docker\Docker\Docker Desktop.exe")).chain(per_user).find(|p| p.is_file())
}

#[cfg(target_os = "macos")]
fn docker_desktop() -> Option<PathBuf> {
    let per_user = std::env::var_os("HOME").map(|d| PathBuf::from(d).join("Applications/Docker.app"));
    std::iter::once(PathBuf::from("/Applications/Docker.app")).chain(per_user).find(|p| p.is_dir())
}

/// Docker Desktop을 켠다. 켜기 시작했으면 true (준비될 때까지는 부른 쪽이 기다린다).
/// 설치되어 있지 않거나 이 OS에서 켜는 방법을 모르면 false.
pub fn start_docker_desktop() -> bool {
    #[cfg(windows)]
    {
        docker_desktop().is_some_and(|exe| std::process::Command::new(exe).spawn().is_ok())
    }
    #[cfg(target_os = "macos")]
    {
        // -g: 창을 앞으로 가져오지 않는다
        docker_desktop().is_some_and(|app| std::process::Command::new("/usr/bin/open").arg("-g").arg("-a").arg(app).status().is_ok_and(|s| s.success()))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn candidates() -> Vec<PathBuf> {
        socket_candidates(Some(PathBuf::from("/home/u")), Some(PathBuf::from("/run/user/1000")))
    }

    #[test]
    fn system_socket_wins_when_present() {
        assert_eq!(pick_socket(&candidates(), |_| true), PathBuf::from("/var/run/docker.sock"));
    }

    #[test]
    fn first_existing_candidate_is_picked() {
        let list = candidates();
        let last = list.last().unwrap().clone();
        assert_eq!(pick_socket(&list, |p| *p == last), last);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_finds_docker_desktop_socket_without_system_socket() {
        let desktop = PathBuf::from("/home/u/.docker/run/docker.sock");
        assert_eq!(pick_socket(&candidates(), |p| *p == desktop), desktop);
        // Docker가 꺼져 있어 소켓이 하나도 없으면 Docker Desktop이 켜질 때 생기는 자리를 고른다
        assert_eq!(pick_socket(&candidates(), |_| false), desktop);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn linux_falls_back_to_system_socket() {
        assert_eq!(pick_socket(&candidates(), |_| false), PathBuf::from("/var/run/docker.sock"));
    }

    /// 실제 Docker 엔진이 켜져 있어야 하는 테스트. `cargo test -- --ignored endpoint`로 실행.
    /// `DOCKER_HOST` 없이도 이 PC의 엔진을 찾아 붙는지 본다.
    #[tokio::test]
    #[ignore]
    async fn connects_to_local_engine_without_docker_host() {
        assert!(std::env::var_os("DOCKER_HOST").is_none(), "DOCKER_HOST를 지우고 실행하세요");
        let found = resolve("").unwrap();
        connect(&found).unwrap().ping().await.expect("Docker 엔진에 연결");
        // 같은 자리를 앱 설정에 소켓 경로만 적어도 붙는다
        let path = found.strip_prefix("unix://").unwrap();
        connect(&resolve(path).unwrap()).unwrap().ping().await.expect("적은 주소로 연결");
        // 없는 자리를 적으면 자동으로 찾은 곳으로 새지 않고 실패한다
        assert!(connect(&resolve("/nonexistent/docker.sock").unwrap()).is_err());
    }

    #[test]
    fn setting_accepts_socket_path_and_urls() {
        assert_eq!(normalize_host(" /run/user/1000/podman/podman.sock ").unwrap(), "unix:///run/user/1000/podman/podman.sock");
        assert_eq!(normalize_host("unix:///var/run/docker.sock").unwrap(), "unix:///var/run/docker.sock");
        assert_eq!(normalize_host("tcp://127.0.0.1:2375").unwrap(), "tcp://127.0.0.1:2375");
        for bad in ["docker.sock", "unix://", "/", "tcp://", "npipe:////./pipe/docker_engine", "ssh://host"] {
            assert!(normalize_host(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn setting_wins_over_everything_else() {
        assert_eq!(resolve("/custom/docker.sock").unwrap(), "unix:///custom/docker.sock");
        assert!(resolve("nonsense").is_err());
    }

    #[test]
    fn missing_home_still_yields_a_socket() {
        assert_eq!(pick_socket(&socket_candidates(None, None), |_| false), PathBuf::from("/var/run/docker.sock"));
    }
}
