// 실행 탭: 리더(고정)와 팀원이 스스로 대화하며 일하는 팀.
//
// 화면 구성
// - 목표 입력 → "팀에게 맡기기"
// - 왼쪽: 대화 기록. 말할 때마다 보낸 사람(색·이름·역할)과 받는 사람이 보인다. 팀원 보고에 붙은 명령·파일은 접어 둔다.
// - 오른쪽: 리더와 팀원 카드(지금 상태, 맡은 일). 카드를 누르면 그 에이전트의 실시간 기록이 아래에 열린다.
// - 끝나면: 팀 작업본과 프로젝트의 차이를 보여 주고, 고른 파일만 반영한다.
// - 지난 실행: 새로 시작하거나 처음으로 돌아갈 때 보관한 실행을 목록에서 골라 읽기 전용으로 다시 본다
//   (대화 기록, 팀원 카드와 팀원별 기록, 작업 흐름 그림). 앱을 다시 켜도 남는다.
import { listen } from "@tauri-apps/api/event";
import { ask } from "@tauri-apps/plugin-dialog";

import { api, errorText, type ChatMessage, type HistoryItem, type Member, type RunEvent, type TeamState } from "./api";
import { $, busy, el } from "./dom";
import { drawFlow } from "./flow";
import { current, state } from "./state";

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

const projectPath = () => state.project?.path ?? null;

// ---- 공통 ----

function message(text: string | null) {
  const m = $("team-message");
  m.textContent = text ?? "";
  m.className = `msg ${text ? "error" : ""}`;
}

function since(start: number | null, end: number | null) {
  if (!start) return "";
  const sec = Math.max(0, (end ?? Date.now() / 1000) - start);
  const m = Math.floor(sec / 60);
  const s = Math.floor(sec % 60);
  return `${m}:${String(s).padStart(2, "0")}`;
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
  return m ? `${m.role}${m.can_write ? "" : " · 읽기 전용"}` : "";
}

// ---- 그리기 ----

export async function renderTeam() {
  const path = projectPath();
  if (!path) {
    message("먼저 왼쪽에서 프로젝트를 여세요.");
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
    const roles = (state.project?.settings.roles ?? []).map((r) => (r.can_write ? r.name : `${r.name}(리뷰)`)).join(", ");
    $("team-context").textContent = `리더(고정) + 투입 가능한 역할: ${roles || "없음"} · 지식 문서 ${kb.docs.length}개 · 최대 ${app.run.max_rounds}라운드 · 동시 ${app.run.max_parallel}명`;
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
    drawFlow($("team-flow"), t, { colorKey, roleOf, onPick: jumpTo });
    // 팀이 멈춘 뒤에는 같은 입력창이 "이어서 하기"가 된다 (적은 말은 리더에게 함께 전한다)
    const say = $<HTMLInputElement>("team-say");
    say.disabled = !live && !done;
    say.placeholder =
      t.phase === "waiting_user"
        ? "리더의 질문에 답해 주세요"
        : live
          ? "팀에 한마디 (리더가 다음 차례에 받습니다)"
          : "이어서 할 때 리더에게 전할 말 (비워 둬도 됩니다)";
    $("team-say-form").classList.toggle("asking", t.phase === "waiting_user");
    const sayBtn = $("team-say-form").querySelector("button") as HTMLButtonElement;
    sayBtn.disabled = !live && !done;
    sayBtn.textContent = done ? "이어서 하기" : "보내기";
  }
  if (done) void drawReview();

  if (live && ticker === undefined) ticker = window.setInterval(() => team && ($("team-elapsed") && ($("team-elapsed").textContent = since(team.started, team.ended))), 1000);
  if (!live && ticker !== undefined) {
    window.clearInterval(ticker);
    ticker = undefined;
  }
}

function drawTimeline() {
  const t = shown();
  if (!t) return;
  const box = $("team-timeline");
  const atBottom = box.scrollTop + box.clientHeight >= box.scrollHeight - 40;
  box.replaceChildren(...t.messages.map(bubble));
  if (viewing) return;
  if (t.leader_working) box.append(typing(LEADER, "생각하는 중"));
  for (const m of t.members.filter((m) => m.status === "working")) box.append(typing(m.name, "일하는 중"));
  if (t.preparing) box.append(el("div", { className: "sys-line" }, el("span", { className: "spinner" }), "실행 환경을 준비하는 중 (처음 한 번은 5~10분)"));
  if (atBottom) box.scrollTop = box.scrollHeight;
}

/** 작업 흐름 그림에서 칸을 누르면 대화 기록의 그 말로 이동해 잠깐 강조한다 */
function jumpTo(msgId: number) {
  const row = document.querySelector<HTMLElement>(`#team-timeline [data-msg-id="${msgId}"]`);
  if (!row) return;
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
  );
  const body = el("div", { className: `bubble k-${m.kind} c-${colorKey(m.from)}` }, el("div", { className: "text" }, m.text));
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
        : t.stopped
          ? "중지됨"
          : "끝났습니다";
  $("team-status").replaceChildren(el("strong", {}, status), el("span", { id: "team-elapsed", className: "muted" }, since(t.started, t.ended)));
  $("team-stop").hidden = !live;

  const cards: HTMLElement[] = [
    card(LEADER, "리더 · 고정", t.leader_working ? "working" : "idle", t.leader_working ? "다음 할 일을 정하는 중" : "팀원 보고를 기다림"),
    ...t.members.map((m) => card(m.name, `${m.role}${m.can_write ? "" : " · 읽기 전용"}`, m.status, m.task)),
  ];
  if (!viewing && (t.preparing || logs.has("환경"))) cards.unshift(card("환경", "실행 환경", t.preparing ? "working" : "idle", t.preparing ? "이미지 준비 중" : "준비됨"));
  $("team-members").replaceChildren(...cards);
  drawAgentLog();
}

function card(name: string, role: string, status: string, task: string): HTMLElement {
  const label = status === "working" ? "일하는 중" : status === "failed" ? "문제 있음" : "쉬는 중";
  const c = el(
    "button",
    { type: "button", className: `member-card${focused === name ? " active" : ""}` },
    el("div", { className: "mc-top" }, name === "환경" ? el("span", { className: "avatar c-s" }, "⚙") : avatar(name), el("div", { className: "mc-name" }, el("strong", {}, name), el("span", { className: "muted small" }, role)), el("span", { className: `status st-${status}` }, label)),
    task ? el("div", { className: "mc-task" }, task) : null,
  );
  c.addEventListener("click", () => {
    focused = focused === name ? null : name;
    drawSide();
    if (focused) void loadLog(focused);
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

function when(sec: number | null): string {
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
    const b = el(
      "button",
      { type: "button", className: "history-item" },
      el("div", { className: "hi-top" }, el("strong", {}, when(it.started)), el("span", { className: `hi-badge${it.limit ? " warn" : ""}` }, badge)),
      el("div", { className: "hi-goal" }, it.goal),
      el("div", { className: "muted small" }, `${it.rounds}라운드 · 팀원 ${it.members.length}명${who} · 메시지 ${it.messages}개`),
    );
    b.addEventListener("click", () => busy(b, () => openHistory(it)));
    return b;
  });
  box.replaceChildren(
    el("div", { className: "panel-title" }, el("h2", {}, "지난 실행"), el("span", { className: "muted small" }, "누가 무엇을 했는지 다시 볼 수 있습니다")),
    el("div", { className: "history-list" }, ...rows),
  );
}

async function openHistory(it: HistoryItem) {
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
    ? el("p", { className: "msg warn" }, `사용량 한도에 걸려 멈췄습니다 (${team.limit}). 한도가 풀린 뒤 '이어서 하기'를 누르면 같은 팀이 멈춘 곳부터 이어 갑니다.`)
    : null;
  if (team.phase === "applied") {
    const again = el("button", { type: "button", textContent: "새 목표" });
    again.addEventListener("click", () => void reset());
    resumeBtn.className = "primary";
    panel.replaceChildren(
      el("div", { className: "panel-title" }, el("h2", {}, "반영했습니다")),
      el("p", {}, `${team.applied.length}개 파일을 프로젝트에 반영했습니다. 팀이 일을 다 마치지 못했다면 이어서 할 수 있습니다.`),
      ...(limitNote ? [limitNote] : []),
      el("div", { className: "plan-actions" }, again, resumeBtn),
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
    return el("div", { className: "file-item" }, el("label", { className: "file-row" }, cb, el("span", { className: `fstat s-${f.status}` }, label), el("span", { className: "mono" }, f.path)), view, holder);
  });
  const apply = el("button", { type: "button", className: "primary", textContent: "고른 파일을 프로젝트에 반영" });
  apply.disabled = team.review.length === 0;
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
  panel.replaceChildren(
    el("div", { className: "panel-title" }, el("h2", {}, `팀이 바꾼 파일 ${team.review.length}개`)),
    ...(limitNote ? [limitNote] : []),
    el("p", { className: "muted" }, team.stopped ? "중지하기 전까지 팀이 합친 결과입니다." : "팀 작업본과 지금 프로젝트의 차이입니다. 확인하고 반영하세요. 반영한 뒤에도 이어서 할 수 있습니다."),
    team.review.length ? el("div", { className: "file-list" }, ...rows) : el("p", { className: "muted" }, "바뀐 파일이 없습니다."),
    el("div", { className: "plan-actions" }, discard, resumeBtn, apply),
  );
}

/** 멈춘 팀을 이어서 돌린다. 입력창에 적은 말이 있으면 리더에게 함께 전한다. */
async function resume() {
  const path = projectPath();
  if (!path) return;
  const input = $<HTMLInputElement>("team-say");
  const note = input.value.trim();
  input.value = "";
  await withState(api.teamResume(path, note || null));
}

// ---- 동작 ----

async function withState(p: Promise<TeamState>) {
  try {
    team = await p;
    lastError = null;
    draw();
  } catch (e) {
    lastError = errorText(e);
    await renderTeam();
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

export function initTeam() {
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
      logs.clear();
      focused = null;
      await withState(api.teamStart(path, goal));
    }),
  );

  $("team-say-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const input = $<HTMLInputElement>("team-say");
    const text = input.value.trim();
    const path = projectPath();
    if (!path) return;
    if (team?.phase === "review" || team?.phase === "applied") return void resume();
    if (!text) return;
    input.value = "";
    void withState(api.teamSay(path, text));
  });

  const stop = $<HTMLButtonElement>("team-stop");
  stop.addEventListener("click", () =>
    busy(stop, async () => {
      const path = projectPath();
      if (!path) return;
      const ok = await ask("팀을 멈출까요? 일하던 팀원은 바로 멈추고, 지금까지 합친 결과를 확인하는 단계로 갑니다.", { title: "중지", kind: "warning" });
      if (ok) await withState(api.teamStop(path));
    }),
  );

  void listen<{ project: string; state: TeamState }>("team-state", (e) => {
    if (e.payload.project.toLowerCase() !== projectPath()?.toLowerCase()) return;
    team = e.payload.state;
    if (current === "run") draw();
  });
  void listen<{ project: string; event: RunEvent }>("team-event", (e) => {
    if (e.payload.project.toLowerCase() !== projectPath()?.toLowerCase()) return;
    const ev = e.payload.event;
    const list = logs.get(ev.task) ?? [];
    list.push(ev);
    logs.set(ev.task, list);
    if (focused === ev.task) {
      const box = document.querySelector<HTMLElement>(`[data-log="${CSS.escape(ev.task)}"]`);
      if (box) {
        const atBottom = box.scrollTop + box.clientHeight >= box.scrollHeight - 30;
        box.append(logLine(ev));
        if (atBottom) box.scrollTop = box.scrollHeight;
      }
    }
  });
  document.addEventListener("project-changed", () => {
    logs.clear();
    focused = null;
    viewing = null;
    viewLogs.clear();
    $<HTMLTextAreaElement>("team-goal").value = "";
    if (current === "run") void renderTeam();
  });
}
