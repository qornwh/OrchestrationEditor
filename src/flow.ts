// 실행 탭 왼쪽 아래의 "작업 흐름" 그림 (DAG).
//
// 대화 기록에서 누가 언제 무엇을 맡았고, 결과가 누구에게 넘어갔는지를 순서대로 그린다.
// - 세로줄(레인): 리더(고정) | 투입 순서대로 팀원 | 나. 같은 사람은 늘 같은 줄에 있어 "누가"가 바로 보인다.
// - 가로줄: 라운드마다 두 줄. 위는 리더의 결정(지시·질문·끝내기), 아래는 팀원들이 한 일.
// - 화살표: 리더 결정 → 맡은 일, 맡은 일(보고) → 다음 리더 결정, 팀원끼리 메시지(점선) → 받는 팀원의 다음 일,
//   사람이 한 말 → 다음 리더 결정.
// - 칸에 마우스를 올리면(또는 Tab으로 고르면) 맡은 일 전문, 보고 요약, 합친 파일이 보인다.
//   누르면 대화 기록의 해당 말로 이동한다.
import type { TeamState } from "./api";
import { el } from "./dom";

const LEADER = "리더";
const USER = "나";

/** 그림에 그릴 칸 하나 */
interface FlowNode {
  key: string;
  lane: number;
  row: number;
  who: string;
  label: string;
  /** 칸 둘째 줄 (상태나 라운드) */
  sub: string;
  /** ok | partial | failed | limit | working | waiting | pass | fail */
  status: string;
  /** 마우스를 올렸을 때 보여 줄 내용 */
  tip: { title: string; lines: [string, string][]; files: string[] };
  /** 누르면 이동할 대화 기록의 말 */
  msgId: number;
}

interface FlowEdge {
  from: string;
  to: string;
  /** direct(팀원끼리 메시지)는 점선 */
  kind: "assign" | "report" | "direct" | "user";
  color: string;
}

export interface FlowOptions {
  colorKey: (name: string) => string;
  roleOf: (name: string) => string;
  onPick: (msgId: number) => void;
}

const STATUS_TEXT: Record<string, string> = {
  ok: "마침",
  partial: "중간에 끊김 · 중간 저장",
  failed: "실패",
  limit: "사용량 한도로 멈춤",
  working: "일하는 중",
  waiting: "답을 기다림",
  pass: "최종 확인 통과",
  fail: "최종 확인 통과 못함",
};

const SHORT_STATUS: Record<string, string> = { ok: "마침", partial: "중간 저장", failed: "실패", limit: "한도로 멈춤", working: "일하는 중…", pass: "통과", fail: "통과 못함" };

const STATUS_MARK: Record<string, string> = { ok: "✓", partial: "◐", failed: "✕", limit: "⏸", working: "…", pass: "✓", fail: "✕" };

/** 칸 이름으로 쓸 글자 수. 넉넉히 두고, 그릴 때 칸 너비에 맞춰 줄인다 (fitLabels) */
const LABEL_CHARS = 60;
/** 칸 너비를 잴 수 없을 때(화면에 안 보일 때) 쓰는 글자 수 */
const LABEL_CHARS_UNSEEN = 12;

function cut(s: string, n: number) {
  const t = s.replace(/\s+/g, " ").trim();
  return t.length > n ? `${t.slice(0, n)}…` : t;
}

/** 대화 기록 → 칸과 화살표 */
function build(team: TeamState, opt: FlowOptions): { nodes: FlowNode[]; edges: FlowEdge[]; lanes: string[]; rounds: number[] } {
  const msgs = team.messages;
  const lanes = [LEADER, ...team.members.map((m) => m.name)];
  const laneOf = (name: string) => {
    let i = lanes.indexOf(name);
    if (i < 0) {
      lanes.push(name);
      i = lanes.length - 1;
    }
    return i;
  };
  const rounds = [...new Set(msgs.filter((m) => m.round > 0 && (m.kind === "assign" || m.kind === "question" || m.kind === "say")).map((m) => m.round))];
  // 리더가 지금 생각 중인 라운드는 아직 말이 없어도 칸을 만든다 ("생각하는 중")
  if (team.leader_working && team.round > 0 && !rounds.includes(team.round)) rounds.push(team.round);
  rounds.sort((a, b) => a - b);
  const rowOf = new Map(rounds.map((r, i) => [r, i * 2]));
  const nodes: FlowNode[] = [];
  const edges: FlowEdge[] = [];
  const leaderKey = (r: number) => `L${r}`;
  const nextLeader = (r: number) => rounds.find((x) => x > r);
  // 보고를 읽은 리더 차례: 보고 뒤에 처음 나온 리더의 말이 속한 라운드.
  // 팀원이 끝날 때마다 리더 차례가 오므로, 보고는 맡긴 라운드 바로 다음이 아니라 몇 차례 뒤에 닿을 수 있다
  const leaderAfter = (id: number) => {
    const m = msgs.find((x) => x.id > id && x.from === LEADER && (x.kind === "say" || x.kind === "assign" || x.kind === "question"));
    return m && rounds.includes(m.round) ? m.round : undefined;
  };

  for (const r of rounds) {
    const inRound = msgs.filter((m) => m.round === r);
    const say = inRound.find((m) => m.from === LEADER && m.kind === "say");
    const assigns = inRound.filter((m) => m.from === LEADER && m.kind === "assign" && m.to);
    const question = inRound.find((m) => m.kind === "question");
    const finalCheck = assigns.some((a) => inRound.some((v) => v.kind === "verdict" && v.from === a.to));
    const thinking = team.leader_working && r === team.round && !say && !assigns.length;
    const label = thinking ? "생각하는 중" : question ? "질문" : finalCheck ? "끝내기 → 확인" : assigns.length ? `지시 ${assigns.length}건` : "판단";
    nodes.push({
      key: leaderKey(r),
      lane: 0,
      row: rowOf.get(r)!,
      who: LEADER,
      label,
      sub: `라운드 ${r}`,
      status: question && team.phase === "waiting_user" && r === team.round ? "waiting" : thinking ? "working" : "ok",
      tip: {
        title: `리더 · 라운드 ${r}`,
        lines: [
          ...(say ? ([["판단", cut(say.text, 600)]] as [string, string][]) : []),
          ...(question ? ([["사람에게 질문", question.text]] as [string, string][]) : []),
          ...assigns.map((a) => [`→ ${a.to}`, cut(a.text, 200)] as [string, string]),
        ],
        files: [],
      },
      msgId: (say ?? assigns[0] ?? question)?.id ?? 0,
    });

    // 팀원이 한 일: 지시 하나 = 칸 하나. 같은 라운드에 같은 팀원이 낸 첫 보고·최종 확인 결과를 붙인다
    for (const a of assigns) {
      const who = a.to!;
      const report = inRound.find((m) => m.from === who && m.kind === "report" && m.id > a.id);
      const verdict = inRound.find((m) => m.from === who && m.kind === "verdict" && m.id > a.id);
      const member = team.members.find((m) => m.name === who);
      const status = verdict
        ? verdict.text.includes("못") ? "fail" : "pass"
        : report
          ? report.outcome ?? "ok"
          : member?.status === "working" && !msgs.some((m) => m.from === LEADER && m.kind === "assign" && m.to === who && m.id > a.id)
            ? "working"
            : "failed";
      const key = `T${r}:${who}`;
      nodes.push({
        key,
        lane: laneOf(who),
        row: rowOf.get(r)! + 1,
        who,
        label: verdict ? "최종 확인" : cut(a.text, LABEL_CHARS),
        sub: SHORT_STATUS[status] ?? status,
        status,
        tip: {
          title: `${who} · ${opt.roleOf(who)} · 라운드 ${r}`,
          lines: [
            ["맡은 일", a.text],
            ["상태", STATUS_TEXT[status] ?? status],
            ...(report ? ([["보고", cut(report.text, 500)]] as [string, string][]) : []),
            ...(report?.actions.length ? ([["실행한 명령", `${report.actions.length}개`]] as [string, string][]) : []),
          ],
          files: report?.files ?? [],
        },
        msgId: a.id,
      });
      edges.push({ from: leaderKey(r), to: key, kind: "assign", color: opt.colorKey(LEADER) });
      const next = report ? leaderAfter(report.id) : status === "working" ? undefined : nextLeader(r);
      if (next !== undefined) edges.push({ from: key, to: leaderKey(next), kind: "report", color: opt.colorKey(who) });
    }

    // 사람이 한 말 → 다음 리더 결정
    const users = inRound.filter((m) => m.from === USER && m.kind === "user");
    if (users.length && r > 0) {
      const key = `U${r}`;
      nodes.push({
        key,
        lane: laneOf(USER),
        row: rowOf.get(r)! + 1,
        who: USER,
        label: users.length > 1 ? `${users.length}번 말함` : cut(users[0].text, LABEL_CHARS),
        sub: "사람이 한 말",
        status: "ok",
        tip: { title: `나 · 라운드 ${r}`, lines: users.map((u) => ["한 말", u.text] as [string, string]), files: [] },
        msgId: users[0].id,
      });
      const next = nextLeader(r);
      if (next !== undefined) edges.push({ from: key, to: leaderKey(next), kind: "user", color: opt.colorKey(USER) });
    }
  }

  // 팀원끼리 메시지: 보낸 팀원의 그 라운드 일 → 받는 팀원의 다음 일 (점선)
  const has = new Set(nodes.map((n) => n.key));
  for (const m of msgs.filter((x) => x.kind === "direct" && x.to && x.to !== LEADER)) {
    const from = `T${m.round}:${m.from}`;
    const r2 = rounds.find((r) => r > m.round && has.has(`T${r}:${m.to}`));
    if (has.has(from) && r2 !== undefined) edges.push({ from, to: `T${r2}:${m.to}`, kind: "direct", color: opt.colorKey(m.from) });
  }
  return { nodes, edges, lanes, rounds };
}

// ---- 그리기 ----

const NS = "http://www.w3.org/2000/svg";
function svg<K extends keyof SVGElementTagNameMap>(tag: K, attrs: Record<string, string | number>, ...children: (SVGElement | string)[]): SVGElementTagNameMap[K] {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, String(v));
  for (const c of children) e.append(c);
  return e;
}

const GUTTER = 44;
/** 레인 너비: 자리가 좁으면 LANE_W로 두고 가로로 스크롤하고, 남으면 MAX_LANE_W까지 넓힌다 */
const LANE_W = 136;
const MAX_LANE_W = 320;
const NODE_W = 120;
/** 세로 스크롤 막대가 생겨도 레인 너비가 바뀌지 않게 비워 두는 자리 */
const SCROLLBAR = 18;
const NODE_H = 38;
const ROW_H = 62;
const HEAD_H = 34;

/** `box`에 작업 흐름 그림을 그린다. 스크롤 위치는 가능하면 유지하고, 맨 아래였으면 새 줄을 따라간다. */
export function drawFlow(box: HTMLElement, team: TeamState, opt: FlowOptions) {
  const { nodes, edges, lanes, rounds } = build(team, opt);
  const scroller = box.querySelector<HTMLElement>(".flow-scroll");
  const prev = scroller ? { top: scroller.scrollTop, left: scroller.scrollLeft, atBottom: scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 30 } : null;

  const head = el(
    "div",
    { className: "panel-title" },
    el("h2", {}, "작업 흐름"),
    el("span", { className: "flow-legend muted small" }, el("span", { className: "lg lg-ok" }, "마침"), el("span", { className: "lg lg-partial" }, "중간 저장"), el("span", { className: "lg lg-failed" }, "실패"), el("span", { className: "lg lg-limit" }, "한도"), el("span", { className: "lg lg-direct" }, "팀원끼리 메시지")),
  );
  if (!nodes.length) {
    box.replaceChildren(head, el("p", { className: "muted small" }, "리더가 첫 일을 맡기면 누가 무엇을 했는지 순서대로 그려집니다."));
    return;
  }

  // 자리가 남으면 레인을 넓혀 칸의 글자를 더 보여 준다 (칸을 크게 볼 때 특히)
  const cs = getComputedStyle(box);
  const room = box.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight) - SCROLLBAR - GUTTER;
  const laneW = Math.floor(Math.max(LANE_W, Math.min(MAX_LANE_W, room / lanes.length)));
  const nodeW = laneW - (LANE_W - NODE_W);
  const width = GUTTER + lanes.length * laneW;
  const height = HEAD_H + rounds.length * 2 * ROW_H;
  const pos = new Map(nodes.map((n) => [n.key, { x: GUTTER + n.lane * laneW + (laneW - nodeW) / 2, y: HEAD_H + n.row * ROW_H + (ROW_H - NODE_H) / 2 }]));

  const root = svg("svg", { width, height, viewBox: `0 0 ${width} ${height}`, class: "flow-svg", role: "img", "aria-label": "작업 흐름: 라운드별로 리더의 결정과 팀원이 한 일" });
  root.append(
    svg(
      "defs",
      {},
      svg("marker", { id: "flow-arrow", viewBox: "0 0 10 10", refX: 9, refY: 5, markerWidth: 7, markerHeight: 7, orient: "auto-start-reverse" }, svg("path", { d: "M0,0 L10,5 L0,10 z", class: "flow-arrowhead" })),
    ),
  );

  // 레인 머리글과 세로 안내선
  lanes.forEach((name, i) => {
    const x = GUTTER + i * laneW;
    const g = svg("g", { class: `c-${opt.colorKey(name)}` });
    if (i % 2 === 1) g.append(svg("rect", { x, y: 0, width: laneW, height, class: "flow-lane" }));
    g.append(svg("circle", { cx: x + 14, cy: HEAD_H / 2, r: 5, class: "flow-dot" }));
    const t = svg("text", { x: x + 24, y: HEAD_H / 2 + 4, class: "flow-lane-name" }, cut(name === LEADER ? "리더 · 고정" : name, laneW >= 200 ? 18 : 9));
    g.append(t, svg("title", {}, `${name} · ${opt.roleOf(name)}`));
    root.append(g);
  });
  // 라운드 머리글
  rounds.forEach((r, i) => {
    const y = HEAD_H + i * 2 * ROW_H;
    root.append(svg("line", { x1: 0, x2: width, y1: y, y2: y, class: "flow-round-line" }), svg("text", { x: 8, y: y + ROW_H / 2 + 4, class: "flow-round" }, r > team.max_rounds ? "끝" : `R${r}`)); // 라운드를 다 쓴 뒤의 마무리 판단 줄
  });

  // 화살표 (칸 아래 가운데 → 칸 위 가운데, 부드러운 곡선)
  for (const e of edges) {
    const a = pos.get(e.from);
    const b = pos.get(e.to);
    if (!a || !b) continue;
    const x1 = a.x + nodeW / 2;
    const y1 = a.y + NODE_H;
    const x2 = b.x + nodeW / 2;
    const y2 = b.y - 2;
    const bend = Math.max(18, (y2 - y1) / 2);
    root.append(svg("path", { d: `M${x1},${y1} C${x1},${y1 + bend} ${x2},${y2 - bend} ${x2},${y2}`, class: `flow-edge e-${e.kind} c-${e.color}`, "marker-end": "url(#flow-arrow)" }));
  }

  // 칸
  const tip = el("div", { className: "flow-tip", role: "tooltip" });
  tip.hidden = true;
  for (const n of nodes) {
    const p = pos.get(n.key)!;
    const g = svg("g", { class: `flow-node c-${opt.colorKey(n.who)} s-${n.status}`, tabindex: 0, role: "button", "aria-label": `${n.tip.title}: ${n.label}` });
    g.append(
      svg("rect", { x: p.x, y: p.y, width: nodeW, height: NODE_H, rx: 7, class: "flow-box" }),
      svg("rect", { x: p.x, y: p.y, width: 4, height: NODE_H, rx: 2, class: "flow-bar" }),
      // 글자 수로 자른 이름도 한글은 칸보다 길 수 있다 → 아래 fitLabels에서 칸 너비에 맞춰 다시 줄인다
      svg("text", { x: p.x + 11, y: p.y + 16, class: "flow-label", "data-max": nodeW - (STATUS_MARK[n.status] ? 30 : 16) }, n.label),
      svg("text", { x: p.x + 11, y: p.y + 30, class: "flow-sub", "data-max": nodeW - 16 }, n.sub),
    );
    const mark = STATUS_MARK[n.status];
    if (mark) g.append(svg("text", { x: p.x + nodeW - 8, y: p.y + 16, class: "flow-mark", "text-anchor": "end" }, mark));
    const show = () => {
      tip.replaceChildren(
        el("strong", {}, n.tip.title),
        ...n.tip.lines.map(([k, v]) => el("div", { className: "ft-row" }, el("span", { className: "ft-k" }, k), el("span", { className: "ft-v" }, v))),
        ...(n.tip.files.length ? [el("div", { className: "ft-row" }, el("span", { className: "ft-k" }, `합친 파일 ${n.tip.files.length}개`), el("span", { className: "ft-v mono" }, n.tip.files.slice(0, 8).join("\n") + (n.tip.files.length > 8 ? "\n…" : "")))] : []),
        el("div", { className: "ft-hint muted" }, "누르면 대화 기록의 이 부분으로 이동합니다"),
      );
      tip.hidden = false;
      // 칸 오른쪽(자리가 없으면 왼쪽)에 띄운다. 좌표는 스크롤 영역 기준
      const sc = box.querySelector<HTMLElement>(".flow-scroll")!;
      const right = p.x + nodeW + 10;
      const left = right + 300 > Math.max(sc.clientWidth + sc.scrollLeft, width) ? Math.max(4, p.x - 310) : right;
      tip.style.left = `${left - sc.scrollLeft}px`;
      tip.style.top = `${Math.min(Math.max(4, p.y - sc.scrollTop), Math.max(4, sc.clientHeight - 60))}px`;
    };
    const hide = () => (tip.hidden = true);
    g.addEventListener("mouseenter", show);
    g.addEventListener("focus", show);
    g.addEventListener("mouseleave", hide);
    g.addEventListener("blur", hide);
    const pick = () => n.msgId && opt.onPick(n.msgId);
    g.addEventListener("click", pick);
    g.addEventListener("keydown", (ev) => {
      if ((ev as KeyboardEvent).key === "Enter" || (ev as KeyboardEvent).key === " ") {
        ev.preventDefault();
        pick();
      }
    });
    root.append(g);
  }

  const scroll = el("div", { className: "flow-scroll" }, root);
  box.replaceChildren(head, el("div", { className: "flow-wrap" }, scroll, tip));
  fitLabels(root);
  if (prev) {
    scroll.scrollLeft = prev.left;
    scroll.scrollTop = prev.atBottom ? scroll.scrollHeight : prev.top;
  } else {
    scroll.scrollTop = scroll.scrollHeight;
  }
}

/** 칸 안의 글자가 칸 밖으로 나가 옆 칸과 겹치지 않게, 실제 그려진 폭을 재서 "…"로 줄인다.
 *  화면에 보이지 않을 때(폭 0)는 잴 수 없어 글자 수로만 줄인다. */
function fitLabels(root: SVGSVGElement) {
  for (const t of root.querySelectorAll<SVGTextElement>("text[data-max]")) {
    const max = Number(t.dataset.max);
    const full = t.textContent ?? "";
    const len = t.getComputedTextLength();
    const set = (k: number) => (t.textContent = full.slice(0, k).trimEnd() + "…");
    if (len === 0) {
      // 잴 수 없으면 글자 수로만 줄여 둔다. 보이게 되면 다시 그린다
      if (full.length > LABEL_CHARS_UNSEEN) set(LABEL_CHARS_UNSEEN);
      continue;
    }
    if (!max || len <= max) continue;
    // 평균 글자 폭으로 어림한 뒤, 한 글자씩 맞춘다
    let n = Math.max(1, Math.min(full.length - 1, Math.floor((full.length * max) / len)));
    set(n);
    while (n > 1 && t.getComputedTextLength() > max) set(--n);
    while (n < full.length - 1) {
      set(n + 1);
      if (t.getComputedTextLength() > max) {
        set(n);
        break;
      }
      n++;
    }
    // 줄인 이름의 전체 글자는 마우스를 올리면 보이게 한다
    if (!t.querySelector("title")) t.append(svg("title", {}, full));
  }
}
