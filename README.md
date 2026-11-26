<div align="center">

<img src="src-tauri/icons/128x128@2x.png" width="96" alt="" />

# OrchestrationEditor

**목표 한 줄을 주면, AI 팀이 격리된 컨테이너 안에서 일을 나눠 진행하고<br/>당신이 확인한 파일만 프로젝트에 반영하는 Windows 데스크톱 앱**

Tauri 2 · Rust · TypeScript · Docker · Claude Code

</div>

---

![팀이 일하는 화면: 왼쪽은 팀 대화, 오른쪽은 팀원 목록](assets/screenshots/team-run.png)

## 왜 만들었나

AI 코딩 도구에 큰 일을 맡기면 세 가지가 불안합니다.

- **내 폴더를 바로 고친다.** 중간에 망가지면 되돌리기 어렵습니다.
- **혼자서 오래 붙잡고 있다.** 맥락이 길어질수록 앞에서 한 일을 잊습니다.
- **"다 됐습니다"를 믿기 어렵다.** 스스로 확인하고 스스로 통과시킵니다.

OrchestrationEditor는 이 셋을 이렇게 다룹니다.

| 문제 | 이 앱에서는 |
|---|---|
| 내 폴더를 바로 고친다 | 모든 작업은 Docker 컨테이너 안의 **사본**에서 합니다. 바뀐 파일을 diff로 보고 **고른 것만** 반영합니다 |
| 혼자 오래 붙잡고 있다 | **리더**가 일을 쪼개 **작업자** 여러 명에게 맡기고, 결과를 보며 다음 일을 정합니다 |
| "다 됐다"를 믿기 어렵다 | 끝내기 전에 읽기 전용 **리뷰 담당**이 직접 빌드·테스트해서 통과/실패를 판정합니다 |

## 주요 기능

- **자율 팀 실행**
  - 리더 · 작업자 · 리뷰, 세 자리로 고정된 팀입니다. 작업자는 리더가 "로더 담당", "샘플 담당"처럼 이름을 붙여 필요한 만큼 투입합니다.
  - 팀원끼리 메시지를 주고받고, 리더는 라운드마다 보고를 보고 다음 지시를 내립니다.
  - 진행 중에도 팀에 한마디 할 수 있고, 리더가 사람에게 물어야 할 때는 답을 기다립니다.
- **작업 흐름 그래프**: 라운드별로 누가 무엇을 했는지, 누가 누구에게 메시지를 보냈는지 그려 줍니다.
- **결과 확인 후 반영**: 팀이 바꾼 파일 목록과 diff를 보고 고른 파일만 프로젝트에 씁니다. 보호 경로(`.git/**`, `.orchestration/**` 등)는 팀이 건드려도 반영되지 않습니다.
- **이어서 하기**
  - 사용량 한도, 시간 초과, 중지로 멈춰도 팀원의 대화 세션과 작업본이 남아 있어 그 자리에서 이어 갑니다.
  - 지난 실행 기록도 다시 볼 수 있습니다.
- **팀 모델 선택**: 팀 전체에 쓸 Claude 모델(Opus · Sonnet · Haiku)을 하나 고르고, 필요하면 자리별로 다르게 지정합니다.
- **지식 문서**
  - 코딩 규칙, 작업 절차, 참고 자료를 문서로 두면 자리에 맞게 에이전트에게 전달됩니다.
  - PDF · Word · txt · md를 끌어다 놓으면 문서로 가져옵니다.
- **프로젝트 메모리**
  - 팀원이 알아낸 사실(코드 구조, 테스트 돌리는 법 등)을 프로젝트별 노트에 쌓습니다.
  - 기준 빌드 같은 비싼 산출물은 공유 폴더에 한 번만 만듭니다.
  - 다음 실행의 팀은 노트를 먼저 읽고 시작합니다.
- **재현 가능한 실행 환경**
  - 프로젝트의 Dockerfile로 이미지를 만들고, 스냅샷 파일로 저장합니다.
  - 다른 PC에서는 스냅샷만 불러오면 다시 빌드하지 않고 바로 씁니다.

![작업 흐름 그래프와 반영 결과](assets/screenshots/team-flow.png)

## 동작 방식

```text
            ┌───────────── 내 PC (Windows) ──────────────┐
  목표 ───▶ │ OrchestrationEditor                         │
            │   · 팀 루프 (라운드 진행, 우편함, 상태 저장) │
            │   · 팀 작업본 (프로젝트의 사본)             │
            │   · 결과 비교 → 사람이 고른 파일만 반영 ────┼──▶ 내 프로젝트 폴더
            └──────────────┬──────────────────────────────┘
                           │ Docker API (볼륨만 사용, 호스트 폴더 마운트 없음)
     ┌─────────────────────┼─────────────────────────┐
     ▼                     ▼                         ▼
 [리더 컨테이너]      [작업자 컨테이너 …]        [리뷰 컨테이너]
  읽기 전용 판단        코드 수정·빌드·테스트       읽기 전용 확인
     └─────────── /team (프로젝트 메모리: 노트 · 공유 산출물) ───────────┘
```

1. **라운드 시작**: 리더가 목표, 지금 팀, 새 소식(보고·메시지)을 받고 이번 라운드에 맡길 일을 JSON으로 답합니다.
2. **작업자 턴**: 맡은 작업자들이 동시에(기본 최대 3명) 각자의 컨테이너에서 일합니다. 턴이 끝나면 바뀐 파일을 팀 작업본에 합칩니다.
   - 같은 라운드에 두 명이 같은 파일을 고치면 충돌로 표시하고 리더에게 알립니다.
   - `Cargo.lock` 같은 잠금 파일은 충돌로 보지 않고 나중 것으로 덮어씁니다.
3. **판단**: 리더가 보고를 보고 다음 라운드를 정합니다. 목표를 이뤘다고 판단하면 리뷰 담당이 최종 확인합니다.
4. **결과 확인**: 리뷰가 통과하거나 라운드를 다 쓰면 멈추고, 바뀐 파일을 보여 줍니다. 반영은 사람이 합니다.

## 시작하기

### 필요한 것

| 항목 | 설명 |
|---|---|
| Windows 10/11 (x64) | 현재 Windows만 지원합니다 |
| [Docker Desktop](https://www.docker.com/products/docker-desktop/) | Linux 컨테이너 모드. 모든 작업이 컨테이너 안에서 돕니다 |
| Claude 계정 | Claude Code를 쓸 수 있는 구독 또는 계정. 토큰은 `claude setup-token`으로 받습니다 |

### 설치

- **Microsoft Store**: 준비 중입니다.
- **설치 파일**: [Releases](../../releases)에서 `OrchestrationEditor_<버전>_x64-setup.exe`(사용자 설치) 또는 `.msi`를 받아 실행합니다.

### 처음 실행

앱을 처음 열면 세 단계 안내가 나옵니다.

1. **Docker 확인**: Docker Desktop이 켜져 있는지 확인합니다. 꺼져 있으면 켠 뒤 "다시 확인"을 누르세요.
2. **Claude 연결**
   - 터미널에서 다음을 실행하고, 브라우저에서 승인한 뒤 나온 토큰(`sk-ant-oat01-…`)을 붙여 넣습니다.
     ```bash
     claude setup-token
     ```
   - 토큰은 이 PC에만 저장되고, 에이전트 명령을 실행하는 순간에만 컨테이너에 전달됩니다.
3. **프로젝트 열기**: 작업할 저장소 폴더를 고르면 폴더를 훑어 설정 초안을 만들어 줍니다.

### 프로젝트 준비: 실행 환경(Dockerfile)

팀은 프로젝트의 `.orchestration/environment/Dockerfile`로 만든 이미지 안에서 일합니다.

이 파일이 없으면 팀을 처음 시작할 때 앱이 프로젝트 언어(Node.js · Rust · Python · Go · .NET · Java, 못 알아보면 범용)에 맞는 기본 설계도를 만들어 줍니다. 저장한 적 없는 프로젝트 설정 초안도 그때 함께 저장합니다. 다른 도구가 필요하면 만들어진 파일을 고치거나, 아래 조건에 맞춰 직접 씁니다.

**필수 조건**
- 실행 사용자는 **UID 1000**이어야 합니다.
- `/workspace`와 `/home/agent`는 **UID 1000 소유**여야 합니다. 컨테이너는 모든 권한을 뺀 상태로 돌아서, 시작한 뒤에는 소유자를 바꿀 수 없습니다.
- 이미지 안에 **Claude Code CLI**가 있어야 합니다.

예시 (Rust 프로젝트):

```dockerfile
FROM node:22-slim AS node

FROM rust:1-bookworm

ARG CLAUDE_CODE_VERSION=2.1.319

RUN apt-get update \
 && apt-get install -y --no-install-recommends git ca-certificates curl ripgrep \
 && rm -rf /var/lib/apt/lists/*

# Node.js는 Claude Code CLI를 돌리는 데 씁니다. apt의 npm은 패키지 수백 개를 끌고 와 빌드가 매우 느려서, 공식 node 이미지에서 복사합니다
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules /usr/local/lib/node_modules
RUN ln -sf ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
 && ln -sf ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx

RUN rustup component add clippy rustfmt
RUN npm install -g @anthropic-ai/claude-code@${CLAUDE_CODE_VERSION} && npm cache clean --force

# 실행 사용자 UID 1000, /workspace와 /home/agent는 UID 1000 소유 (앱 규칙)
RUN groupadd --gid 1000 agent \
 && useradd --uid 1000 --gid 1000 --home-dir /home/agent --create-home --shell /bin/bash agent \
 && mkdir -p /workspace \
 && chown 1000:1000 /workspace /home/agent

ENV CARGO_HOME=/home/agent/.cargo \
    PATH=/usr/local/cargo/bin:/home/agent/.cargo/bin:$PATH \
    DISABLE_AUTOUPDATER=1 \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
```

**작업 컨테이너** 탭의 **환경 준비**를 누르면 이미지를 빌드하고 스냅샷을 저장합니다.
- 팀을 시작할 때 이미지가 없으면 자동으로 준비합니다.
- 이미지 태그는 환경 폴더 내용의 해시라서, Dockerfile이 같으면 어느 PC에서든 같은 이미지가 됩니다.

## 사용법

### 1. 팀에게 맡기기

**실행** 탭의 "무엇을 할까요?"에 목표를 적고 **팀에게 맡기기**를 누릅니다.

목표는 **작게, 확인할 수 있게** 적을수록 결과가 좋습니다.

| 좋은 예 | 나쁜 예 |
|---|---|
| "외부 함수 이름을 PLT/GOT와 import 테이블로 복원하고, corpus 스냅샷에 `puts(\"Hello, world\")`가 보이게. `cargo test`가 통과해야 끝" | "디컴파일러 전반 개선" |

끝나는 조건(테스트 통과, 특정 출력 등)을 적어 두면 리뷰 담당이 그 기준으로 판정합니다.

### 2. 지켜보기와 끼어들기

- **팀 대화**: 리더의 지시, 팀원의 보고, 팀원끼리의 메시지가 시간 순서로 보입니다.
- **팀원 카드**: 누르면 그 팀원이 실행한 명령과 도구 기록을 실시간으로 봅니다.
- **팀에 한마디**: 입력창에 적으면 리더가 다음 차례에 받습니다. 방향을 바꾸거나 정보를 줄 때 씁니다.
- **중지**: 일하던 팀원을 바로 멈추고, 그때까지 합친 결과를 확인하는 단계로 갑니다.

### 3. 결과 확인과 반영

팀이 멈추면 **팀이 바꾼 파일** 목록이 나옵니다.

- 파일마다 diff를 펼쳐 보고, 반영할 파일만 체크한 뒤 **고른 파일을 프로젝트에 반영**을 누릅니다.
- 반영한 뒤에도 **이어서 하기**로 같은 팀과 계속할 수 있습니다.
- **반영하지 않고 처음으로**를 누르면 결과를 버리고 새 목표를 받습니다. 지난 실행 기록에는 남습니다.

> 앱은 프로젝트 폴더에 git 커밋을 하지 않습니다. 반영된 변경을 커밋할지는 사람이 정합니다.

### 4. 멈췄을 때: 이어서 하기

| 멈춘 이유 | 하는 일 |
|---|---|
| 라운드를 다 씀 | 리더가 남은 일을 정리해 둡니다. **이어서 하기**를 누르면 그만큼 라운드를 더 돕니다 |
| 사용량 한도 | 한도가 풀리는 시각이 표시됩니다. 그 뒤에 **이어서 하기**를 누르세요. 끊긴 팀원이 고치던 파일은 중간 저장됩니다 |
| 최종 확인 실패 | 리뷰 보고를 보고 **이어서 하기**를 누르면 리더가 남은 일을 맡깁니다 |
| Docker 오류 | Docker Desktop이 재시작된 경우가 대부분입니다. 엔진이 다시 뜨면 **이어서 하기**를 누르세요 |

### 5. 프로젝트 설정

![프로젝트 설정의 팀 모델](assets/screenshots/project-settings.png)

설정은 프로젝트의 `.orchestration/project.toml`에 저장됩니다. 폼으로 고치거나 **원문 (TOML)** 탭에서 직접 고칠 수 있습니다.

| 항목 | 설명 |
|---|---|
| 실행 환경 | 네트워크 허용 목록, 메모리, CPU |
| 보호 경로 | 에이전트가 고쳐도 반영하지 않는 경로. `.orchestration/**`는 항상 포함됩니다 |
| 팀 모델 | 팀 전체 모델(기본 Opus)과 자리별 모델 |

**실행 전 점검** 탭은 저장된 설정으로 실행할 수 있는지(토큰, 모델 이름, 설정 값) 미리 확인합니다.

### 6. 지식 문서

**지식** 탭에서 에이전트에게 줄 문서를 관리합니다.

| 종류 | 언제 읽히나 | 예 |
|---|---|---|
| 항상 지킬 규칙 | 모든 세션 시작 때 | 코딩 규칙, 금지 사항 |
| 작업 절차 | 관련 작업을 할 때 | 배포 순서, 마이그레이션 방법 |
| 참고 자료 | 필요할 때 검색해서 | 명세서, 매뉴얼, PDF |

문서를 둘 위치도 고를 수 있습니다.
- **팀 문서**: 프로젝트의 `.orchestration/docs/`에 저장되어 git으로 공유됩니다.
- **개인 문서**: 이 PC에만 저장됩니다.

"받을 자리"로 리더 · 작업자 · 리뷰 중 누구에게 줄지 정할 수 있습니다.

### 7. 프로젝트 메모리

**지식** 탭 아래의 **프로젝트 메모리**에서 팀이 쌓은 노트를 보고 고칩니다.

- **노트**: 팀원이 알아낸 사실을 출처와 함께 덧붙이고, 리더가 라운드 사이에 정리합니다. 틀린 내용은 직접 고치면 다음 실행부터 반영됩니다.
- **공유 산출물** (`/team/cache`): 기준 빌드처럼 여러 팀원이 함께 쓰는 산출물입니다. 디스크를 많이 차지하면 **공유 산출물 비우기**로 지웁니다.

### 8. 앱 설정

| 항목 | 기본값 | 설명 |
|---|---|---|
| 동시 실행 수 | 3 | 한 라운드에 동시에 일하는 작업자 수 |
| 최대 반복 횟수 | 5 | 한 번 실행(또는 이어서 하기)에서 도는 라운드 수 |
| 목표당 예산 (분) | 60 | 팀원 한 턴의 시간 제한 (5~240분 사이로 적용) |
| 공급자 토큰 | — | Claude 토큰 저장·교체·삭제 |

## 데이터는 어디에 저장되나

| 내용 | 위치 |
|---|---|
| 프로젝트 설정 · 팀 문서 · 실행 환경 | 프로젝트 폴더의 `.orchestration/` |
| 토큰 | `%LOCALAPPDATA%\com.orchestrationeditor.app\credentials\` |
| 팀 작업본 · 실행 상태 · 지난 실행 | `%LOCALAPPDATA%\com.orchestrationeditor.app\runs\<프로젝트 키>\team\` |
| 프로젝트 메모리 노트 | `%LOCALAPPDATA%\com.orchestrationeditor.app\projects\<프로젝트 키>\memory\` |
| 환경 이미지 스냅샷 | `%LOCALAPPDATA%\com.orchestrationeditor.app\snapshots\` |
| 개인 문서 | `%LOCALAPPDATA%\com.orchestrationeditor.app\docs\` |
| 팀원 세션 · 작업 폴더 · 공유 산출물 | Docker 볼륨 (`oe-…-home`, `oe-…-workspace`, `oe-memory-…`) |

## 보안

- **컨테이너 권한**: 모든 권한(capability)을 빼고 `no-new-privileges`를 켜며, UID 1000으로 실행합니다. 메모리 · CPU · 프로세스 수를 제한합니다.
- **마운트하지 않는 것**: privileged, 호스트 폴더 마운트, Docker 소켓 마운트, host 네트워크는 설정 타입에서 아예 표현할 수 없습니다. 프로젝트 파일은 tar로 복사해 넣고 꺼냅니다.
- **토큰**
  - 컨테이너 생성 설정이나 볼륨에 넣지 않고, 명령을 실행하는 순간에만 환경변수로 주입합니다.
  - 출력과 노트에 토큰이 나타나면 가립니다.
- **이미지**: digest(`@sha256:`)로 고정하거나 앱이 Dockerfile로 빌드한 이미지만 씁니다.
- **반영 범위**: 팀은 사본만 고칩니다. 실제 프로젝트에는 사람이 고른 파일만 쓰고, 보호 경로는 반영하지 않습니다.

## 알려진 한계

- **에이전트**: 현재 Claude Code만 지원합니다.
- **실행 환경**: 컨테이너가 Linux라서 Windows 전용 빌드나 GUI는 팀이 직접 확인할 수 없습니다. 이런 결과는 반영한 뒤 사람이 확인하세요.
- **비용과 사용량**
  - 팀은 여러 에이전트를 돌리므로 혼자 쓸 때보다 사용량이 빨리 듭니다.
  - 작은 수정이라면 Claude에 직접 묻는 편이 빠르고 정확할 수 있습니다.
  - 이 앱은 오래 걸리고 나눌 수 있는 일, 격리와 승인 단계가 필요한 일에 맞습니다.

## 개발

필요한 것: Rust (MSVC 툴체인), Node.js 20+, Docker Desktop

```bash
npm install
```

```bash
npm run tauri dev
```

```bash
cd src-tauri && cargo test
```

Docker 엔진이 있을 때 통합 테스트:

```bash
cd src-tauri && OE_TEST_IMAGE=<UID 1000 폴더가 있는 이미지> cargo test -- --ignored
```

### 코드 구조

| 위치 | 내용 |
|---|---|
| `src/` | 화면 (TypeScript, 프레임워크 없음). `team.ts` 실행 탭, `flow.ts` 작업 흐름 그래프, `project.ts` 설정, `knowledge.ts` · `memory.ts` 지식과 메모리 |
| `src-tauri/src/team/` | 팀 루프(`runner.rs`), 리더·팀원 프롬프트와 응답 규약(`protocol.rs`), 상태 저장 |
| `src-tauri/src/docker/` | 컨테이너·볼륨·exec를 다루는 고정 함수와 안전 규칙. AI가 Docker 명령을 만들지 않습니다 |
| `src-tauri/src/run/` | Claude 실행, 작업본 동기화, 결과 비교·반영 |
| `src-tauri/src/settings/` | 프로젝트 설정(TOML), 자동 감지, 실행 전 점검 |
| `src-tauri/src/knowledge/` | 지식 문서 저장소와 파일 변환 |
| `src-tauri/src/credentials.rs` | 토큰 저장소 |

### 배포용 빌드 (Microsoft Store)

Store에는 설치 파일을 직접 올리지 않습니다. 설치 파일(EXE/MSI)을 따로 호스팅하고, 그 링크를 Store에 등록합니다. 이를 위해 WebView2를 오프라인 설치 방식으로 넣은 설치 파일을 만듭니다.

```bash
npm run tauri build -- --no-bundle
```

```bash
npm run tauri bundle -- --config src-tauri/tauri.microsoftstore.conf.json
```

결과물은 다음 위치에 생깁니다.
- `src-tauri/target/release/bundle/nsis/`
- `src-tauri/target/release/bundle/msi/`

Store에 등록하려면 다음이 필요합니다.
1. **코드 서명**: 설치 파일에 서명합니다(OV/EV 인증서 또는 Azure Artifact Signing). `tauri.conf.json`의 `bundle.windows`에 `certificateThumbprint` 또는 `signCommand`를 설정합니다.
2. **호스팅**: 서명한 설치 파일을 HTTPS 주소(예: GitHub Releases)에 올립니다.
3. **제품 등록**: Partner Center에서 **New Product → EXE or MSI app**으로 만들고 설치 파일 주소를 입력합니다.
4. **무인 설치 인자**: NSIS는 `/S`, MSI는 `/quiet`입니다.

## 라이선스

아직 정하지 않았습니다.
