# OrchestrationEditor

로컬 멀티에이전트 오케스트레이션 데스크톱 앱 (Windows 우선). 기획은 [docs/plan-v3.md](docs/plan-v3.md)를 보세요.

## 지금 들어 있는 것

| 영역 | 위치 | 내용 |
|---|---|---|
| Docker 관리 | `src-tauri/src/docker/` | 작업 컨테이너를 만들고, 명령을 실행하고, 정지·삭제·사용량 조회를 하는 고정 함수. AI가 Docker 명령을 만들지 않는다 |
| 토큰 저장소 | `src-tauri/src/credentials.rs` | 공급자 토큰을 `%LOCALAPPDATA%\com.orchestrationeditor.app\credentials\`에 평문 파일로 보관, exec 시점에만 주입, 출력에서 가림 |
| Tauri 명령 | `src-tauri/src/commands.rs` | 화면에서 부르는 명령 |
| 화면 | `index.html`, `src/` | Docker 상태, 작업 컨테이너 표, 명령 실행, 토큰 관리 |

### Docker 함수가 지키는 규칙

- 컨테이너·볼륨 이름은 작업 ID에서 기계적으로 만든다 (`oe-task-<id>`, `oe-<id>-workspace`, `oe-<id>-home`)
- 앱이 만든 리소스에는 `com.orchestrationeditor.*` 라벨을 붙이고, 목록·정리는 이 라벨만 대상으로 한다
- 이미지는 digest(`@sha256:`)로 고정해야 한다
- privileged, 호스트 경로 마운트, Docker 소켓 마운트, host 네트워크는 설정 타입에서 아예 표현할 수 없다
- 모든 권한(capability)을 빼고 `no-new-privileges`를 켜며, UID 1000으로 실행한다
- 메모리·CPU·프로세스 수 제한을 건다
- 토큰처럼 보이는 환경변수는 컨테이너 생성 설정에 넣을 수 없고, exec 시점에만 넣는다

### 이미지 요구 사항

작업 이미지에는 `/workspace`와 `/home/agent`가 **UID 1000 소유로** 있어야 한다. 컨테이너는 모든 권한을 뺀 상태로 돌기 때문에 시작 후에 소유자를 바꿀 수 없다. 조건이 맞지 않으면 컨테이너를 만들 때 "작업 환경 준비 실패" 오류가 난다.

## 개발

필요한 것: Rust (MSVC), Node.js, Docker Desktop 또는 Docker API 호환 런타임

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
cd src-tauri && OE_TEST_IMAGE=<UID 1000용 폴더가 있는 이미지> cargo test -- --ignored
```
