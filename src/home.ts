// 현황 화면: 앱 상태 · 사용량 · 프로젝트별 팀과 빌드를 한 화면에서 본다.
//
// - 맨 위: 바로 쓸 수 있는지, 아니면 무엇을 먼저 해야 하는지
// - 프로젝트: 열려 있는 프로젝트마다 팀이 지금 무엇을 하는지, 얼마나 썼는지, 빌드가 되는지
// - 사용량: 지금 도는 팀 · 오늘 · 최근 7일 · 전체 (지난 실행 기록 + 지금 실행)
// - 앱 상태: Docker, Claude 토큰, 모바일 접속, 스냅샷, 앱 버전
//
// 팀 상태는 team-state 이벤트로 받아 저절로 바뀐다. 왼쪽 아래의 사용량 한 줄도 여기서 그린다.
import { getVersion } from "@tauri-apps/api/app";
import { openUrl } from "@tauri-apps/plugin-opener";

import { api, errorText, type CredentialOverview, type EngineStatus, type HistoryItem, type RemoteStatus, type SnapshotLocation, type TeamState } from "./api";
import { $, busy, el, formatBytes } from "./dom";
import { refreshEngine } from "./engine";
import { openProject } from "./project";
import { current, show, state } from "./state";
import { crashOf, limitText, openHistory, shortCount, since, teamUsage, tokenTotal, when } from "./team";
import { ask, isRemote, on } from "./transport";
import { openWizard } from "./wizard";

interface Proj {
  path: string;
  team: TeamState | null;
  history: HistoryItem[];
}

/** 열려 있는 프로젝트의 팀 상태와 지난 실행 (키는 소문자 경로) */
const projects = new Map<string, Proj>();
/** 실패 출력을 펼쳐 둔 프로젝트 (다시 그려도 펼친 채로 둔다) */
const openTails = new Set<string>();

interface Status {
  engine: EngineStatus | null;
  creds: CredentialOverview | null;
  remote: RemoteStatus | null;
  snapshot: SnapshotLocation | null;
  version: string;
}
const status: Status = { engine: null, creds: null, remote: null, snapshot: null, version: "" };
let loadedAt = 0;
let ticker: number | undefined;

const key = (p: string) => p.toLowerCase();
const baseName = (p: string) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
const isLive = (t: TeamState | null) => !!t && (t.phase === "running" || t.phase === "waiting_user");

// ---- 불러오기 ----

async function loadProjects() {
  const paths = state.app?.recent_projects ?? [];
  const loaded = await Promise.all(
    paths.map(async (path): Promise<Proj> => {
      const [team, history] = await Promise.all([api.teamState(path).catch(() => null), api.teamHistory(path).catch(() => [])]);
      return { path, team, history };
    }),
  );
  projects.clear();
  for (const p of loaded) projects.set(key(p.path), p);
}

async function loadStatus() {
  // 토큰·모바일 접속·스냅샷은 PC에서만 읽을 수 있다
  const pc = <T>(p: () => Promise<T>) => (isRemote ? Promise.resolve(null) : p().catch(() => null));
  const [engine, creds, remote, snapshot, version] = await Promise.all([
    refreshEngine(),
    pc(api.credentialsList),
    pc(api.remoteStatus),
    pc(api.snapshotLocationGet),
    pc(getVersion),
  ]);
  Object.assign(status, { engine, creds, remote, snapshot, version: version ?? "" });
}

/** 전부 다시 읽고 그린다 */
export async function renderHome() {
  // 열린 프로젝트 목록이 바뀌었을 수 있다
  if (!state.app) state.app = await api.appSettingsGet().catch(() => null);
  await Promise.all([loadProjects(), loadStatus()]);
  loadedAt = Date.now();
  draw();
}

// ---- 사용량 ----

interface Sum {
  tokens: number;
  cost: number;
  runs: number;
}
const zero = (): Sum => ({ tokens: 0, cost: 0, runs: 0 });

function add(s: Sum, tokens: number, cost: number) {
  s.tokens += tokens;
  s.cost += cost;
  s.runs += 1;
}

/** 한 프로젝트의 지금 실행이 쓴 것 (실행이 없으면 null) */
function currentUse(p: Proj): { tokens: number; cost: number; started: number } | null {
  const t = p.team;
  if (!t || t.phase === "idle" || !t.started) return null;
  const u = teamUsage(t);
  return { tokens: tokenTotal(u), cost: u.cost_usd, started: t.started };
}

function totals(list: Proj[]) {
  const dayStart = new Date().setHours(0, 0, 0, 0) / 1000;
  const weekStart = dayStart - 6 * 86400;
  const out = { live: zero(), today: zero(), week: zero(), all: zero() };
  const put = (tokens: number, cost: number, started: number | null, live: boolean) => {
    add(out.all, tokens, cost);
    if (started && started >= weekStart) add(out.week, tokens, cost);
    if (started && started >= dayStart) add(out.today, tokens, cost);
    if (live) add(out.live, tokens, cost);
  };
  for (const p of list) {
    for (const h of p.history) put(h.tokens, h.cost_usd, h.started, false);
    const now = currentUse(p);
    if (now) put(now.tokens, now.cost, now.started, isLive(p.team));
  }
  return out;
}

/** 최근 7일을 날짜별로 나눈다 (오래된 날부터, 마지막이 오늘). 실행을 시작한 날에 잡는다 */
function days(list: Proj[]): { at: number; sum: Sum }[] {
  const dayStart = new Date().setHours(0, 0, 0, 0) / 1000;
  const out = Array.from({ length: 7 }, (_, i) => ({ at: dayStart - (6 - i) * 86400, sum: zero() }));
  const put = (tokens: number, cost: number, started: number | null) => {
    if (!started || started < out[0].at) return;
    // 서머타임으로 하루 길이가 달라도 맞게, 시작 시각의 자정으로 찾는다
    const day = new Date(started * 1000).setHours(0, 0, 0, 0) / 1000;
    const slot = out.find((d) => d.at === day);
    if (slot) add(slot.sum, tokens, cost);
  };
  for (const p of list) {
    for (const h of p.history) put(h.tokens, h.cost_usd, h.started);
    const now = currentUse(p);
    if (now) put(now.tokens, now.cost, now.started);
  }
  return out;
}

function dayBars(list: Proj[]): HTMLElement[] {
  const data = days(list);
  const max = Math.max(...data.map((d) => d.sum.tokens));
  if (!max) return [];
  const week = ["일", "월", "화", "수", "목", "금", "토"];
  return data.map((d, i) => {
    const date = new Date(d.at * 1000);
    const today = i === data.length - 1;
    const label = `${date.getMonth() + 1}월 ${date.getDate()}일 (${week[date.getDay()]})`;
    const text = d.sum.tokens ? `토큰 ${shortCount(d.sum.tokens)} · 실행 ${d.sum.runs}개` : "사용 없음";
    const bar = el("span", { className: "day-fill" });
    // 조금이라도 쓴 날은 막대가 보이게 최소 높이를 준다
    bar.style.height = d.sum.tokens ? `${Math.max(4, Math.round((d.sum.tokens / max) * 100))}%` : "0";
    const item = el(
      "div",
      { className: `day${today ? " today" : ""}`, title: `${label}: ${text}` },
      el("span", { className: "day-num num" }, d.sum.tokens ? shortCount(d.sum.tokens) : ""),
      el("span", { className: "day-track" }, bar),
      el("span", { className: "day-label" }, today ? "오늘" : `${date.getDate()}일`),
    );
    item.setAttribute("role", "listitem");
    item.setAttribute("aria-label", `${label}: ${text}`);
    return item;
  });
}

function stat(label: string, s: Sum, sub: string, strong = false): HTMLElement {
  return el(
    "div",
    { className: `stat${strong ? " live" : ""}` },
    el("span", { className: "muted small" }, label),
    el("strong", { className: "stat-num num" }, s.tokens ? shortCount(s.tokens) : "0"),
    el("span", { className: "muted small num" }, "토큰"),
    el("span", { className: "muted small" }, sub),
  );
}

// ---- 프로젝트 ----

/** 팀이 지금 어떤 상태인지: [알약 글자, 알약 모양, 한 줄 설명] */
function phaseOf(t: TeamState | null): [string, string, string] {
  if (!t || t.phase === "idle") return ["쉬는 중", "pill-muted", "맡긴 일이 없습니다"];
  const working = t.members.filter((m) => m.status === "working").length + (t.leader_working ? 1 : 0);
  if (t.pending_setup) return ["허용을 기다림", "pill-unknown", "리더가 외부 도구 연결을 요청했습니다"];
  if (t.phase === "waiting_user") return ["답을 기다림", "pill-unknown", t.question ?? "리더가 질문했습니다"];
  if (t.phase === "running")
    return ["일하는 중", "pill-ok", t.preparing ? "실행 환경을 준비하는 중" : `라운드 ${Math.min(t.round, t.max_rounds)} / ${t.max_rounds} · ${working}명 일하는 중 · 팀원 ${t.members.length}명`];
  if (t.limit) return ["한도로 멈춤", "pill-unknown", limitText(t.limit, t.ended)];
  if (t.phase === "applied") return ["반영함", "pill-ok", `${t.applied.length}개 파일을 프로젝트에 반영했습니다`];
  if (t.stopped) return ["중지됨", "pill-muted", `바뀐 파일 ${t.review.length}개 · 확인을 기다립니다`];
  const crash = crashOf(t);
  if (crash) return ["오류로 멈춤", "pill-bad", crash.badToken ? "Claude 토큰이 거부됐습니다 · 토큰을 다시 넣고 이어서 하세요" : "리더가 오류로 멈췄습니다 · 실행 탭에서 이유를 보고 이어서 할 수 있습니다"];
  return ["확인 대기", "pill-unknown", t.review.length ? `팀이 일을 마쳤습니다 · 바뀐 파일 ${t.review.length}개를 확인하세요` : "팀이 일을 마쳤습니다 · 바뀐 파일은 없습니다"];
}

/** 빌드 한 줄: 팀이 빌드 방법을 적었는지, 이 PC에서 돌려 봤는지 */
function buildLine(t: TeamState | null): [string, string] {
  if (!t?.build) return ["", "방법이 아직 없습니다 (팀이 일을 끝내면 적습니다)"];
  const pc = t.pc_check;
  if (!pc) return ["", `${t.build.command || "(빌드 없음)"} · 이 PC에서 아직 돌려 보지 않음`];
  if (pc.running) return ["", "이 PC에서 빌드·테스트하는 중…"];
  const ok = pc.build_ok !== false && pc.test_ok !== false && pc.output_exists !== false;
  const word = (v: boolean | null) => (v === true ? "성공" : v === false ? "실패" : "안 돌림");
  return [ok ? "ok-text" : "warn-text", `${ok ? "✓" : "✗"} 이 PC에서 빌드 ${word(pc.build_ok)} · 테스트 ${word(pc.test_ok)}${pc.at ? ` · ${when(pc.at)}` : ""}`];
}

async function openRun(path: string) {
  if (key(state.project?.path ?? "") !== key(path)) await openProject(path);
  show("run");
}

/** 열린 프로젝트를 통틀어 가장 최근에 끝난 실행 몇 개. 누르면 실행 탭에서 그 실행을 읽기 전용으로 연다 */
function recentRuns(list: Proj[]): HTMLElement[] {
  return list
    .flatMap((p) => p.history.map((h) => ({ p, h })))
    .sort((a, b) => (b.h.started ?? 0) - (a.h.started ?? 0))
    .slice(0, 5)
    .map(({ p, h }) => {
      const badge = h.limit ? "한도로 멈춤" : h.stopped ? "중지됨" : h.applied ? `${h.applied}개 반영` : "끝남";
      const used = h.tokens ? ` · 토큰 ${shortCount(h.tokens)}` : "";
      const b = el(
        "button",
        { type: "button", className: "history-item" },
        el("div", { className: "hi-top" }, el("strong", {}, `${baseName(p.path)} · ${when(h.started)}`), el("span", { className: `hi-badge${h.limit ? " warn" : ""}` }, badge)),
        el("div", { className: "hi-goal hi-clamp" }, h.goal),
        el("div", { className: "muted small num" }, `${h.rounds}라운드 · 팀원 ${h.members.length}명${used}`),
      );
      b.addEventListener("click", () =>
        busy(b, async () => {
          await openRun(p.path);
          await openHistory(h);
        }),
      );
      return b;
    });
}

function projectCard(p: Proj): HTMLElement {
  const t = p.team;
  const [label, pill, line] = phaseOf(t);
  const live = isLive(t);
  const now = currentUse(p);
  const past = p.history.reduce((s, h) => ({ tokens: s.tokens + h.tokens, cost: s.cost + h.cost_usd }), { tokens: now?.tokens ?? 0, cost: now?.cost ?? 0 });
  const [buildClass, buildText] = buildLine(t);

  const open = el("button", { type: "button", className: live || (t && t.phase === "review") ? "primary" : "", textContent: t?.phase === "waiting_user" ? "답하러 가기" : live ? "지켜보기" : t && t.phase !== "idle" ? "결과 보기" : "일 맡기기" });
  open.addEventListener("click", () => busy(open, () => openRun(p.path)));
  const actions: HTMLElement[] = [open];
  // 팀이 멈춰 있고 빌드 방법이 있으면 여기서 바로 PC 빌드를 돌릴 수 있다
  if (!isRemote && t?.build && !live && (t.build.command || t.build.test)) {
    const run = el("button", { type: "button", textContent: "이 PC에서 빌드·테스트", disabled: !!t.pc_check?.running });
    run.addEventListener("click", () =>
      busy(run, async () => {
        const pending = t.phase === "review" && t.review.length ? `\n\n아직 반영하지 않은 파일이 ${t.review.length}개 있습니다. 반영하지 않은 변경은 이 PC의 프로젝트 폴더에 없습니다.` : "";
        const ok = await ask(`팀이 적은 명령을 이 PC의 프로젝트 폴더에서 실행합니다.\n\n${p.path}\n빌드: ${t.build!.command || "(없음)"}\n테스트: ${t.build!.test || "(없음)"}${pending}`, { title: "이 PC에서 빌드·테스트", kind: "warning" });
        if (!ok) return;
        try {
          p.team = await api.teamPcCheck(p.path);
        } catch (e) {
          setNote(errorText(e));
        }
        draw();
      }),
    );
    actions.push(run);
  }

  return el(
    "div",
    { className: `home-proj${live ? " live" : ""}` },
    el(
      "div",
      { className: "hp-main" },
      el("div", { className: "hp-top" }, el("strong", {}, baseName(p.path)), el("span", { className: `pill ${pill}` }, label), live && t?.started ? el("span", { className: "muted small num", dataset: { since: String(t.started) } }, since(t.started, null)) : null),
      el("div", { className: "hp-line" }, line),
      t && t.phase !== "idle" ? el("div", { className: "hp-goal muted small", title: t.goal }, t.goal) : null,
      el(
        "div",
        { className: "hp-facts muted small num" },
        el("span", {}, !now ? "이번 실행 없음" : now.tokens ? `이번 실행 토큰 ${shortCount(now.tokens)}` : "이번 실행 사용량 기록 없음"),
        el("span", {}, `${past.tokens ? `누적 토큰 ${shortCount(past.tokens)} · ` : ""}지난 실행 ${p.history.length}개`),
      ),
      el("div", { className: `hp-build small ${buildClass || "muted"}` }, el("span", { className: "muted" }, "빌드 "), buildText),
      buildTail(p),
    ),
    el("div", { className: "hp-actions" }, ...actions),
  );
}

/** 이 PC에서 빌드·테스트가 실패했으면 그 출력의 끝부분을 카드에서 바로 펼쳐 본다 */
function buildTail(p: Proj): HTMLElement | null {
  const pc = p.team?.pc_check;
  if (!pc || pc.running || !pc.tail) return null;
  const failed = pc.build_ok === false || pc.test_ok === false || pc.output_exists === false;
  if (!failed) return null;
  const k = key(p.path);
  const d = el(
    "details",
    { className: "hp-tail", open: openTails.has(k) },
    el("summary", {}, "실패 출력 보기"),
    el("pre", { className: "output" }, pc.tail),
    el("p", { className: "muted small" }, "실행 탭에서 '이어서 하기'를 누르면 이 출력이 리더에게 전해져 팀이 고칩니다."),
  );
  d.addEventListener("toggle", () => (d.open ? openTails.add(k) : openTails.delete(k)));
  return d;
}

/** 사이드바의 프로젝트마다 팀 상태 점을 붙인다: 일하는 중 · 답을 기다림 · 결과 확인 대기 */
function drawDots() {
  document.querySelectorAll<HTMLElement>("#project-tabs .pitem").forEach((item) => {
    item.querySelector(".pitem-state")?.remove();
    const t = projects.get(key(item.dataset.path ?? ""))?.team;
    if (!t) return;
    const kind = t.pending_setup || t.phase === "waiting_user" ? "ask" : t.phase === "running" ? "live" : crashOf(t) ? "bad" : t.phase === "review" ? "review" : "";
    if (!kind) return;
    const label = kind === "ask" ? "답을 기다림" : kind === "live" ? "팀이 일하는 중" : kind === "bad" ? "오류로 멈춤" : "결과 확인 대기";
    const dot = el("span", { className: `pitem-state ${kind}`, title: label });
    dot.setAttribute("role", "img");
    dot.setAttribute("aria-label", label);
    item.querySelector(".pitem-name")?.prepend(dot);
  });
}

function setNote(text: string) {
  const n = $("home-updated");
  n.textContent = text;
  n.className = "msg error";
}

// ---- 앱 상태 ----

interface Row {
  name: string;
  /** ok: 준비됨, bad: 이것 때문에 시작할 수 없음, off: 선택 사항이 꺼져 있음 */
  level: "ok" | "bad" | "off";
  label: string;
  detail: string;
  action?: { label: string; run: (b: HTMLButtonElement) => void };
}

function rows(): Row[] {
  const out: Row[] = [];
  const e = status.engine;
  out.push({
    name: "Docker",
    level: e?.reachable ? "ok" : "bad",
    label: e?.reachable ? "연결됨" : "연결 안 됨",
    detail: e?.reachable ? [e.version && `엔진 ${e.version}`, e.os].filter(Boolean).join(" · ") : "Docker Desktop을 설치하고 켜 주세요. 설치되어 있으면 팀을 시작할 때 앱이 켜고 기다립니다.",
    action: { label: "다시 확인", run: (b) => void busy(b, renderHome) },
  });
  if (isRemote) return out;

  const claude = status.creds?.items.find((c) => c.provider === "claude");
  out.push({
    name: "Claude 토큰",
    level: claude?.saved ? "ok" : "bad",
    label: claude?.saved ? "저장됨" : "없음",
    detail: claude?.saved ? `${claude.masked ?? ""}${claude.saved_at ? ` · ${when(claude.saved_at)}에 저장` : ""}` : "터미널에서 claude setup-token을 실행해 받은 값을 붙여 넣으세요.",
    // 없을 때는 붙여 넣는 칸을 바로 띄운다 (앱 설정을 찾아가지 않게)
    action: claude?.saved ? { label: "바꾸기", run: () => show("app") } : { label: "토큰 넣기", run: () => openWizard(2) },
  });
  const r = status.remote;
  out.push({
    name: "모바일 접속",
    level: r?.running ? "ok" : "off",
    label: r?.running ? "켜짐" : "꺼짐",
    detail: r?.running ? `${r.tailscale_url ?? r.local_url} · 등록한 기기 ${r.devices.length}대${r.tailscale_note ? ` · ${r.tailscale_note}` : ""}` : (r?.error ?? "켜 두면 폰 브라우저로 팀을 볼 수 있습니다 (선택)."),
    action: { label: "설정", run: () => show("app") },
  });
  const s = status.snapshot;
  if (s) out.push({ name: "환경 스냅샷", level: "ok", label: `${s.count}개`, detail: s.count ? `${formatBytes(s.bytes)} · ${s.dir}` : `아직 없음 · ${s.dir}`, action: { label: "위치 바꾸기", run: () => show("app") } });
  out.push(versionRow());
  return out;
}

// ---- 새 버전 확인 ----
// 누를 때만 GitHub에 묻는다. 앱이 스스로 접속하지 않는다.

const RELEASES = "https://github.com/qornwh/OrchestrationEditor/releases";
const LATEST_API = "https://api.github.com/repos/qornwh/OrchestrationEditor/releases/latest";

type Update = { kind: "idle" } | { kind: "latest" } | { kind: "new"; tag: string; url: string } | { kind: "error"; text: string };
let update: Update = { kind: "idle" };

/** "v0.2.0" 같은 태그가 지금 버전보다 새것인가 */
export function isNewer(tag: string, now: string): boolean {
  const nums = (v: string) => v.replace(/^v/i, "").split(/[.+-]/).map((n) => parseInt(n, 10) || 0);
  const [a, b] = [nums(tag), nums(now)];
  for (let i = 0; i < 3; i++) {
    if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) > (b[i] ?? 0);
  }
  return false;
}

async function checkUpdate() {
  try {
    const res = await fetch(LATEST_API, { headers: { Accept: "application/vnd.github+json" } });
    if (!res.ok) throw new Error(res.status === 403 || res.status === 429 ? "GitHub가 잠시 요청을 막았습니다. 조금 뒤에 다시 눌러 주세요." : `GitHub 응답 ${res.status}`);
    const body = (await res.json()) as { tag_name?: string; html_url?: string };
    const tag = body.tag_name ?? "";
    if (!tag) throw new Error("릴리스 정보를 읽지 못했습니다.");
    // 주소는 응답을 그대로 믿지 않고, 이 저장소의 릴리스 주소일 때만 쓴다
    const url = body.html_url?.startsWith(`${RELEASES}/`) ? body.html_url : RELEASES;
    update = isNewer(tag, status.version) ? { kind: "new", tag, url } : { kind: "latest" };
  } catch (e) {
    update = { kind: "error", text: e instanceof TypeError ? "인터넷에 연결할 수 없습니다." : errorText(e) };
  }
  draw();
}

/** 문제를 알릴 때 붙여 넣을 글. 토큰, 폴더 경로, 프로젝트 이름은 넣지 않는다 */
export function statusReport(): string {
  const e = status.engine;
  const list = [...projects.values()];
  const count = (f: (p: Proj) => boolean) => list.filter(f).length;
  const os = /Windows NT [\d.]+|Mac OS X [\d_.]+|Android [\d.]+|Linux/.exec(navigator.userAgent)?.[0] ?? "알 수 없음";
  const webview = /Edg\/([\d.]+)/.exec(navigator.userAgent)?.[1];
  return [
    `OrchestrationEditor ${status.version ? `v${status.version}` : "(버전 모름)"}`,
    `OS: ${os}${webview ? ` · WebView2 ${webview}` : ""}`,
    `Docker: ${e?.reachable ? ["연결됨", e.version && `엔진 ${e.version}`, e.os].filter(Boolean).join(" · ") : `연결 안 됨${e?.error ? ` (${e.error})` : ""}`}`,
    `Claude 토큰: ${status.creds?.items.find((c) => c.provider === "claude")?.saved ? "저장됨" : "없음"}`,
    `모바일 접속: ${status.remote?.running ? "켜짐" : "꺼짐"}`,
    `환경 스냅샷: ${status.snapshot ? `${status.snapshot.count}개` : "-"}`,
    `프로젝트: ${list.length}개 · 일하는 팀 ${count((p) => p.team?.phase === "running")} · 답을 기다림 ${count((p) => p.team?.phase === "waiting_user" || !!p.team?.pending_setup)} · 오류로 멈춤 ${count((p) => !!crashOf(p.team))}`,
  ].join("\n");
}

async function copyStatus(b: HTMLButtonElement) {
  const text = statusReport();
  let ok = true;
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    ok = false;
  }
  const old = "상태 복사";
  b.textContent = ok ? "복사했습니다" : "복사하지 못했습니다";
  window.setTimeout(() => (b.textContent = old), 2000);
}

function versionRow(): Row {
  const label = status.version ? `v${status.version}` : "-";
  const check = { label: "새 버전 확인", run: (b: HTMLButtonElement) => void busy(b, checkUpdate) };
  if (update.kind === "new") {
    const { tag, url } = update;
    return { name: "앱 버전", level: "off", label, detail: `새 버전 ${tag}이 나왔습니다. 설치 파일을 받아 실행하면 지금 것 위에 설치됩니다.`, action: { label: "받으러 가기", run: () => void openUrl(url) } };
  }
  if (update.kind === "latest") return { name: "앱 버전", level: "ok", label, detail: "최신 버전입니다.", action: check };
  if (update.kind === "error") return { name: "앱 버전", level: "ok", label, detail: `확인하지 못했습니다: ${update.text}`, action: { ...check, label: "다시 확인" } };
  return { name: "앱 버전", level: "ok", label, detail: "누를 때만 GitHub에서 새 버전을 확인합니다.", action: check };
}

function statusRow(r: Row): HTMLElement {
  const pill = r.level === "ok" ? "pill-ok" : r.level === "bad" ? "pill-bad" : "pill-muted";
  let btn: HTMLButtonElement | null = null;
  if (r.action) {
    btn = el("button", { type: "button", className: "link", textContent: r.action.label });
    btn.addEventListener("click", () => r.action!.run(btn!));
  }
  return el("div", { className: "status-row" }, el("strong", {}, r.name), el("span", { className: `pill ${pill}` }, r.label), el("span", { className: "muted small sr-detail", title: r.detail }, r.detail), btn);
}

/** 맨 위 한 줄: 바로 쓸 수 있는지, 무엇을 먼저 해야 하는지 */
function readyBanner(list: Row[], projs: Proj[]): HTMLElement {
  const todo: { text: string; label: string; run: () => void }[] = [];
  for (const r of list.filter((x) => x.level === "bad")) todo.push({ text: `${r.name}: ${r.detail}`, label: r.action?.label ?? "", run: () => r.action?.run(el("button")) });
  if (!isRemote && projs.length === 0) todo.push({ text: "프로젝트: 작업할 폴더를 열어 주세요.", label: "폴더 열기", run: () => $("project-add").click() });
  // 답을 기다리는 팀은 "일하는 중"에 다시 세지 않는다
  const live = projs.filter((p) => p.team?.phase === "running" && !p.team.pending_setup).length;
  const waiting = projs.filter((p) => p.team?.phase === "waiting_user" || p.team?.pending_setup).length;
  const crashed = projs.filter((p) => crashOf(p.team)).length;
  const review = projs.filter((p) => p.team?.phase === "review").length - projs.filter((p) => p.team?.phase === "review" && crashOf(p.team)).length;
  const parts = [live ? `팀 ${live}개가 일하는 중` : "", waiting ? `${waiting}개가 답을 기다림` : "", crashed ? `${crashed}개가 오류로 멈춤` : "", review ? `${review}개가 결과 확인을 기다림` : ""].filter(Boolean);
  if (todo.length === 0) {
    return el("div", { className: `home-banner ${waiting || review || crashed ? "warn" : "ok"}` }, el("strong", {}, parts.length ? parts.join(" · ") : "✓ 바로 쓸 수 있습니다"), parts.length ? null : el("span", { className: "muted" }, " 프로젝트를 골라 목표를 적으면 팀이 시작합니다."));
  }
  return el(
    "div",
    { className: "home-banner bad" },
    el("strong", {}, `먼저 ${todo.length}가지를 준비해 주세요`),
    el(
      "ul",
      {},
      ...todo.map((t) => {
        const b = el("button", { type: "button", className: "link", textContent: t.label });
        b.addEventListener("click", t.run);
        return el("li", {}, t.text, " ", t.label ? b : null);
      }),
    ),
    parts.length ? el("p", { className: "home-banner-also" }, parts.join(" · ")) : null,
  );
}

// ---- 그리기 ----

/** 왼쪽 아래의 사용량 한 줄 (어느 화면에서든 보인다) */
function drawSide() {
  const list = [...projects.values()];
  const sum = totals(list);
  const live = list.filter((p) => isLive(p.team)).length;
  const waiting = list.some((p) => p.team?.phase === "waiting_user" || p.team?.pending_setup);
  const side = $("side-usage");
  side.hidden = list.length === 0;
  side.classList.toggle("live", live > 0);
  side.classList.toggle("asking", waiting);
  side.replaceChildren(
    ...(live ? [el("span", { className: "side-live" }, waiting ? "● 답을 기다리는 팀이 있습니다" : `● 팀 ${live}개 일하는 중`)] : []),
    el("span", {}, sum.today.tokens ? `오늘 토큰 ${shortCount(sum.today.tokens)}` : "오늘 사용량 없음"),
  );
}

function draw() {
  drawSide();
  drawDots();
  if (current !== "home") return;
  const list = [...projects.values()];
  const sum = totals(list);
  const statusRows = rows();

  $("home-ready").replaceChildren(readyBanner(statusRows, list));
  $("home-projects").replaceChildren(
    ...(list.length
      ? // 일하는 팀이 맨 위로 오게 한다
        [...list].sort((a, b) => Number(isLive(b.team)) - Number(isLive(a.team))).map(projectCard)
      : [el("p", { className: "muted" }, "열린 프로젝트가 없습니다. 왼쪽 + 를 눌러 프로젝트 폴더를 여세요.")]),
  );
  const recent = recentRuns(list);
  $("home-recent-panel").hidden = recent.length === 0;
  $("home-recent").replaceChildren(...recent);
  $("home-usage").replaceChildren(
    stat("지금 도는 팀", sum.live, sum.live.runs ? `${sum.live.runs}개 실행 중` : "실행 중인 팀 없음", sum.live.runs > 0),
    stat("오늘", sum.today, `오늘 시작한 실행 ${sum.today.runs}개`),
    stat("최근 7일", sum.week, `실행 ${sum.week.runs}개`),
    stat("전체", sum.all, `실행 ${sum.all.runs}개`),
  );
  // 한도에 걸려 멈춘 팀이 있으면 언제 풀리는지 알려 준다
  const limited = list.filter((p) => p.team?.limit && !isLive(p.team));
  $("home-days").replaceChildren(...dayBars(list));
  $("home-limits").replaceChildren(...limited.map((p) => el("p", { className: "msg warn" }, `${baseName(p.path)}: ${limitText(p.team!.limit!, p.team!.ended)}. 풀린 뒤 '이어서 하기'를 누르면 멈춘 곳부터 이어 갑니다.`)));
  $("home-status").replaceChildren(...statusRows.map(statusRow));
  const upd = $("home-updated");
  upd.className = "muted small num";
  upd.textContent = loadedAt ? `${new Date(loadedAt).toLocaleTimeString("ko-KR", { hour: "2-digit", minute: "2-digit", second: "2-digit" })} 기준` : "";

  // 일하는 팀이 있으면 1초마다 지난 시간만 바꾼다
  const anyLive = list.some((p) => isLive(p.team));
  if (anyLive && ticker === undefined)
    ticker = window.setInterval(() => {
      if (current !== "home") return;
      document.querySelectorAll<HTMLElement>("#home-projects [data-since]").forEach((n) => (n.textContent = since(Number(n.dataset.since), null)));
    }, 1000);
  if (!anyLive && ticker !== undefined) {
    window.clearInterval(ticker);
    ticker = undefined;
  }
}

export function initHome() {
  const refresh = $<HTMLButtonElement>("home-refresh");
  refresh.addEventListener("click", () => busy(refresh, renderHome));
  $("side-usage").addEventListener("click", () => show("home"));
  const copy = $<HTMLButtonElement>("home-copy");
  copy.addEventListener("click", () => void copyStatus(copy));
  $("home-issue").addEventListener("click", () => void openUrl(`${RELEASES.replace(/releases$/, "issues")}/new`));
  document.addEventListener("tabs-rendered", drawDots);
  // 마법사에서 토큰을 넣거나 닫으면 준비 안내를 다시 읽는다
  document.addEventListener("setup-changed", () => void renderHome());

  // 팀이 일하는 동안: 상태가 바뀔 때마다 사용량과 카드가 저절로 바뀐다
  let queued = false;
  on<{ project: string; state: TeamState }>("team-state", (p) => {
    const proj = projects.get(key(p.project));
    if (!proj) return;
    const ended = isLive(proj.team) && !isLive(p.state);
    proj.team = p.state;
    loadedAt = Date.now();
    // 실행이 끝나거나 처음으로 돌아가면 지난 실행 목록이 바뀐다
    if (ended || p.state.phase === "idle") void api.teamHistory(proj.path).then((h) => ((proj.history = h), draw()), () => undefined);
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => {
      queued = false;
      draw();
    });
  });
  // 프로젝트를 열거나 닫으면 목록을 다시 읽는다
  document.addEventListener("project-changed", () => void loadProjects().then(draw));
  document.addEventListener("remote-resync", () => void loadProjects().then(draw));
}
