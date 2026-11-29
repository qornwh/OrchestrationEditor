// 사용법 화면: 앱 안에서 바로 읽는 설명서.
// 왼쪽은 목차, 오른쪽은 본문. 위의 찾기 칸에 적으면 그 말이 들어 있는 항목만 남는다.
// 본문은 아래 SECTIONS 한 곳에만 적는다 (화면을 바꾸면 여기도 같이 고친다).
import { $, el } from "./dom";
import { show, type ViewName } from "./state";
import { isRemote } from "./transport";
import { openWizard } from "./wizard";

/** 본문 한 덩어리: 문단, 순서 있는 단계, 목록, 표(왼쪽 칸·오른쪽 칸), 눈에 띄는 안내 */
type Block =
  | { p: string }
  | { steps: string[] }
  | { list: string[] }
  | { table: [string, string][]; head?: [string, string] }
  | { note: string };

/** 화면으로 가는 버튼(view)이거나 다른 일을 하는 버튼(run) */
interface Action {
  label: string;
  view?: ViewName;
  run?: () => void;
}

interface Section {
  id: string;
  title: string;
  blocks: Block[];
  actions?: Action[];
}

/** 폰에서는 실행·현황만 열 수 있다. 그 밖의 화면으로 가는 버튼은 폰에서 감춘다 */
const onPhone = (a: Action) => a.view === "run" || a.view === "home";

const SECTIONS: Section[] = [
  {
    id: "overview",
    title: "한눈에 보기",
    blocks: [
      { p: "OrchestrationEditor는 목표를 한 번 적어 주면 AI 팀(리더 · 작업자 · 리뷰)이 스스로 일을 나눠 개발하는 앱입니다. 팀은 Docker 컨테이너 안의 프로젝트 사본에서만 일하고, 사람이 확인하고 고른 파일만 실제 프로젝트 폴더에 들어갑니다." },
      {
        steps: [
          "왼쪽 + 로 프로젝트 폴더를 엽니다.",
          "실행 탭에 만들 것을 적고 `팀에게 맡기기`를 누릅니다.",
          "팀이 일하는 것을 지켜보거나 자리를 비웁니다. 리더가 물으면 답합니다.",
          "팀이 멈추면 바뀐 파일을 확인하고 반영합니다.",
          "`이 PC에서 빌드·테스트`로 결과물이 실제로 만들어지는지 확인합니다.",
        ],
      },
    ],
    actions: [{ label: "실행 탭으로", view: "run" }, { label: "현황 보기", view: "home" }],
  },
  {
    id: "setup",
    title: "처음 준비",
    blocks: [
      { p: "Docker Desktop, Claude 토큰, 프로젝트 폴더 세 가지를 준비합니다. 지금 무엇이 준비됐는지는 현황 화면 맨 위에 나오고, 빠진 것 옆의 버튼을 누르면 바로 그 단계가 열립니다." },
      {
        table: [
          ["Docker Desktop", "설치해 두면 됩니다. 꺼져 있으면 팀을 시작할 때 앱이 켜고 기다립니다."],
          ["Claude 토큰", "터미널에서 `claude setup-token`을 실행하고 브라우저에서 승인한 뒤 나온 값을 붙여 넣습니다. 현황의 `토큰 넣기`를 누르거나, 토큰 없이 `팀에게 맡기기`를 누르면 붙여 넣는 칸이 바로 뜹니다. 바꿀 때는 앱 설정 → 공급자 토큰에서 합니다."],
          ["프로젝트 폴더", "왼쪽 + 로 엽니다. 폴더를 훑어 설정 초안을 만들어 줍니다. 고칠 것이 없으면 저장하지 않고 바로 실행 탭에서 맡겨도 됩니다. 그때 초안대로 저장합니다. 빈 폴더도 됩니다."],
          ["실행 환경", "팀이 일하는 컨테이너 이미지입니다. 따로 만들 필요 없이, 처음 시작할 때 프로젝트 언어(Node.js · Rust · Python · Go · .NET · Java)에 맞는 기본 설계도를 `.orchestration/environment/Dockerfile`에 만들어 빌드합니다. 다른 도구가 필요하면 그 파일을 고치세요."],
        ],
      },
      { note: "처음 팀을 돌릴 때는 실행 환경 이미지를 만드느라 5~10분 걸립니다. 한 번 만들면 스냅샷으로 저장해 다음부터는 바로 시작합니다." },
    ],
    actions: [{ label: "시작 마법사 다시 열기", run: openWizard }, { label: "앱 설정 열기", view: "app" }],
  },
  {
    id: "goal",
    title: "AI 팀에게 개발 맡기기",
    blocks: [
      { p: "실행 탭의 목표 칸에 만들 것을 한 번에 적습니다. 팀은 중간에 되묻지 않고 끝까지 가려고 하므로, 처음에 구체적으로 적을수록 결과가 좋습니다." },
      {
        list: [
          "무엇을 만들지: 기능과 화면, 동작을 적습니다.",
          "지켜야 할 것: 지원할 환경(예: Windows 11), 쓰면 안 되는 것, 건드리면 안 되는 폴더.",
          "언제 끝난 것인지: \"빌드와 테스트가 통과해야 해\"처럼 확인할 수 있는 기준.",
          "참고 자료: 화면 캡처나 문서는 `파일 붙이기`, 붙여넣기(`Ctrl`+`V`), 끌어다 놓기로 붙입니다.",
        ],
      },
      { p: "목표 칸 아래의 `예시로 채우기`를 누르면 틀이 채워집니다. 대괄호 부분만 바꿔 쓰면 됩니다." },
      { note: "프로젝트마다 늘 지켜야 하는 규칙(코딩 규칙, 빌드 방법, 금지 사항)은 매번 적지 말고 지식 탭에 문서로 두세요. 팀이 시작할 때 받습니다." },
    ],
    actions: [{ label: "목표 적으러 가기", view: "run" }, { label: "지식 탭 열기", view: "knowledge" }],
  },
  {
    id: "running",
    title: "팀이 일하는 동안",
    blocks: [
      {
        table: [
          ["대화", "누가 누구에게 무엇을 말했는지 순서대로 보입니다. 지시 · 보고 · 질문 · 최종 확인이 표시됩니다."],
          ["팀원 카드", "지금 일하는 사람, 맡은 일, 이번 턴에 걸린 시간, 방금 실행한 명령이 보입니다. 카드를 누르면 그 팀원의 실시간 기록이 열립니다."],
          ["흐름", "라운드별로 리더의 결정과 팀원이 한 일을 그림으로 보여 줍니다. 칸을 누르면 대화의 그 자리로 갑니다."],
          ["프로젝트 목록의 점", "왼쪽 프로젝트 이름 앞의 점으로 다른 프로젝트의 팀 상태를 압니다. 깜빡이는 초록 점은 일하는 중, 노란 점은 답을 기다림, 빨간 점은 오류로 멈춤, 빈 고리는 결과 확인 대기입니다. 점에 마우스를 올리면 글로도 나옵니다."],
          ["한마디 하기", "아래 입력 칸에 적어 보내면 리더가 다음 차례에 받습니다. 방향을 바꾸거나 빠진 조건을 알려 줄 때 씁니다."],
          ["리더의 질문", "입력 칸이 강조되고 팀이 답을 기다립니다. 답을 보내면 이어서 진행합니다."],
          ["외부 도구 연결 요청", "팀이 외부 도구(MCP)가 필요하다고 판단하면 허용할지 묻습니다. 필요한 토큰 값만 넣고 허용하거나 거절합니다."],
          ["중지", "오른쪽 위 `중지`를 누르면 바로 멈추고, 그때까지 합친 결과를 확인하는 단계로 갑니다."],
        ],
      },
      { p: "앱을 닫으면 팀도 멈춥니다. 다시 켜서 `이어서 하기`를 누르면 같은 팀원과 대화, 작업본으로 멈춘 곳부터 이어 갑니다." },
    ],
  },
  {
    id: "review",
    title: "결과 확인과 반영",
    blocks: [
      { p: "팀이 멈추면 실행 탭 맨 위에 결과가 나옵니다. 팀 작업본과 지금 프로젝트의 차이를 파일별로 보여 줍니다." },
      {
        steps: [
          "파일마다 `변경 보기`로 무엇이 바뀌었는지 확인합니다.",
          "반영하지 않을 파일은 체크를 풉니다.",
          "`고른 파일 반영`을 누르면 그 파일만 프로젝트 폴더에 들어갑니다. 같은 경로의 기존 파일은 덮어씁니다.",
        ],
      },
      {
        list: [
          "덜 끝났으면 입력 칸에 전할 말을 적고 `이어서 하기`를 누릅니다. 반영한 뒤에도 이어서 할 수 있습니다.",
          "결과가 마음에 들지 않으면 `반영하지 않고 처음으로`를 누릅니다. 프로젝트 폴더는 그대로입니다.",
          "보호 경로(`.git`, `.orchestration` 그리고 프로젝트 설정에 적은 경로)는 팀이 고쳐도 반영되지 않습니다.",
          "프로젝트 설정의 `자동으로 반영`을 켜면 리뷰 담당의 최종 확인을 통과한 결과는 누르지 않아도 반영됩니다.",
          "지난 실행은 실행 탭 아래 `지난 실행`이나 현황의 `최근 실행`에서 언제든 다시 볼 수 있습니다. 읽기 전용으로 열리고, `지금 실행으로 돌아가기`로 닫습니다.",
        ],
      },
    ],
    actions: [{ label: "프로젝트 설정 열기", view: "project" }],
  },
  {
    id: "build",
    title: "빌드와 결과물",
    blocks: [
      { p: "리더는 빌드 방법 문서(BUILD.md)와 빌드 명령, 테스트 명령, 결과물 경로를 적어야만 일을 끝낼 수 있습니다. 결과 칸의 `빌드와 결과물`에서 볼 수 있고, 현황 화면에도 프로젝트마다 나옵니다." },
      {
        list: [
          "`이 PC에서 빌드·테스트`: 팀이 적은 명령을 이 PC의 프로젝트 폴더에서 실제로 돌려 결과물이 만들어지는지 확인합니다. 팀은 리눅스 컨테이너 안에서만 확인했기 때문에 Windows 프로그램이면 이 단계가 중요합니다.",
          "실패하면 현황의 프로젝트 카드에서 `실패 출력 보기`로 무엇이 틀렸는지 바로 볼 수 있습니다. 실행 탭에서 `이어서 하기`를 누르면 그 출력이 리더에게 전해져 팀이 고칩니다.",
          "반영하지 않은 변경은 이 PC의 폴더에 없습니다. 먼저 반영한 뒤에 돌리세요.",
          "`폴더에서 보기`로 결과물이 있는 폴더를 탐색기에서 엽니다.",
        ],
      },
      { note: "프로젝트 설정에서 `자동으로 반영`과 `이 PC에서 빌드·테스트까지 돌려 확인`을 함께 켜 두면, 목표를 한 번 적는 것만으로 반영과 PC 빌드 확인까지 이어집니다." },
    ],
    actions: [{ label: "현황에서 빌드 상태 보기", view: "home" }],
  },
  {
    id: "usage",
    title: "사용량 보기",
    blocks: [
      {
        table: [
          ["왼쪽 아래", "오늘 쓴 토큰과 지금 도는 팀 수가 항상 보입니다. 누르면 현황으로 갑니다."],
          ["현황", "지금 도는 팀 · 오늘 · 최근 7일 · 전체 사용량과 프로젝트별 사용량을 봅니다. 아래 막대는 최근 7일을 날짜별로 나눈 것이고, 막대에 마우스를 올리면 그날의 토큰 · 비용 · 실행 수가 나옵니다. 팀이 일하는 동안 저절로 바뀝니다."],
          ["실행 탭", "팀 전체, 팀원 카드, 말풍선마다 토큰이 붙습니다. 숫자에 마우스를 올리면 입력 · 캐시 · 출력 내역이 나옵니다."],
          ["지난 실행", "실행마다 쓴 토큰과 환산 비용이 목록에 남습니다."],
        ],
      },
      { p: "비용은 API 요금으로 환산한 값입니다. 구독 계정(Pro · Max)으로 토큰을 받았다면 실제로 청구되는 금액이 아닙니다." },
      { note: "사용량 한도에 걸리면 팀이 멈추고 한도가 풀리는 시각을 이 PC 시각으로 알려 줍니다. 풀린 뒤 `이어서 하기`를 누르면 멈춘 곳부터 이어 갑니다. 덜 쓰려면 프로젝트 설정에서 팀 모델을 낮추거나 작업 강도를 내리세요." },
    ],
    actions: [{ label: "현황 보기", view: "home" }],
  },
  {
    id: "knowledge",
    title: "지식과 프로젝트 메모리",
    blocks: [
      {
        table: [
          ["지식 문서", "코딩 규칙, 작업 절차, 참고 자료를 문서로 둡니다. md · txt · pdf · docx 파일을 끌어다 놓으면 문서로 가져옵니다."],
          ["항상 전달", "모든 턴에 붙는 문서입니다. 위쪽 막대가 전달량을 보여 주니 짧게 유지하세요."],
          ["절차 · 참고", "필요할 때만 팀원이 찾아 읽습니다. 긴 자료는 여기에 둡니다."],
          ["프로젝트 메모리", "팀이 알아낸 사실(코드 구조, 테스트 돌리는 법)을 노트로 쌓습니다. 다음 실행의 팀이 먼저 읽고 시작합니다."],
        ],
      },
    ],
    actions: [{ label: "지식 탭 열기", view: "knowledge" }],
  },
  {
    id: "mobile",
    title: "폰으로 보기 (모바일 접속)",
    blocks: [
      { p: "자리를 비운 동안 폰 브라우저로 팀 대화와 진행 상황을 보고, 리더의 질문에 답하거나 중지 · 이어서 하기를 누를 수 있습니다. 현황(프로젝트별 팀 상태, 사용량, 빌드 결과)과 이 사용법도 폰에서 열립니다." },
      {
        steps: [
          "PC와 폰에 Tailscale을 설치하고 같은 계정으로 로그인합니다.",
          "앱 설정 → 모바일 접속에서 `켜기`를 누릅니다.",
          "`폰 등록용 QR 코드 만들기`를 누르고 폰으로 찍습니다.",
        ],
      },
      { p: "새 목표, 결과 반영, 토큰 입력과 설정은 PC에서만 합니다. PC와 이 앱이 켜져 있어야 폰에서 열립니다." },
    ],
    actions: [{ label: "앱 설정 열기", view: "app" }],
  },
  {
    id: "keys",
    title: "단축키",
    blocks: [
      {
        head: ["키", "하는 일"],
        table: [
          ["`F1`", "사용법 열기"],
          ["`Ctrl`+`Enter`", "목표 칸에서 팀에게 맡기기"],
          ["`Enter`", "대화 입력 칸에서 보내기"],
          ["`Shift`+`Enter`", "대화 입력 칸에서 줄 바꾸기"],
          ["`Ctrl`+`V`", "실행 탭 어디서든 화면 캡처 · 복사한 파일 붙이기"],
          ["`Ctrl`+`S`", "프로젝트 설정 저장"],
        ],
      },
    ],
  },
  {
    id: "trouble",
    title: "문제가 생겼을 때",
    blocks: [
      {
        table: [
          ["Docker 연결 안 됨", "Docker Desktop이 설치되어 있는지 확인하고, 왼쪽 아래 ↻ 를 누릅니다. 팀을 시작하면 앱이 켜고 기다리지만 처음 켜질 때는 1~2분 걸립니다."],
          ["토큰 오류로 시작하지 못함", "토큰이 만료됐을 수 있습니다. `claude setup-token`으로 새로 받아 앱 설정에서 다시 저장하세요."],
          ["사용량 한도로 멈춤", "결과 칸에 풀리는 시각이 나옵니다. 그 뒤에 `이어서 하기`를 누르세요. 중간에 끊긴 팀원의 파일은 덜 된 코드일 수 있습니다."],
          ["실행 환경을 준비하지 못했다고 나옴", "기본 설계도로 빌드가 안 되는 프로젝트입니다. 작업 컨테이너 탭의 진행 기록에서 실패한 줄을 보고 `.orchestration/environment/Dockerfile`을 고친 뒤 다시 맡기세요. 실행 사용자는 UID 1000이어야 하고 Claude Code CLI가 들어 있어야 합니다."],
          ["환경 준비가 오래 걸림", "처음 한 번은 이미지를 빌드합니다. 실행 탭의 준비 줄에 지금 빌드 중인 단계가 나오고, 팀원 칸의 실행 환경 카드를 누르면 전체 기록을 볼 수 있습니다. 다른 PC로 옮길 때는 스냅샷을 내보내 불러오면 다시 빌드하지 않습니다."],
          ["고친 파일이 반영 목록에 없음", "보호 경로에 있는 파일입니다. 프로젝트 설정의 보호 경로를 확인하세요."],
          ["PC에서 빌드가 실패함", "팀은 컨테이너에서만 확인했습니다. `이어서 하기`를 누르면 실패 출력이 리더에게 전해집니다."],
          ["시작할 수 없다고 나옴", "실행 전 점검 탭에서 막힌 항목과 고치러 가는 버튼을 볼 수 있습니다."],
          ["앱이 이미 켜져 있다고 나옴", "같은 데이터를 두 창이 쓰지 못하게 창을 하나만 띄웁니다. 작업 표시줄에서 이미 켜진 창을 찾으세요."],
        ],
      },
    ],
    actions: [{ label: "실행 전 점검", view: "preflight" }, { label: "작업 컨테이너", view: "containers" }],
  },
  {
    id: "privacy",
    title: "내 데이터는 어디에 있나",
    blocks: [
      {
        list: [
          "토큰은 이 PC의 앱 데이터 폴더에만 평문 파일로 저장됩니다. 프로젝트 폴더, 컨테이너 볼륨, 이미지에는 들어가지 않고 명령을 실행할 때만 컨테이너에 넣습니다.",
          "실행 기록(대화, 팀원 기록, 사용량)과 팀 작업본도 이 PC의 앱 데이터 폴더에 있습니다.",
          "팀이 읽는 코드와 대화는 컨테이너 안의 Claude Code를 통해 Anthropic으로 전송됩니다. 이 부분은 사용 중인 Claude 계정의 약관을 따릅니다.",
          "컨테이너는 이 PC의 폴더와 Docker 소켓에 닿지 못합니다. 인터넷에는 나갈 수 있고, 프로젝트 설정의 네트워크 허용 목록은 아직 접속을 막지 않습니다.",
          "모바일 접속은 켰을 때만 동작하고, QR 코드로 등록한 기기만 볼 수 있습니다.",
        ],
      },
    ],
  },
];

// ---- 그리기 ----

/** `글자`를 눈에 띄는 글자로 바꾼다 (명령은 고정폭, 버튼·키 이름은 kbd 모양) */
function rich(text: string): (Node | string)[] {
  return text.split(/(`[^`]+`)/).map((part) => {
    if (!part.startsWith("`")) return part;
    const inner = part.slice(1, -1);
    // 영문 명령·경로는 고정폭, 그 밖(버튼 이름·키)은 키 모양
    return /^[\x20-\x7e]+$/.test(inner) && inner.length > 6 ? el("code", {}, inner) : el("kbd", {}, inner);
  });
}

function block(b: Block): HTMLElement {
  if ("p" in b) return el("p", {}, ...rich(b.p));
  if ("note" in b) return el("p", { className: "help-note" }, ...rich(b.note));
  if ("steps" in b) return el("ol", { className: "help-steps" }, ...b.steps.map((s) => el("li", {}, ...rich(s))));
  if ("list" in b) return el("ul", { className: "help-list" }, ...b.list.map((s) => el("li", {}, ...rich(s))));
  return el(
    "dl",
    { className: "help-table" },
    ...(b.head ? [el("dt", { className: "muted small" }, b.head[0]), el("dd", { className: "muted small" }, b.head[1])] : []),
    ...b.table.flatMap(([k, v]) => [el("dt", {}, ...rich(k)), el("dd", {}, ...rich(v))]),
  );
}

function blockText(b: Block): string {
  if ("p" in b) return b.p;
  if ("note" in b) return b.note;
  if ("steps" in b) return b.steps.join(" ");
  if ("list" in b) return b.list.join(" ");
  return b.table.flat().join(" ");
}

let drawn = false;

function draw() {
  if (drawn) return;
  drawn = true;
  $("help-toc").replaceChildren(
    ...SECTIONS.map((s) => {
      const a = el("button", { type: "button", className: "help-toc-item", textContent: s.title, dataset: { target: s.id } });
      a.addEventListener("click", () => document.getElementById(`help-${s.id}`)?.scrollIntoView({ behavior: "smooth", block: "start" }));
      return a;
    }),
  );
  $("help-body").replaceChildren(
    ...SECTIONS.map((s) => {
      const actions = (s.actions ?? []).filter((a) => !isRemote || onPhone(a)).map((a) => {
        const b = el("button", { type: "button", textContent: a.label });
        b.addEventListener("click", () => (a.view ? show(a.view) : a.run?.()));
        return b;
      });
      const sec = el("section", { id: `help-${s.id}`, className: "panel help-sec" }, el("h2", {}, s.title), ...s.blocks.map(block), actions.length ? el("div", { className: "help-actions" }, ...actions) : null);
      sec.dataset.text = `${s.title} ${s.blocks.map(blockText).join(" ")}`.toLowerCase();
      return sec;
    }),
    el("p", { id: "help-none", className: "muted", hidden: true }, "찾는 말이 들어 있는 항목이 없습니다."),
  );
}

/** 찾기: 적은 말(띄어 쓰면 모두)이 들어 있는 항목만 남긴다 */
function filter() {
  const words = $<HTMLInputElement>("help-search").value.toLowerCase().split(/\s+/).filter(Boolean);
  let shown = 0;
  document.querySelectorAll<HTMLElement>(".help-sec").forEach((sec) => {
    const hit = words.every((w) => sec.dataset.text!.includes(w));
    sec.hidden = !hit;
    if (hit) shown++;
    const toc = document.querySelector<HTMLElement>(`.help-toc-item[data-target="${sec.id.slice(5)}"]`);
    if (toc) toc.hidden = !hit;
  });
  $("help-none").hidden = shown > 0;
}

export function renderHelp() {
  draw();
  filter();
}

export function initHelp() {
  $("help-search").addEventListener("input", filter);
  // F1: 어느 화면에서든 사용법을 연다
  document.addEventListener("keydown", (e) => {
    if (e.key !== "F1") return;
    e.preventDefault();
    show("help");
    $("help-search").focus();
  });
}
