//! 프로젝트 폴더를 훑어 설정 초안을 만든다 (기획서 20.4 "초안 + 확인").
//!
//! 정해진 규칙(어떤 파일이 있으면 어떤 언어)으로 네트워크 허용 목록만 채우고,
//! 실행 환경 설계도(.orchestration/environment/Dockerfile)의 FROM에 쓸 기반 이미지를 안내한다.
//! 빌드·테스트 명령은 묻지 않는다 (기획서 20.5: 완료는 계획의 완료 조건과 리뷰 에이전트가 판단).
//! 채운 항목은 모두 `meta.unconfirmed`에 넣어 사용자가 확인하게 한다.

use std::fs;
use std::path::Path;

use serde::Serialize;

use super::project::{Environment, ProjectSettings};

/// 감지 결과의 근거를 화면에 보여주기 위한 설명
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Detection {
    pub settings: ProjectSettings,
    pub notes: Vec<String>,
    /// 감지한 언어 (못 찾으면 None)
    pub stack: Option<String>,
    /// .git·.orchestration 말고는 아무 파일도 없는 새 폴더
    pub empty: bool,
}

/// (표시 이름, Dockerfile FROM에 권하는 기반 이미지, 네트워크 허용 목록)
type Suggestion = (&'static str, &'static str, &'static [&'static str]);

fn suggest(names: &[String]) -> Option<Suggestion> {
    let has = |name: &str| names.iter().any(|n| n.eq_ignore_ascii_case(name));
    let has_ext = |ext: &str| names.iter().any(|n| n.to_ascii_lowercase().ends_with(ext));
    if has("package.json") {
        let registry: &[&str] = if has("yarn.lock") { &["registry.yarnpkg.com"] } else { &["registry.npmjs.org"] };
        Some(("Node.js", "node:22", registry))
    } else if has("Cargo.toml") {
        Some(("Rust", "rust:1", &["index.crates.io", "static.crates.io"]))
    } else if has("pyproject.toml") || has("requirements.txt") || has("setup.py") {
        Some(("Python", "python:3.12", &["pypi.org", "files.pythonhosted.org"]))
    } else if has("go.mod") {
        Some(("Go", "golang:1.23", &["proxy.golang.org", "sum.golang.org"]))
    } else if has_ext(".sln") || has_ext(".csproj") || has_ext(".fsproj") {
        Some((".NET", "mcr.microsoft.com/dotnet/sdk:9.0", &["api.nuget.org"]))
    } else if has("build.gradle") || has("build.gradle.kts") || has("gradlew") {
        Some(("Java (Gradle)", "eclipse-temurin:21-jdk", &["services.gradle.org", "plugins.gradle.org", "repo.maven.apache.org"]))
    } else if has("pom.xml") {
        Some(("Java (Maven)", "maven:3-eclipse-temurin-21", &["repo.maven.apache.org"]))
    } else {
        None
    }
}

/// 언어를 알아보지 못했거나 빈 폴더일 때 쓰는 기반 이미지 (git · python3 · gcc · node가 들어 있다)
const GENERAL_IMAGE: &str = "node:22";

/// 기본 실행 환경 설계도의 FROM에 쓸 이미지: 감지한 언어의 이미지, 못 알아보면 범용 이미지
pub fn base_image(project_dir: &Path) -> &'static str {
    suggest(&top_level_names(project_dir)).map(|(_, image, _)| image).unwrap_or(GENERAL_IMAGE)
}

pub fn detect(project_dir: &Path) -> Detection {
    let mut s = ProjectSettings::default();
    let mut notes = Vec::new();
    let mut unconfirmed = vec!["project.name".to_string()];

    s.project.name = project_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "project".into());

    let names = top_level_names(project_dir);
    let empty = names.iter().all(|n| n == ".git" || n == ".orchestration");

    let stack = match suggest(&names) {
        Some((label, image, network)) => {
            // 컨테이너 이미지는 Dockerfile로만 정한다 (environment.image 칸은 쓰지 않음)
            s.environment = Environment { network: network.iter().map(|h| h.to_string()).collect(), ..Environment::default() };
            unconfirmed.push("environment.network".into());
            notes.push(format!(
                "{label} 프로젝트로 보입니다. 실행 환경 설계도(.orchestration/environment/Dockerfile)가 없으면 팀을 처음 시작할 때 {image} 기반으로 만들어 드립니다"
            ));
            Some(label.to_string())
        }
        None if empty => {
            notes.push(format!("빈 폴더입니다. 팀을 처음 시작할 때 범용 실행 환경({GENERAL_IMAGE} 기반)을 만들어 드립니다. 다른 언어 도구가 필요하면 .orchestration/environment/Dockerfile을 고치세요"));
            None
        }
        None => {
            notes.push(format!("언어를 알아볼 파일을 찾지 못했습니다. 팀을 처음 시작할 때 범용 실행 환경({GENERAL_IMAGE} 기반)을 만들어 드립니다. 필요한 도구가 있으면 .orchestration/environment/Dockerfile을 고치세요"));
            None
        }
    };

    s.meta.unconfirmed = unconfirmed;
    s.normalize();
    Detection { settings: s, notes, stack, empty }
}

fn top_level_names(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for name in files {
            fs::write(d.path().join(name), "").unwrap();
        }
        d
    }

    #[test]
    fn suggests_environment_by_language() {
        let cases = [
            ("package.json", "node:22"),
            ("Cargo.toml", "rust:1"),
            ("requirements.txt", "python:3.12"),
            ("go.mod", "golang:1.23"),
            ("App.sln", "mcr.microsoft.com/dotnet/sdk:9.0"),
            ("build.gradle.kts", "eclipse-temurin:21-jdk"),
            ("pom.xml", "maven:3-eclipse-temurin-21"),
        ];
        for (file, image) in cases {
            let r = detect(dir_with(&[file]).path());
            assert!(r.settings.environment.image.is_empty(), "{file}: 이미지 칸은 채우지 않는다");
            assert!(r.notes[0].contains(&format!("{image} 기반")), "{file}: {:?}", r.notes);
            assert_eq!(base_image(dir_with(&[file]).path()), image);
            assert!(!r.settings.environment.network.is_empty());
            assert!(!r.empty);
        }
    }

    #[test]
    fn yarn_uses_yarn_registry() {
        let r = detect(dir_with(&["package.json", "yarn.lock"]).path());
        assert_eq!(r.settings.environment.network, vec!["registry.yarnpkg.com".to_string()]);
    }

    #[test]
    fn empty_folder_leaves_environment_blank() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join(".git")).unwrap();
        let r = detect(d.path());
        assert!(r.empty);
        assert!(r.stack.is_none());
        assert!(r.settings.environment.image.is_empty());
        assert_eq!(r.settings.team, Default::default());
        assert!(r.settings.policy.protected.iter().any(|p| p == ".orchestration/**"));
        assert!(r.notes[0].contains("빈 폴더"));
    }

    #[test]
    fn unknown_non_empty_folder() {
        let r = detect(dir_with(&["README.md"]).path());
        assert!(!r.empty);
        assert!(r.notes[0].contains("찾지 못했습니다"));
    }
}
