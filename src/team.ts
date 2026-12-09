// 실행 탭: 리더(고정)와 팀원이 스스로 대화하며 일하는 팀.
//
// 화면 구성
// - 목표 입력 → "팀에게 맡기기"
// - 왼쪽: 대화 기록. 말할 때마다 보낸 사람(색·이름·역할)과 받는 사람이 보인다. 팀원 보고에 붙은 명령·파일은 접어 둔다.
// - 오른쪽: 리더와 팀원 카드(지금 상태, 맡은 일). 카드를 누르면 그 에이전트의 실시간 기록이 아래에 열린다.
// - 끝나면: 팀 작업본과 프로젝트의 차이를 보여 주고, 고른 파일만 반영한다.
// - 지난 실행: 새로 시작하거나 처음으로 돌아갈 때 보관한 실행을 목록에서 골라 읽기 전용으로 다시 본다
//   (대화 기록, 팀원 카드와 팀원별 기록, 작업 흐름 그림). 앱을 다시 켜도 남는다.
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { revealItemInDir } from "@tauri-apps/plugin-opener";

import { api, errorText, type ChatMessage, type HistoryItem, type Member, type PendingSetup, type RunEvent, type TeamSeats, type TeamState, type Usage, SEATS } from "./api";
import { $, busy, el } from "./dom";
import { drawFlow } from "./flow";
import { revealPanel } from "./maximize";
import { current, state } from "./state";
import { ask, isRemote, notify, on } from "./transport";
import { openWizard } from "./wizard";

/** 리더 이름 (Rust team::protocol::LEADER와 같아야 한다). 리더는 항상 있는 고정 역할이다. */
const LEADER = "리더";
const USER = "나";
const SYSTEM = "앱";

let team: TeamState | null = null;
/** 지난 실행을 보는 중이면 그 기록 (읽기 전용). 보는 동안 화면은 이것을 그린다 */
let viewing: { id: string; started: number | null; state: TeamState } | null = null;
/** 지난 실행의 팀원별 기록 (누를 때 불러온다) */
const viewLogs = new Map<string, RunEvent[]>();
/** 지금 화면에 그릴 팀: 지난 실행을 보는 중이면 그것, 아니면 지금 팀 */
const shown = (): TeamState | null => viewing?.state ?? team;
let lastError: string | null = null;
/** 오른쪽에서 기록을 펼쳐 둔 에이전트 */
let focused: string | null = null;
const logs = new Map<string, RunEvent[]>();
let ticker: number | undefined;
/** 바로 전에 그린 단계 (실행 중 → 끝남으로 바뀌는 순간을 알아채려고) */
let lastPhase: TeamState["phase"] | null = null;

const projectPath = () => state.project?.path ?? null;

// ---- 좁은 화면(폰): 대화 · 팀원 · 흐름 탭 ----
// 넓은 창에서는 세 칸이 나란히 보이고 탭은 숨겨져 있다 (styles.css의 .pane-tabs)

type Pane = "chat" | "team" | "flow";
const narrow = () => window.matchMedia("(max-width: 760px)").matches;
/** 대화 칸을 떠날 때의 스크롤 자리 (숨긴 칸은 자리를 잃어서 돌아올 때 되돌린다). null이면 맨 아래 */
let chatTop: number | null = null;
/** 좁은 화면에서 펼쳐 둔 긴 말 (다시 그려도 펼친 채로 둔다) */
const opened = new Set<number>();

function showPane(pane: Pane) {
  const board = $("team-board");
  const box = $("team-timeline");
  const from = board.dataset.pane as Pane;
  if (from === pane) return;
  if (from === "chat") chatTop = box.scrollTop + box.clientHeight >= box.scrollHeight - 40 ? null : box.scrollTop;
  board.dataset.pane = pane;
  drawPaneTabs();
  if (pane === "chat") box.scrollTop = chatTop ?? box.scrollHeight;
  // 가려져 있는 동안에는 칸 너비를 잴 수 없었다. 보이게 됐으니 다시 그린다
  if (pane === "flow") redrawFlow();
}

function drawPaneTabs() {
  const now = $("team-board").dataset.pane;
  const t = shown();
  const working = t && !viewing ? t.members.filter((m) => m.status === "working").length + (t.leader_working ? 1 : 0) : 0;
  $("team-panes").querySelectorAll<HTMLButtonElement>("button").forEach((b) => {
    b.classList.toggle("active", b.dataset.pane === now);
    b.setAttribute("aria-selected", String(b.dataset.pane === now));
    // 팀원 탭에는 지금 일하는 사람 수를 붙여, 대화를 보는 중에도 팀이 도는지 알 수 있게 한다
    if (b.dataset.pane === "team") b.textContent = working ? `팀원 · ${working}명 일하는 중` : `팀원 ${t ? t.members.length + 1 : ""}`.trim();
  });
}

// ---- 첨부 파일 ----
// 목표와 대화에 이미지·파일을 붙인다: 버튼으로 고르기, 붙여넣기(화면 캡처), 창에 끌어다 놓기.
// 보낼 때 앱이 팀 공유 폴더(/team/inbox)에 넣고 메시지에 경로를 적어 준다.

/** 다음에 보낼 말에 붙일 파일 (PC 경로) */
let attached: string[] = [];
/** 이미지 미리보기 (파일 경로 → 화면에 그릴 주소). 붙인 것이 눈에 바로 보이게 한다 */
const previews = new Map<string, string>();
const IMAGE_EXT = /\.(png|jpe?g|gif|webp|bmp)$/i;

const fileName = (p: string) => p.split(/[\\/]/).pop() || p;

function drawAttached() {
  for (const id of ["team-files", "team-goal-files"]) {
    const box = document.getElementById(id);
    if (!box) continue;
    box.hidden = attached.length === 0;
    box.replaceChildren(
      ...attached.map((p) => {
        const x = el("button", { type: "button", className: "chip-x", textContent: "×", title: "빼기" });
        x.setAttribute("aria-label", `${fileName(p)} 빼기`);
        x.addEventListener("click", () => {
          attached = attached.filter((a) => a !== p);
          drawAttached();
        });
        const thumb = previews.get(p);
        return el("span", { className: `file-chip${thumb ? " with-thumb" : ""}`, title: p }, thumb ? el("img", { className: "chip-thumb", src: thumb, alt: "" }) : null, fileName(p), x);
      }),
    );
  }
}

function addFiles(paths: string[]) {
  for (const p of paths) {
    if (attached.includes(p)) continue;
    attached.push(p);
    // 고르거나 끌어다 놓은 이미지는 내용을 읽어 미리보기를 만든다 (붙여넣은 것은 이미 있다)
    if (IMAGE_EXT.test(p) && !previews.has(p)) {
      void api.teamPreview(p).then(
        (data) => {
          previews.set(p, URL.createObjectURL(new Blob([data])));
          drawAttached();
        },
        () => undefined,
      );
    }
  }
  drawAttached();
}

async function pickAttachments() {
  // 폰 브라우저에는 PC의 파일 고르기 창이 없다. 폰의 사진·파일을 골라 PC 앱으로 올린다
  if (isRemote) {
    const input = el("input", { type: "file", multiple: true });
    input.addEventListener("change", () => void saveAndAttach([...(input.files ?? [])]));
    input.click();
    return;
  }
  const picked = await open({ multiple: true, title: "팀에 보여 줄 이미지·파일" });
  if (Array.isArray(picked)) addFiles(picked);
  else if (typeof picked === "string") addFiles([picked]);
}

/** 내용으로 받은 파일(붙여넣기, 폰에서 고른 것)을 앱 쪽에 저장하고 첨부한다 */
async function saveAndAttach(files: File[]) {
  const path = projectPath();
  if (!path) return;
  for (const f of files) {
    try {
      const saved = await api.teamSavePaste(path, f.name || "붙여넣은-이미지.png", f);
      if (f.type.startsWith("image/")) previews.set(saved, URL.createObjectURL(f));
      addFiles([saved]);
    } catch (err) {
      lastError = errorText(err);
      message(lastError);
    }
  }
}

/** 붙여넣은 이미지·파일(화면 캡처, 탐색기에서 복사한 파일)을 저장해 첨부한다. 글자 붙여넣기는 그대로 둔다.
 *  입력창에 커서가 없어도 실행 탭 어디서든 Ctrl+V면 붙는다. */
async function onPaste(e: ClipboardEvent) {
  const path = projectPath();
  const cd = e.clipboardData;
  // files가 비어 있어도 items에만 들어 있는 경우가 있어 둘 다 본다
  let files = [...(cd?.files ?? [])];
  if (files.length === 0) files = [...(cd?.items ?? [])].filter((i) => i.kind === "file").map((i) => i.getAsFile()).filter((f): f is File => f !== null);
  if (!path || files.length === 0) return;
  e.preventDefault();
  await saveAndAttach(files);
}

/** 적은 줄 수에 맞춰 입력창 높이를 늘린다 (너무 길면 안에서 스크롤) */
function fitSay() {
  const t = $<HTMLTextAreaElement>("team-say");
  t.style.height = "auto";
  t.style.height = `${Math.min(t.scrollHeight, 200)}px`;
}

// ---- 토큰 사용량 ----

const NO_USAGE: Usage = { input: 0, cache_write: 0, cache_read: 0, output: 0, cost_usd: 0, calls: 0 };

function addUsage(a: Usage, b?: Usage | null): Usage {
  if (!b) return a;
  return {
    input: a.input + b.input,
    cache_write: a.cache_write + b.cache_write,
    cache_read: a.cache_read + b.cache_read,
    output: a.output + b.output,
    cost_usd: a.cost_usd + b.cost_usd,
    calls: a.calls + b.calls,
  };
}

export const tokenTotal = (u: Usage) => u.input + u.cache_write + u.cache_read + u.output;

export function shortCount(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1_000_000) return `${(n / 1000).toFixed(1)}k`;
  return `${(n / 1_000_000).toFixed(2)}M`;
}

/** "토큰 1.20M" (기록이 없으면 빈 문자열) */
function usageText(u?: Usage | null): string {
  if (!u || tokenTotal(u) === 0) return "";
  return `토큰 ${shortCount(tokenTotal(u))}`;
}

/** 마우스를 올리면 보이는 내역 */
function usageDetail(u: Usage): string {
  return `새 입력 ${shortCount(u.input)} · 캐시 읽기 ${shortCount(u.cache_read)} · 캐시 쓰기 ${shortCount(u.cache_write)} · 출력 ${shortCount(u.output)} · 모델 호출 ${u.calls}번`;
}

function usageChip(u?: Usage | null): HTMLElement | null {
  const text = usageText(u);
  if (!text || !u) return null;
  return el("span", { className: "usage-chip num", title: usageDetail(u) }, text);
}

export function teamUsage(t: TeamState): Usage {
  return t.members.reduce((sum, m) => addUsage(sum, m.usage), addUsage(NO_USAGE, t.leader_usage));
}

/** 지금 무엇을 하는지: 그 에이전트의 가장 최근 명령·파일 작업 한 줄 */
function lastAction(name: string): string {
  const list = logs.get(name);
  if (!list) return "";
  for (let i = list.length - 1; i >= 0; i--) if (list[i].kind === "tool") return list[i].text;
  return "";
}

// ---- 공통 ----

function message(text: string | null) {
  const m = $("team-message");
  m.textContent = text ?? "";
  m.className = `msg ${text ? "error" : ""}`;
}

/** 리더의 Claude가 오류로 끝난 실행인지. 그렇다면 토큰이 거부된 것인지도 알려 준다 (한도·중지는 따로 다룬다) */
export function crashOf(t: TeamState | null): { badToken: boolean } | null {
  if (!t || t.limit || t.stopped || (t.phase !== "review" && t.phase !== "applied")) return null;
  const last = t.messages[t.messages.length - 1]?.text ?? "";
  if (!last.includes("오류로 끝났습니다")) return null;
  return { badToken: /401|authenticate|OAuth/i.test(last) };
}

export function since(start: number | null, end: number | null) {
  if (!start) return "";
  const sec = Math.max(0, (end ?? Date.now() / 1000) - start);
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = Math.floor(sec % 60);
  const pad = (n: number) => String(n).padStart(2, "0");
  // 한 시간이 넘으면 "179:24" 대신 "2:59:24"처럼 시간을 따로 보여 준다
  return h ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

/** "You've hit your 5-hour limit · resets 4am (UTC)" 같은 Claude 안내를
 *  "5시간 한도 · 오후 1:00에 풀림"처럼 이 PC 시각으로 바꾼다. 모르는 모양이면 그대로 둔다. */
export function limitText(raw: string, after: number | null): string {
  const kind = /(\d+)-hour/i.exec(raw)?.[1];
  const label = kind ? `${kind}시간 사용량 한도` : /week/i.test(raw) ? "주간 사용량 한도" : "사용량 한도";
  const m = /resets\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)\s*\(UTC\)/i.exec(raw);
  if (!m) return `${label} (${raw})`;
  let hour = Number(m[1]) % 12;
  if (m[3].toLowerCase() === "pm") hour += 12;
  // 멈춘 시각 다음에 오는 그 UTC 시각
  const base = new Date((after ?? Date.now() / 1000) * 1000);
  const at = new Date(Date.UTC(base.getUTCFullYear(), base.getUTCMonth(), base.getUTCDate(), hour, Number(m[2] ?? 0)));
  if (at.getTime() <= base.getTime()) at.setUTCDate(at.getUTCDate() + 1);
  const passed = at.getTime() <= Date.now();
  const time = at.toLocaleTimeString("ko-KR", { hour: "numeric", minute: "2-digit" });
  const day = at.toDateString() === new Date().toDateString() ? "" : `${at.getMonth() + 1}월 ${at.getDate()}일 `;
  return passed ? `${label} · ${day}${time}에 풀렸습니다` : `${label} · ${day}${time}에 풀림`;
}

function memberOf(name: string): Member | undefined {
  return shown()?.members.find((m) => m.name === name);
}

/** 색 번호: 리더 0, 사람 u, 앱 s, 팀원은 투입 순서 */
function colorKey(name: string): string {
  if (name === LEADER) return "0";
  if (name === USER) return "u";
  if (name === SYSTEM) return "s";
  const m = memberOf(name);
  return m ? String(((m.color - 1) % 8) + 1) : "s";
}

function avatar(name: string): HTMLElement {
  const a = el("span", { className: `avatar c-${colorKey(name)}` }, name === USER ? "나" : name.slice(0, 1));
  a.setAttribute("aria-hidden", "true");
  return a;
}

function roleOf(name: string): string {
  if (name === LEADER) return "리더 · 고정";
  if (name === USER) return "사람";
  const m = memberOf(name);
  return m ? seatText(m.role, m.can_write) : "";
}

/** 팀원 자리를 사람이 읽는 이름으로 (예전 실행의 역할 이름은 그대로 보여 준다) */
function seatText(role: string, canWrite: boolean): string {
  const seat = SEATS.find((s) => s.id === role);
  return `${seat ? seat.label : role}${canWrite ? "" : " · 읽기 전용"}`;
}

/** 모델 이름 표시 (비어 있으면 계정 기본) */
/** 팀 모델 요약: 자리별로 바꾼 게 없으면 "Opus 통일", 있으면 자리마다 실제로 쓰는 모델 */
function seatsText(t?: TeamSeats): string {
  const base = t?.model.trim() || "계정 기본";
  if (!t || SEATS.every((seat) => !t[seat.key].trim())) return `모델 ${base} (전체)`;
  return SEATS.map((seat) => `${seat.label} ${t[seat.key].trim() || base}`).join(" · ");
}

// ---- 그리기 ----

export async function renderTeam() {
  const path = projectPath();
  $("team-empty").hidden = !!path;
  if (!path) {
    // 연 프로젝트가 없으면 목표 칸 대신 폴더를 열라는 안내만 보여 준다
    team = null;
    viewing = null;
    message(null);
    for (const id of ["team-goal-panel", "team-board", "team-review", "team-history", "team-history-bar"]) $(id).hidden = true;
    return;
  }
  try {
    team = await api.teamState(path);
  } catch (e) {
    message(errorText(e));
    return;
  }
  void renderContext(path);
  draw();
}

async function renderContext(path: string) {
  try {
    const [kb, app] = await Promise.all([api.kbList(path), api.appSettingsGet()]);
    const t = state.project?.settings.team;
    $("team-context").textContent = `팀: ${seatsText(t)} · 지식 문서 ${kb.docs.length}개 · 최대 ${app.run.max_rounds * app.run.max_parallel}라운드 · 동시 ${app.run.max_parallel}명`;
  } catch {
    $("team-context").textContent = "";
  }
}

function draw() {
  if (!team) return;
  const t = shown()!;
  const past = viewing !== null;
  const idle = !past && t.phase === "idle";
  const live = !past && (t.phase === "running" || t.phase === "waiting_user");
  const done = !past && (t.phase === "review" || t.phase === "applied");

  $("team-goal-panel").hidden = !idle;
  $("team-board").hidden = idle;
  $("team-review").hidden = !done;
  $("team-say-form").hidden = past;
  drawHistoryBar();
  if (!past && !live) void drawHistory();
  else $("team-history").hidden = true;
  const err = past ? null : (t.message ?? lastError);
  message(err);

  if (!idle) {
    $("team-goal-text").textContent = t.goal;
    drawTimeline();
    drawSide();
    redrawFlow();
    // 팀이 멈춘 뒤에는 같은 입력창이 "이어서 하기"가 된다 (적은 말은 리더에게 함께 전한다)
    const say = $<HTMLTextAreaElement>("team-say");
    say.disabled = !live && !done;
    say.placeholder =
      t.pending_setup
        ? "위의 연결 요청에 답해 주세요 (팀에 할 말이 있으면 여기에)"
        : t.phase === "waiting_user"
        ? "리더의 질문에 답해 주세요"
        : live
          ? "팀에 한마디 (리더가 다음 차례에 받습니다)"
          : "이어서 할 때 리더에게 전할 말 (비워 둬도 됩니다)";
    $("team-say-form").classList.toggle("asking", t.phase === "waiting_user");
    const sayBtn = $("team-say-form").querySelector('button[type="submit"]') as HTMLButtonElement;
    sayBtn.disabled = !live && !done;
    $<HTMLButtonElement>("team-attach").disabled = !live && !done;
    sayBtn.textContent = done ? "이어서 하기" : "보내기";
  }
  if (done) void drawReview();
  // 팀이 막 멈췄으면 맨 위(결과 패널)로 올려 준다. 대화를 읽다가 내려가 있어도 결과를 놓치지 않게
  if (done && (lastPhase === "running" || lastPhase === "waiting_user")) document.querySelector(".views")?.scrollTo({ top: 0, behavior: "smooth" });
  lastPhase = past ? lastPhase : t.phase;

  // 1초마다: 전체 지난 시간과, 일하는 중인 카드의 턴 시간
  if (live && ticker === undefined)
    ticker = window.setInterval(() => {
      if (!team) return;
      const total = document.getElementById("team-elapsed");
      if (total) total.textContent = since(team.started, team.ended);
      document.querySelectorAll<HTMLElement>("[data-turn-start]").forEach((n) => (n.textContent = since(Number(n.dataset.turnStart), null)));
    }, 1000);
  if (!live && ticker !== undefined) {
    window.clearInterval(ticker);
    ticker = undefined;
  }
}

/** 작업 흐름 그림을 지금 칸 너비에 맞춰 그린다 */
function redrawFlow() {
  const t = shown();
  if (t && t.phase !== "idle") drawFlow($("team-flow"), t, { colorKey, roleOf, onPick: jumpTo });
}

function drawTimeline() {
  const t = shown();
  if (!t) return;
  const box = $("team-timeline");
  // 좁은 화면에서 다른 탭을 보는 중이면 대화 칸은 숨겨져 있어 스크롤 자리를 잴 수 없다 (돌아올 때 showPane이 맞춘다)
  const atBottom = box.clientHeight > 0 && box.scrollTop + box.clientHeight >= box.scrollHeight - 40;
  const keep = box.scrollTop;
  box.replaceChildren(...t.messages.map(bubble));
  if (!atBottom) box.scrollTop = keep;
  if (viewing) return;
  if (t.pending_setup) box.append(setupPanel(t.pending_setup));
  if (t.leader_working) box.append(typing(LEADER, "생각하는 중"));
  for (const m of t.members.filter((m) => m.status === "working")) box.append(typing(m.name, "일하는 중"));
  if (t.preparing) {
    // 처음에는 이미지를 빌드하느라 몇 분 걸린다. 멈춘 것처럼 보이지 않게 빌드의 마지막 줄을 같이 보여 준다
    const env = logs.get("환경");
    box.append(
      el(
        "div",
        { className: "sys-line env-line" },
        el("span", { className: "spinner" }),
        el("span", {}, "실행 환경을 준비하는 중 (처음 한 번은 몇 분 걸립니다)"),
        el("span", { className: "env-now num", dataset: { envNow: "" } }, env?.length ? env[env.length - 1].text : ""),
      ),
    );
  }
  if (atBottom) box.scrollTop = box.scrollHeight;
}

// 외부 도구 연결 요청: 팀이 스스로 정한 도구에 사람이 줄 것은 토큰 값과 허용뿐이다.
// 화면이 다시 그려져도 적던 값이 사라지지 않게, 같은 요청이면 만들어 둔 칸을 그대로 쓴다.
let setupEl: HTMLElement | null = null;
let setupKey = "";

function setupPanel(p: PendingSetup): HTMLElement {
  const key = JSON.stringify(p);
  if (setupEl && setupKey === key) return setupEl;
  const inputs = new Map<string, HTMLInputElement>();
  const msg = el("span", { className: "msg", role: "status" });
  const allow = el("button", { type: "button", className: "primary", textContent: "연결 허용" });
  const deny = el("button", { type: "button", textContent: "연결 안 함" });
  const check = () => (allow.disabled = [...inputs.values()].some((i) => !i.value.trim()));
  // 토큰 값은 네트워크를 타지 않게 PC에서만 넣는다. 폰에서는 값이 이미 있을 때의 허용과, 거절만 된다
  const pcOnly = isRemote && p.missing_secrets.length > 0;
  allow.hidden = pcOnly;
  const fields = pcOnly ? [el("p", { className: "msg warn" }, `토큰 값(${p.missing_secrets.join(", ")})이 필요한 연결입니다. PC에서 값을 넣고 허용해 주세요. 여기서는 거절만 할 수 있습니다.`)] : p.missing_secrets.map((name) => {
    const input = el("input", { type: "password", placeholder: `${name} 값 붙여넣기`, autocomplete: "off" });
    input.setAttribute("aria-label", `${name} 값`);
    input.addEventListener("input", check);
    inputs.set(name, input);
    return el("label", { className: "setup-secret" }, el("span", { className: "mono" }, name), input);
  });
  check();
  const answer = (ok: boolean, button: HTMLButtonElement) =>
    busy(button, async () => {
      const path = projectPath();
      if (!path) return;
      try {
        // 값은 토큰 저장소에만 저장한다 (대화 기록에는 남지 않는다)
        if (ok) for (const [name, input] of inputs) await api.secretSave(name, input.value);
        setupEl = null;
        await withState(api.teamSetupAnswer(path, ok));
      } catch (e) {
        setMsgText(msg, errorText(e));
      }
    });
  allow.addEventListener("click", () => void answer(true, allow));
  deny.addEventListener("click", () => void answer(false, deny));
  setupKey = key;
  setupEl = el(
    "div",
    { className: "setup-panel" },
    el("strong", {}, "리더가 외부 도구 연결을 요청했습니다"),
    ...p.servers.map((sv) =>
      el(
        "div",
        { className: "setup-server" },
        el("div", {}, el("span", { className: "mono" }, sv.name), el("span", { className: "muted small" }, ` · ${sv.summary}`)),
        sv.why ? el("div", { className: "muted small" }, sv.why) : null,
        el("div", { className: "muted small" }, `이 서버에 넘기는 값: ${sv.secrets.join(", ")}`),
      ),
    ),
    ...(fields.length ? fields : [el("p", { className: "muted small" }, "필요한 값은 이미 저장되어 있습니다. 이 서버에 넘겨도 되는지만 정하면 됩니다.")]),
    el("div", { className: "plan-actions" }, msg, deny, allow),
  );
  return setupEl;
}

function setMsgText(node: HTMLElement, text: string) {
  node.textContent = text;
  node.className = "msg error";
}

/** 작업 흐름 그림에서 칸을 누르면 대화 기록의 그 말로 이동해 잠깐 강조한다 */
function jumpTo(msgId: number) {
  const row = document.querySelector<HTMLElement>(`#team-timeline [data-msg-id="${msgId}"]`);
  if (!row) return;
  // 작업 흐름을 크게 보다가 칸을 누르면, 대화가 보이게 원래 크기로 돌아간다
  revealPanel("team-chat");
  showPane("chat");
  row.scrollIntoView({ behavior: "smooth", block: "center" });
  row.classList.remove("flash");
  void row.offsetWidth;
  row.classList.add("flash");
}

function typing(name: string, what: string): HTMLElement {
  return el("div", { className: "msg-row typing" }, avatar(name), el("div", { className: "bubble ghost" }, el("span", { className: "spinner" }), ` ${name} ${what}…`));
}

const KIND_LABEL: Partial<Record<ChatMessage["kind"], string>> = {
  assign: "지시",
  report: "보고",
  direct: "메시지",
  question: "질문",
  verdict: "최종 확인",
};

function bubble(m: ChatMessage): HTMLElement {
  const row = bubbleRow(m);
  row.dataset.msgId = String(m.id);
  return row;
}

function bubbleRow(m: ChatMessage): HTMLElement {
  if (m.kind === "system") return el("div", { className: "sys-line" }, m.text);
  const head = el(
    "div",
    { className: "msg-head" },
    el("span", { className: `who c-${colorKey(m.from)}` }, m.from),
    el("span", { className: "role" }, roleOf(m.from)),
    m.to ? el("span", { className: "to" }, "→ ", el("span", { className: `who c-${colorKey(m.to)}` }, m.to)) : null,
    KIND_LABEL[m.kind] ? el("span", { className: `kind k-${m.kind}` }, KIND_LABEL[m.kind]!) : null,
    el("span", { className: "time" }, new Date(m.at * 1000).toLocaleTimeString("ko-KR", { hour: "2-digit", minute: "2-digit" })),
    usageChip(m.usage),
  );
  const text = el("div", { className: "text" }, m.text);
  const body = el("div", { className: `bubble k-${m.kind} c-${colorKey(m.from)}` }, text);
  // 긴 말은 좁은 화면에서 접어 두고 "더 보기"로 펼친다 (넓은 창에서는 버튼이 숨겨져 있고 전부 보인다)
  if (m.text.length > 500 || m.text.split("\n").length > 10) {
    const more = el("button", { type: "button", className: "link more-btn" });
    const set = (open: boolean) => {
      text.className = `text long${open ? " open" : ""}`;
      more.textContent = open ? "접기" : "더 보기";
    };
    set(opened.has(m.id));
    more.addEventListener("click", () => {
      if (opened.delete(m.id)) set(false);
      else {
        opened.add(m.id);
        set(true);
      }
    });
    body.append(more);
  }
  if (m.files.length) {
    body.append(el("details", { className: "fold" }, el("summary", {}, `합친 파일 ${m.files.length}개`), el("ul", { className: "tight mono small" }, ...m.files.map((f) => el("li", {}, f)))));
  }
  if (m.actions.length) {
    body.append(el("details", { className: "fold" }, el("summary", {}, `실행한 명령·작업 ${m.actions.length}개`), el("ul", { className: "tight mono small" }, ...m.actions.map((a) => el("li", {}, a)))));
  }
  return el("div", { className: `msg-row${m.from === USER ? " mine" : ""}` }, avatar(m.from), el("div", { className: "msg-col" }, head, body));
}

function drawSide() {
  const t = shown();
  if (!t) return;
  const live = !viewing && (t.phase === "running" || t.phase === "waiting_user");
  const status = viewing
    ? `지난 실행 · ${t.round}라운드`
    : t.preparing
    ? "실행 환경 준비 중"
    : t.phase === "waiting_user"
      ? "리더가 답을 기다립니다"
      : live
        ? t.round > t.max_rounds
          ? "마무리 판단 · 리더가 끝낼지 정하는 중" // 라운드를 다 쓴 뒤 리더의 마지막 턴
          : `라운드 ${t.round} / ${t.max_rounds}`
        : t.limit
          ? "사용량 한도로 멈춤"
          : t.stopped
            ? "중지됨"
            : t.phase === "applied"
              ? "끝남 · 반영함"
              : "끝났습니다";
  const rounds = !live && !viewing && t.round ? ` · ${Math.min(t.round, t.max_rounds)} / ${t.max_rounds}라운드` : "";
  // 한눈에 보는 요약: 지금 일하는 사람 수, 지금까지 합친 파일 수, 팀 전체 토큰
  const working = t.members.filter((m) => m.status === "working").length + (t.leader_working ? 1 : 0);
  const files = new Set(t.messages.flatMap((m) => m.files)).size;
  const total = teamUsage(t);
  const facts = [live ? `일하는 중 ${working}명` : "", `팀원 ${t.members.length}명`, `합친 파일 ${files}개`].filter(Boolean).join(" · ");
  $("team-status").replaceChildren(
    el("strong", { className: !live && !viewing && t.limit ? "warn-text" : "" }, status),
    el("span", { className: "muted small" }, live ? "지난 시간 " : `걸린 시간 `, el("span", { id: "team-elapsed", className: "num" }, since(t.started, t.ended)), rounds),
    el("span", { className: "muted small" }, facts),
    ...(usageText(total) ? [el("span", { className: "muted small num", title: usageDetail(total) }, `팀 전체 ${usageText(total)}`)] : []),
    ...(!live && !viewing && t.limit ? [el("span", { className: "muted small" }, limitText(t.limit, t.ended))] : []),
  );
  $("team-stop").hidden = !live;

  const cards: HTMLElement[] = [
    card(LEADER, "리더 · 고정", t.leader_working ? "working" : "idle", t.leader_working ? "다음 할 일을 정하는 중" : live ? "팀원 보고를 기다림" : "", {
      usage: t.leader_usage,
      started: live ? t.leader_started : null,
    }),
    ...t.members.map((m) => card(m.name, seatText(m.role, m.can_write), shownStatus(t, m), m.task, { usage: m.usage, started: live ? m.turn_started : null, turns: m.turns })),
  ];
  if (!viewing && (t.preparing || logs.has("환경"))) cards.unshift(card("환경", "실행 환경", t.preparing ? "working" : "idle", t.preparing ? "이미지 준비 중" : "준비됨", {}));
  // 이 PC에서 빌드·테스트한 기록 (누르면 출력이 열린다)
  if (!viewing && (t.pc_check || logs.has("PC 확인"))) {
    const pc = t.pc_check;
    const failed = pc && !pc.running && (pc.build_ok === false || pc.test_ok === false || pc.output_exists === false);
    cards.push(card("PC 확인", "이 PC에서 빌드·테스트", pc?.running ? "working" : failed ? "failed" : "idle", pc?.running ? "돌리는 중" : failed ? "실패 — 눌러서 출력 보기" : pc ? "통과" : "", {}));
  }
  $("team-members").replaceChildren(...cards);
  drawPaneTabs();
  drawAgentLog();
}

/** 한도로 끊긴 팀원을 "문제 있음"이 아니라 "한도로 멈춤"으로 보여 준다.
 *  예전 실행 기록은 상태가 failed로만 남아 있어서, 마지막 턴의 앱 안내("<이름>: 사용량 한도에 걸려…")로 알아본다. */
function shownStatus(t: TeamState, m: Member): string {
  if (m.status !== "failed") return m.status;
  const last = [...t.messages].reverse().find((x) => x.from === SYSTEM && x.text.startsWith(`${m.name}: `));
  return last?.text.includes("사용량 한도") ? "limited" : m.status;
}

interface CardExtra {
  usage?: Usage;
  /** 지금 턴을 시작한 시각 (일하는 중일 때) */
  started?: number | null;
  turns?: number;
}

function card(name: string, role: string, status: string, task: string, extra: CardExtra): HTMLElement {
  const label = status === "working" ? "일하는 중" : status === "failed" ? "문제 있음" : status === "limited" ? "한도로 멈춤" : "쉬는 중";
  const working = status === "working" && !viewing;
  // 일하는 중이면: 이번 턴에 걸린 시간과 방금 실행한 명령 한 줄 (기록을 펼치지 않아도 무엇을 하는지 보이게)
  const now = working ? lastAction(name) : "";
  const meta = [extra.turns ? `${extra.turns}턴` : "", usageText(extra.usage)].filter(Boolean).join(" · ");
  const c = el(
    "button",
    { type: "button", className: `member-card${focused === name ? " active" : ""}` },
    el(
      "div",
      { className: "mc-top" },
      name === "환경" || name === "PC 확인" ? el("span", { className: "avatar c-s" }, name === "환경" ? "⚙" : "PC") : avatar(name),
      el("div", { className: "mc-name" }, el("strong", {}, name), el("span", { className: "muted small" }, role)),
      working && extra.started ? el("span", { className: "mc-timer num", dataset: { turnStart: String(extra.started) } }, since(extra.started, null)) : null,
      el("span", { className: `status st-${status}` }, label),
    ),
    task ? el("div", { className: "mc-task" }, task) : null,
    working ? el("div", { className: "mc-now mono", dataset: { now: name } }, now || "시작하는 중…") : null,
    meta ? el("div", { className: "mc-meta muted small num", title: extra.usage ? usageDetail(extra.usage) : "" }, meta) : null,
  );
  c.addEventListener("click", () => {
    focused = focused === name ? null : name;
    drawSide();
    if (focused)
      void loadLog(focused).then(() => {
        // 좁은 화면에서는 기록이 카드 목록 맨 아래에 열려 보이지 않는다. 그 자리로 내려 준다
        if (narrow()) $("team-agent-log").scrollIntoView({ behavior: "smooth", block: "start" });
      });
  });
  return c;
}

function drawAgentLog() {
  const box = $("team-agent-log");
  if (!focused) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const lines = (viewing ? viewLogs : logs).get(focused) ?? [];
  box.replaceChildren(
    el("div", { className: "al-head" }, el("strong", {}, `${focused}의 실시간 기록`), el("span", { className: "muted small" }, `${lines.length}줄`)),
    el("div", { className: "run-log", dataset: { log: focused } }, ...lines.map(logLine)),
  );
  const log = box.querySelector<HTMLElement>(".run-log");
  if (log) log.scrollTop = log.scrollHeight;
}

const KIND: Record<string, string> = { info: "앱", text: "말", tool: "명령", result: "보고", error: "오류" };

function logLine(e: RunEvent): HTMLElement {
  return el("div", { className: `log-line ${e.kind}` }, el("span", { className: "log-kind" }, KIND[e.kind] ?? e.kind), el("span", { className: "log-text" }, e.text));
}

async function loadLog(who: string) {
  const path = projectPath();
  if (!path) return;
  try {
    if (viewing) viewLogs.set(who, await api.teamHistoryLogs(path, viewing.id, who));
    else logs.set(who, await api.teamLogs(path, who));
    drawAgentLog();
  } catch {
    /* 기록이 없으면 비워 둔다 */
  }
}

// ---- 지난 실행 ----

export function when(sec: number | null): string {
  if (!sec) return "";
  return new Date(sec * 1000).toLocaleString("ko-KR", { month: "long", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** 목표 입력·결과 확인 화면 아래의 지난 실행 목록 */
async function drawHistory() {
  const path = projectPath();
  const box = $("team-history");
  if (!path) return void (box.hidden = true);
  let items: HistoryItem[] = [];
  try {
    items = await api.teamHistory(path);
  } catch {
    /* 목록을 못 읽으면 숨긴다 */
  }
  if (viewing || !items.length) return void (box.hidden = true);
  box.hidden = false;
  const rows = items.map((it) => {
    const badge = it.limit ? "한도로 멈춤" : it.stopped ? "중지됨" : it.applied ? `${it.applied}개 반영` : "끝남";
    const who = it.members.length ? ` (${it.members.slice(0, 4).join(", ")}${it.members.length > 4 ? " …" : ""})` : "";
    const used = it.tokens ? ` · 토큰 ${shortCount(it.tokens)}` : "";
    const b = el(
      "button",
      { type: "button", className: "history-item" },
      el("div", { className: "hi-top" }, el("strong", {}, when(it.started)), el("span", { className: `hi-badge${it.limit ? " warn" : ""}` }, badge)),
      el("div", { className: "hi-goal hi-clamp", title: it.goal }, it.goal),
      el("div", { className: "muted small" }, `${it.rounds}라운드 · 팀원 ${it.members.length}명${who} · 메시지 ${it.messages}개${used}`),
    );
    b.addEventListener("click", () => busy(b, () => openHistory(it)));
    return b;
  });
  box.replaceChildren(
    el("div", { className: "panel-title" }, el("h2", {}, "지난 실행"), el("span", { className: "muted small" }, "누가 무엇을 했는지 다시 볼 수 있습니다")),
    el("div", { className: "history-list" }, ...rows),
  );
}

/** 지난 실행 하나를 읽기 전용으로 연다 (현황의 최근 실행에서도 부른다) */
export async function openHistory(it: Pick<HistoryItem, "id" | "started">) {
  const path = projectPath();
  if (!path) return;
  try {
    const st = await api.teamHistoryGet(path, it.id);
    viewing = { id: it.id, started: it.started, state: st };
    viewLogs.clear();
    focused = null;
    draw();
    $("team-board").scrollIntoView({ block: "start" });
  } catch (e) {
    lastError = errorText(e);
    draw();
  }
}

function closeHistory() {
  viewing = null;
  viewLogs.clear();
  focused = null;
  draw();
}

/** 지난 실행을 보는 중이면 맨 위에 "읽기 전용" 안내와 돌아가기 */
function drawHistoryBar() {
  const bar = $("team-history-bar");
  if (!viewing) return void (bar.hidden = true);
  bar.hidden = false;
  const back = el("button", { type: "button", className: "primary" }, "지금 실행으로 돌아가기");
  back.addEventListener("click", closeHistory);
  bar.replaceChildren(
    el("div", {}, el("strong", {}, `지난 실행 보기 · ${when(viewing.started)}`), el("span", { className: "muted small" }, " 읽기 전용입니다. 팀원 카드를 누르면 그 팀원의 기록이 열립니다.")),
    back,
  );
}

// ---- 결과 ----

async function drawReview() {
  if (!team) return;
  const panel = $("team-review");
  // 멈춘 팀은 같은 팀원·대화·작업본으로 이어서 돌릴 수 있다 (한도에 걸렸을 때 특히)
  const resumeBtn = el("button", { type: "button", className: team.limit ? "primary" : "", textContent: "이어서 하기" });
  resumeBtn.addEventListener("click", () => busy(resumeBtn, () => resume()));
  const limitNote = team.limit
    ? el(
        "p",
        { className: "msg warn" },
        `${limitText(team.limit, team.ended)}. 한도가 풀린 뒤 '이어서 하기'를 누르면 같은 팀이 멈춘 곳부터 이어 갑니다. 중간에 끊긴 팀원의 파일은 덜 된 코드일 수 있습니다.`,
      )
    : null;
  if (team.phase === "applied") {
    const again = el("button", { type: "button", textContent: "새 목표" });
    again.addEventListener("click", () => void reset());
    resumeBtn.className = "primary";
    // 반영이 끝난 뒤에는 한 줄짜리 요약: 왼쪽에 결과, 오른쪽에 다음 동작
    panel.replaceChildren(
      el(
        "div",
        { className: "review-row" },
        el("div", {}, el("h2", {}, "✓ 반영했습니다"), el("p", { className: "muted" }, `${team.applied.length}개 파일을 프로젝트에 반영했습니다. 팀이 일을 다 마치지 못했다면 이어서 할 수 있습니다.`)),
        el("div", { className: "plan-actions" }, again, resumeBtn),
      ),
      ...(limitNote ? [limitNote] : []),
      buildBox(team),
    );
    return;
  }
  const checks = new Map<string, HTMLInputElement>();
  const rows = team.review.map((f) => {
    const cb = el("input", { type: "checkbox", checked: true });
    checks.set(f.path, cb);
    const view = el("button", { type: "button", className: "link", textContent: "변경 보기" });
    const holder = el("div");
    view.addEventListener("click", () =>
      busy(view, async () => {
        const path = projectPath();
        if (!path) return;
        if (holder.childElementCount) return void holder.replaceChildren();
        try {
          holder.replaceChildren(el("pre", { className: "output diff" }, (await api.teamFileDiff(path, f.path)) || "(내용 같음)"));
        } catch (e) {
          holder.replaceChildren(el("p", { className: "msg error" }, errorText(e)));
        }
      }),
    );
    const label = f.status === "A" ? "추가" : f.status === "D" ? "삭제" : "수정";
    return el(
      "div",
      { className: "file-item" },
      el("div", { className: "file-line" }, el("label", { className: "file-row" }, cb, el("span", { className: `fstat s-${f.status}` }, label), el("span", { className: "mono" }, f.path)), view),
      holder,
    );
  });
  const apply = el("button", { type: "button", className: "primary", textContent: "고른 파일을 프로젝트에 반영" });
  apply.disabled = team.review.length === 0;
  // 파일이 많을 때를 위해: 모두 고르기/풀기와 지금 고른 개수. 버튼 글자에도 개수를 넣어 무엇을 반영할지 분명하게
  const all = el("input", { type: "checkbox", checked: true });
  const picked = el("span", { className: "muted small" });
  const recount = () => {
    const n = [...checks.values()].filter((c) => c.checked).length;
    picked.textContent = `${n} / ${checks.size}개 고름`;
    all.checked = n === checks.size;
    all.indeterminate = n > 0 && n < checks.size;
    apply.textContent = n ? `고른 파일 ${n}개 반영` : "고른 파일을 프로젝트에 반영";
    apply.disabled = n === 0;
  };
  all.addEventListener("change", () => {
    checks.forEach((c) => (c.checked = all.checked));
    recount();
  });
  checks.forEach((c) => c.addEventListener("change", recount));
  recount();
  const pickBar = el("div", { className: "pick-bar" }, el("label", { className: "check" }, all, "모두"), picked);
  apply.addEventListener("click", () =>
    busy(apply, async () => {
      const path = projectPath();
      if (!path) return;
      const paths = [...checks].filter(([, c]) => c.checked).map(([p]) => p);
      if (!paths.length) return message("고른 파일이 없습니다");
      const ok = await ask(`${paths.length}개 파일을 프로젝트에 반영할까요? 같은 경로의 기존 파일은 덮어씁니다.`, { title: "반영", kind: "warning" });
      if (ok) await withState(api.teamApply(path, paths));
    }),
  );
  const discard = el("button", { type: "button", textContent: "반영하지 않고 처음으로" });
  discard.addEventListener("click", () => void reset());
  if (team.limit) apply.className = "";
  // 리더가 오류로 끝난 실행은 "마쳤습니다"가 아니다. 토큰이 거부된 경우는 바로 다시 넣게 한다
  const crash = crashOf(team);
  const crashed = !!crash;
  const badToken = !!crash?.badToken;
  let crashNote: HTMLElement | null = null;
  if (crashed) {
    const fix = el("button", { type: "button", className: "primary", textContent: "토큰 다시 넣기" });
    fix.addEventListener("click", () => openWizard(2));
    crashNote = el(
      "p",
      { className: "msg error" },
      badToken
        ? "Claude 토큰이 거부됐습니다. 만료됐거나 잘못 붙여 넣은 값입니다. 토큰을 다시 넣은 뒤 '이어서 하기'를 누르세요. "
        : "리더가 오류로 멈췄습니다. 이유는 대화의 마지막 줄에 있습니다. '이어서 하기'로 다시 시도할 수 있습니다.",
      badToken && !isRemote ? fix : null,
    );
  }
  panel.replaceChildren(
    el(
      "div",
      { className: "panel-title" },
      el("h2", {}, team.limit ? "사용량 한도로 멈췄습니다" : team.stopped ? "중지했습니다" : crashed ? "오류로 멈췄습니다" : "팀이 일을 마쳤습니다"),
      el("span", { className: "muted small" }, `라운드 ${Math.min(team.round, team.max_rounds)} / ${team.max_rounds} · 바뀐 파일 ${team.review.length}개`),
    ),
    ...(limitNote ? [limitNote] : []),
    ...(crashNote ? [crashNote] : []),
    el(
      "p",
      { className: "muted" },
      team.limit
        ? "아래는 멈추기 전까지 팀이 합친 결과입니다. 지금 반영해도 되고, 이어서 끝까지 하게 한 뒤 반영해도 됩니다."
        : team.stopped
          ? "중지하기 전까지 팀이 합친 결과입니다."
          : "팀 작업본과 지금 프로젝트의 차이입니다. 확인하고 반영하세요. 반영한 뒤에도 이어서 할 수 있습니다.",
    ),
    ...(team.review.length ? [pickBar, el("div", { className: "file-list scroll" }, ...rows)] : [el("p", { className: "muted" }, "바뀐 파일이 없습니다.")]),
    el("div", { className: "plan-actions" }, discard, resumeBtn, apply),
    buildBox(team),
  );
}

/** 프로젝트 폴더 기준 경로를 이 PC의 전체 경로로 */
function pcPath(rel: string): string {
  const base = (projectPath() ?? "").replace(/[\\/]+$/, "");
  return `${base}\\${rel.replace(/\//g, "\\")}`;
}

function revealButton(path: string, label: string): HTMLButtonElement {
  const b = el("button", { type: "button", className: "link", textContent: label });
  b.addEventListener("click", () => void revealItemInDir(path).catch((e) => message(`폴더를 열지 못했습니다: ${errorText(e)}`)));
  return b;
}

/** 빌드 방법 · 결과물 경로 · 이 PC에서 돌려 본 결과. 팀이 멈춘 뒤 결과 칸에 항상 보여 준다 */
function buildBox(t: TeamState): HTMLElement {
  const b = t.build;
  if (!b) {
    return el(
      "div",
      { className: "build-box" },
      el("strong", {}, "빌드와 결과물"),
      el("p", { className: "muted small" }, "팀이 아직 빌드 방법을 적지 않았습니다. 리더는 빌드 방법 문서(BUILD.md)와 빌드 명령·결과물 경로를 적어야만 일을 끝낼 수 있습니다. '이어서 하기'로 끝까지 진행하게 하세요."),
    );
  }
  const row = (label: string, ...value: (Node | string | null)[]) => el("div", { className: "build-row" }, el("span", { className: "muted small" }, label), el("div", { className: "build-val" }, ...value));
  const pc = t.pc_check;
  const word = (v: boolean | null) => (v === true ? "성공" : v === false ? "실패" : "돌리지 않음");
  let result: HTMLElement;
  if (!pc) result = el("span", { className: "muted small" }, "아직 이 PC에서 돌려 보지 않았습니다. 팀은 컨테이너 안에서만 확인했습니다.");
  else if (pc.running) result = el("span", {}, el("span", { className: "spinner" }), " 이 PC에서 빌드·테스트하는 중… (오른쪽 'PC 확인' 카드에서 진행 상황)");
  else {
    const ok = pc.build_ok !== false && pc.test_ok !== false && pc.output_exists !== false;
    const parts = [`빌드 ${word(pc.build_ok)}`, `테스트 ${word(pc.test_ok)}`, pc.output_exists === null ? "" : `결과물 ${pc.output_exists ? "있음" : "없음"}`].filter(Boolean).join(" · ");
    result = el(
      "div",
      {},
      el("strong", { className: ok ? "ok-text" : "warn-text" }, `${ok ? "✓" : "✗"} ${parts}`),
      pc.at ? el("span", { className: "muted small" }, ` · ${when(pc.at)}`) : null,
      pc.tail ? el("pre", { className: "output" }, pc.tail) : null,
      ok ? null : el("p", { className: "muted small" }, "'이어서 하기'를 누르면 이 결과가 리더에게 전해져 팀이 고칩니다."),
    );
  }
  const run = el("button", { type: "button", textContent: pc && !pc.running ? "이 PC에서 다시 빌드·테스트" : "이 PC에서 빌드·테스트", disabled: !!pc?.running || (!b.command && !b.test) });
  run.addEventListener("click", () =>
    busy(run, async () => {
      const path = projectPath();
      if (!path) return;
      const pending = team?.phase === "review" && team.review.length ? `\n\n아직 반영하지 않은 파일이 ${team.review.length}개 있습니다. 반영하지 않은 변경은 이 PC의 프로젝트 폴더에 없습니다.` : "";
      const ok = await ask(`팀이 적은 명령을 이 PC의 프로젝트 폴더에서 실행합니다.\n\n빌드: ${b.command || "(없음)"}\n테스트: ${b.test || "(없음)"}${pending}`, { title: "이 PC에서 빌드·테스트", kind: "warning" });
      if (ok) await withState(api.teamPcCheck(path));
    }),
  );
  return el(
    "div",
    { className: "build-box" },
    el("strong", {}, "빌드와 결과물"),
    row("빌드 방법 문서", el("span", { className: "mono" }, pcPath("BUILD.md")), revealButton(pcPath("BUILD.md"), "폴더에서 보기")),
    row("빌드 명령", el("span", { className: "mono" }, b.command || "(빌드 없음)")),
    row("테스트 명령", el("span", { className: "mono" }, b.test || "(테스트 없음)")),
    b.output ? row("결과물 경로", el("span", { className: "mono" }, pcPath(b.output)), revealButton(pcPath(b.output), "폴더에서 보기")) : null,
    row("이 PC에서 확인", result),
    el("div", { className: "plan-actions" }, run),
  );
}

/** 멈춘 팀을 이어서 돌린다. 입력창에 적은 말이 있으면 리더에게 함께 전한다. */
async function resume() {
  const path = projectPath();
  if (!path) return;
  const input = $<HTMLTextAreaElement>("team-say");
  const note = input.value.trim();
  if (!(await tokenOn()) || !(await dockerOn())) return;
  // 실패하면(예: Docker가 켜지지 않음) 적은 말과 붙인 파일을 그대로 둔다
  if (await withState(api.teamResume(path, note || null, attached), true)) clearSay();
}

/** 일을 시작하기 전에 Docker가 켜져 있는지 본다. 꺼져 있으면 메시지 박스로 알리고, 켜고 계속할지 묻는다.
 *  계속하면 앱이 Docker Desktop을 켜고 준비될 때까지 기다린다 (team_commands.rs의 check_ready). */
async function dockerOn(): Promise<boolean> {
  const s = await api.dockerStatus().catch(() => null);
  if (s?.reachable) return true;
  return ask("Docker가 꺼져 있습니다.\n\nDocker Desktop을 켜고, 준비되면 작업을 시작할까요? 켜지는 데 1~2분 걸릴 수 있습니다.", {
    title: "Docker가 꺼져 있습니다",
    kind: "warning",
    okLabel: "켜고 시작",
    cancelLabel: "취소",
  });
}

const NO_TOKEN = "Claude 토큰이 없어 시작하지 못했습니다. 토큰을 저장한 뒤 다시 눌러 주세요. 적어 둔 내용은 그대로 있습니다.";

/** 토큰이 없으면 시작하기 전에 붙여 넣는 칸을 바로 띄운다 (실패한 뒤 앱 설정을 찾아가지 않게) */
async function tokenOn(): Promise<boolean> {
  if (isRemote) return true;
  const creds = await api.credentialsList().catch(() => null);
  // 목록을 못 읽었으면 막지 않는다. 시작할 때 백엔드가 다시 확인한다
  if (!creds || creds.items.some((c) => c.provider === "claude" && c.saved)) return true;
  lastError = NO_TOKEN;
  draw();
  openWizard(2);
  return false;
}

function clearSay() {
  $<HTMLTextAreaElement>("team-say").value = "";
  attached = [];
  drawAttached();
  fitSay();
}

// ---- 동작 ----

/** 명령을 부르고 화면을 다시 그린다. 성공했으면 true (입력창은 성공했을 때만 비운다).
 *  starting: 일을 시작·이어 가는 명령이면 Docker 때문에 실패했을 때 메시지 박스로도 알린다 */
async function withState(p: Promise<TeamState>, starting = false): Promise<boolean> {
  try {
    team = await p;
    lastError = null;
    draw();
    return true;
  } catch (e) {
    lastError = errorText(e);
    await renderTeam();
    // renderTeam이 오류 줄을 지우지 않게 다시 보여 준다
    message(lastError);
    if (starting && lastError.includes("Docker")) await notify(lastError, { title: "Docker가 꺼져 있습니다", kind: "error" });
    return false;
  }
}

async function reset() {
  const path = projectPath();
  if (!path) return;
  logs.clear();
  focused = null;
  $<HTMLTextAreaElement>("team-goal").value = "";
  await withState(api.teamReset(path));
}

/** 목표 칸에 글을 채우고 커서를 둔다 (예시 버튼, 사용법 화면에서 쓴다) */
export function fillGoal(text: string) {
  const box = $<HTMLTextAreaElement>("team-goal");
  box.value = text;
  box.focus();
  box.setSelectionRange(text.length, text.length);
}

export function initTeam() {
  $("team-empty-open").addEventListener("click", () => openWizard(3));
  document.querySelectorAll<HTMLButtonElement>("[data-goal-example]").forEach((b) => b.addEventListener("click", () => fillGoal(b.title)));

  const start = $<HTMLButtonElement>("team-start");
  start.addEventListener("click", () =>
    busy(start, async () => {
      const path = projectPath();
      const goal = $<HTMLTextAreaElement>("team-goal").value.trim();
      if (!path) return;
      if (!goal) {
        $("team-goal").focus();
        lastError = "무엇을 할지 한 줄 적어 주세요";
        return draw();
      }
      if (!(await tokenOn()) || !(await dockerOn())) return;
      logs.clear();
      focused = null;
      if (await withState(api.teamStart(path, goal, attached), true)) {
        attached = [];
        drawAttached();
        // 처음 시작한 프로젝트면 앱이 설정 초안과 기본 실행 환경을 만들었다: "초안" 표시를 지운다
        if (state.project && !state.project.saved) document.dispatchEvent(new CustomEvent("project-files-made"));
      }
    }),
  );

  // 목표 칸에서 Ctrl+Enter로 바로 맡긴다 (Enter만 누르면 줄바꿈)
  $("team-goal").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      start.click();
    }
  });
  // 대화 위 목표: 길면 세 줄로 접혀 있고 누르면 펼친다
  $("team-goal-text").addEventListener("click", () => $("team-goal-text").classList.toggle("clamped"));

  $("team-say-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const input = $<HTMLTextAreaElement>("team-say");
    const text = input.value.trim();
    const path = projectPath();
    if (!path) return;
    if (team?.phase === "review" || team?.phase === "applied") return void resume();
    if (!text && attached.length === 0) return;
    void withState(api.teamSay(path, text, attached)).then((ok) => ok && clearSay());
  });

  // Enter로 보내고 Shift+Enter로 줄을 바꾼다. 한글 조합 중의 Enter는 글자 확정이므로 보내지 않는다
  const sayBox = $<HTMLTextAreaElement>("team-say");
  sayBox.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" || e.shiftKey || e.isComposing || e.keyCode === 229) return;
    // 폰의 화면 키보드에서는 Enter가 줄바꿈이다. 보낼 때는 버튼을 누른다
    if (isRemote && window.matchMedia("(pointer: coarse)").matches) return;
    e.preventDefault();
    ($("team-say-form") as HTMLFormElement).requestSubmit();
  });
  sayBox.addEventListener("input", fitSay);
  // 붙여넣기는 실행 탭 어디서든 받는다 (입력창을 먼저 누르지 않아도). 다른 화면의 입력 칸에는 끼어들지 않는다
  document.addEventListener("paste", (e) => {
    if (current !== "run" || viewing) return;
    const t = e.target as HTMLElement | null;
    const typing = t instanceof HTMLInputElement || (t instanceof HTMLTextAreaElement && t.id !== "team-say" && t.id !== "team-goal");
    if (!typing) void onPaste(e);
  });
  for (const id of ["team-attach", "team-goal-attach"]) {
    const b = $<HTMLButtonElement>(id);
    b.addEventListener("click", () => busy(b, pickAttachments));
  }
  // 실행 탭에서 창에 파일을 끌어다 놓으면 첨부한다 (지식 탭의 가져오기와 겹치지 않는다)
  if (!isRemote)
    void getCurrentWebview().onDragDropEvent((event) => {
      if (current !== "run" || !projectPath() || viewing) return;
      if (event.payload.type === "drop") addFiles(event.payload.paths);
    });

  $("team-panes").querySelectorAll<HTMLButtonElement>("button").forEach((b) => b.addEventListener("click", () => showPane(b.dataset.pane as Pane)));

  const stop = $<HTMLButtonElement>("team-stop");
  stop.addEventListener("click", () =>
    busy(stop, async () => {
      const path = projectPath();
      if (!path) return;
      const ok = await ask("팀을 멈출까요? 일하던 팀원은 바로 멈추고, 지금까지 합친 결과를 확인하는 단계로 갑니다.", { title: "중지", kind: "warning" });
      if (ok) await withState(api.teamStop(path));
    }),
  );

  // 칸을 크게 보거나 너비를 바꾸면 작업 흐름 그림도 새 너비에 맞춘다
  document.addEventListener("panel-resized", () => {
    if (current === "run") redrawFlow();
  });

  on<{ project: string; state: TeamState }>("team-state", (p) => {
    if (p.project.toLowerCase() !== projectPath()?.toLowerCase()) return;
    team = p.state;
    if (current === "run") draw();
  });
  on<{ project: string; event: RunEvent }>("team-event", (p) => {
    if (p.project.toLowerCase() !== projectPath()?.toLowerCase()) return;
    const ev = p.event;
    const list = logs.get(ev.task) ?? [];
    list.push(ev);
    logs.set(ev.task, list);
    if (ev.task === "환경" && current === "run" && !viewing) {
      const line = document.querySelector<HTMLElement>("[data-env-now]");
      if (line) line.textContent = ev.text;
      const card = document.querySelector<HTMLElement>('[data-now="환경"]');
      if (card) card.textContent = ev.text;
    }
    // 카드의 "지금 하는 일" 한 줄을 바로 바꾼다 (카드 전체를 다시 그리지 않는다)
    if (ev.kind === "tool" && current === "run" && !viewing) {
      const now = document.querySelector<HTMLElement>(`[data-now="${CSS.escape(ev.task)}"]`);
      if (now) now.textContent = ev.text;
    }
    if (focused === ev.task) {
      const box = document.querySelector<HTMLElement>(`[data-log="${CSS.escape(ev.task)}"]`);
      if (box) {
        const atBottom = box.scrollTop + box.clientHeight >= box.scrollHeight - 30;
        box.append(logLine(ev));
        if (atBottom) box.scrollTop = box.scrollHeight;
      }
    }
  });
  // 모바일 접속: 연결이 끊겼다 다시 붙으면 그 사이에 놓친 대화와 펼쳐 둔 기록을 다시 읽는다
  document.addEventListener("remote-resync", () => {
    if (current !== "run" || !projectPath()) return;
    void renderTeam();
    if (focused && !viewing) void loadLog(focused);
  });
  // 마법사에서 토큰을 저장하고 돌아오면 "토큰이 없어" 안내를 지운다
  document.addEventListener("setup-changed", () => {
    if (lastError !== NO_TOKEN) return;
    void api.credentialsList().then((c) => {
      if (!c.items.some((i) => i.provider === "claude" && i.saved)) return;
      lastError = null;
      if (current === "run") draw();
    }, () => undefined);
  });
  document.addEventListener("project-changed", () => {
    logs.clear();
    focused = null;
    viewing = null;
    viewLogs.clear();
    attached = [];
    drawAttached();
    $<HTMLTextAreaElement>("team-goal").value = "";
    if (current === "run") void renderTeam();
  });
}
