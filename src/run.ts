// 실행 탭: 계획 고르기 → 작업 실행(실시간 기록) → 결과 확인 → 고른 파일만 프로젝트에 반영.
import { listen } from "@tauri-apps/api/event";
import { ask } from "@tauri-apps/plugin-dialog";

import { api, errorText, type ChangedFile, type PlanView, type RunEvent, type TaskOutcome } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { current, state } from "./state";

let view: PlanView | null = null;
let running = new Set<string>();
/** 결과 패널에 보이는 작업 */
let shown: { task: string; outcome: TaskOutcome } | null = null;

const KIND_LABEL: Record<string, string> = { info: "앱", text: "Claude", tool: "도구", result: "보고", error: "오류" };

function projectPath() {
  return state.project?.path ?? null;
}

// ---- 계획 ----

export async function renderRun() {
  const path = projectPath();
  const select = $<HTMLSelectElement>("run-plan");
  if (!path) {
    select.replaceChildren();
    $("run-body").replaceChildren(el("p", { className: "muted small" }, "먼저 왼쪽에서 프로젝트를 여세요."));
    return;
  }
  try {
    const plans = await api.runPlans(path);
    const keep = select.value;
    select.replaceChildren(
      ...(plans.length
        ? plans.map((p) => el("option", { value: p.file, textContent: `${p.file} — ${p.problem ? "형식 오류" : `작업 ${p.tasks}개`}` }))
        : [el("option", { value: "", textContent: "계획 파일 없음" })]),
    );
    if (keep && plans.some((p) => p.file === keep)) select.value = keep;
    if (!select.value) {
      view = null;
      $("run-body").replaceChildren(
        el("div", { className: "kb-empty" },
          el("p", {}, "실행할 계획이 없습니다."),
          el("p", { className: "muted small" }, "프로젝트의 .orchestration/plans/ 폴더에 계획 파일(JSON)을 두면 여기에 나타납니다. 목표를 입력해 계획을 만드는 기능은 다음 단계입니다."),
        ),
      );
      return;
    }
    view = await api.runPlan(path, select.value);
    renderPlan();
  } catch (e) {
    setMsg("run-msg", errorText(e), "error");
  }
}

function renderPlan() {
  if (!view) return;
  const p = view.plan;
  const list = (items: string[]) => el("ul", { className: "tight" }, ...items.map((i) => el("li", {}, i)));
  const header = el(
    "div",
    { className: "panel" },
    el("div", { className: "muted small" }, "목표"),
    el("div", { className: "goal" }, p.goal),
    p.assumptions.length ? el("details", {}, el("summary", {}, `가정 ${p.assumptions.length}개`), list(p.assumptions)) : null,
    el("details", {}, el("summary", {}, `목표 완료 조건 ${p.goal_done.length}개`), list(p.goal_done)),
  );
  const cards = el("div", { className: "task-cards" }, ...p.tasks.map((t) => taskCard(t.id)));
  $("run-body").replaceChildren(header, cards);
}

function taskCard(id: string): HTMLElement {
  const t = view!.plan.tasks.find((x) => x.id === id)!;
  const st = view!.tasks.find((x) => x.id === id);
  const isRunning = running.has(id);
  const statePill = isRunning
    ? el("span", { className: "pill pill-unknown" }, "실행 중")
    : st?.state
      ? el("span", { className: st.state === "running" ? "pill pill-ok" : "pill pill-muted" }, `컨테이너 ${st.state}`)
      : el("span", { className: "pill pill-muted" }, "아직 안 함");

  const runBtn = el("button", { type: "button", className: "primary", textContent: st?.state ? "이어서 실행" : "실행", disabled: isRunning });
  runBtn.addEventListener("click", () => void runTask(id));
  const resultBtn = el("button", { type: "button", textContent: "결과 보기", disabled: !st?.state || isRunning });
  resultBtn.addEventListener("click", () => busy(resultBtn, () => showResult(id)));
  const discardBtn = el("button", { type: "button", className: "danger", textContent: "컨테이너 지우기", disabled: !st?.state || isRunning });
  discardBtn.addEventListener("click", () => busy(discardBtn, () => discard(id)));

  return el(
    "div",
    { className: `task-card${shown?.task === id ? " active" : ""}` },
    el("div", { className: "task-head" }, el("span", { className: "task-id mono" }, t.id), el("span", { className: "task-title" }, t.title), statePill),
    el(
      "div",
      { className: "task-meta" },
      el("span", { className: "tag team" }, t.role),
      t.deps.length ? el("span", { className: "muted small" }, `선행: ${t.deps.join(", ")}`) : el("span", { className: "muted small" }, "선행 없음"),
    ),
    el("div", { className: "owns" }, ...t.owns.map((o) => el("code", {}, o))),
    el("details", {}, el("summary", {}, `완료 조건 ${t.done.length}개`), el("ul", { className: "tight" }, ...t.done.map((d) => el("li", {}, d)))),
    el("div", { className: "task-actions" }, discardBtn, resultBtn, runBtn),
  );
}

// ---- 실행 ----

function logEvent(e: RunEvent) {
  const box = $("run-log");
  box.hidden = false;
  const atBottom = box.scrollTop + box.clientHeight >= box.scrollHeight - 20;
  box.append(
    el("div", { className: `log-line ${e.kind}` }, el("span", { className: "log-task mono" }, e.task), el("span", { className: "log-kind" }, KIND_LABEL[e.kind] ?? e.kind), el("span", { className: "log-text" }, e.text)),
  );
  if (atBottom) box.scrollTop = box.scrollHeight;
}

async function runTask(id: string) {
  const path = projectPath();
  if (!path || !view) return;
  running.add(id);
  renderPlan();
  setMsg("run-msg", `${id} 실행 중… 기록은 아래에 실시간으로 나옵니다`);
  try {
    const outcome = await api.runTask(path, view.file, id);
    shown = { task: id, outcome };
    setMsg("run-msg", `${id} 턴이 끝났습니다. 결과를 확인하고 반영할 파일을 고르세요`, "ok");
  } catch (e) {
    setMsg("run-msg", `${id} 실패: ${errorText(e)}`, "error");
  } finally {
    running.delete(id);
  }
  view = await api.runPlan(path, view.file);
  renderPlan();
  renderResult();
}

async function showResult(id: string) {
  const path = projectPath();
  if (!path || !view) return;
  try {
    shown = { task: id, outcome: await api.runDiff(path, view.file, id) };
    renderPlan();
    renderResult();
  } catch (e) {
    setMsg("run-msg", errorText(e), "error");
  }
}

async function discard(id: string) {
  if (!view) return;
  const ok = await ask(`${id} 작업 컨테이너와 작업 폴더를 지울까요? 프로젝트에 반영하지 않은 결과는 사라집니다.`, { title: "컨테이너 지우기", kind: "warning" });
  if (!ok) return;
  try {
    await api.runDiscard(view.file, id);
    if (shown?.task === id) shown = null;
    await renderRun();
    renderResult();
  } catch (e) {
    setMsg("run-msg", errorText(e), "error");
  }
}

// ---- 결과와 반영 ----

function renderResult() {
  const box = $("run-result");
  if (!shown) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  const o = shown.outcome;
  const checks = new Map<string, HTMLInputElement>();
  const row = (f: ChangedFile) => {
    const cb = el("input", { type: "checkbox", checked: f.owned && !f.protected, disabled: f.protected });
    checks.set(f.path, cb);
    const note = f.protected ? "보호 경로 — 반영 불가" : f.owned ? "" : "작업 범위 밖 — 확인 후 고르세요";
    return el(
      "label",
      { className: `file-row${f.owned ? "" : " outside"}` },
      cb,
      el("span", { className: `fstat s-${f.status}` }, f.status === "A" ? "추가" : f.status === "D" ? "삭제" : "수정"),
      el("span", { className: "mono" }, f.path),
      note ? el("span", { className: "muted small" }, note) : null,
    );
  };
  const apply = el("button", { type: "button", className: "primary", textContent: "고른 파일을 프로젝트에 반영" });
  apply.addEventListener("click", () =>
    busy(apply, async () => {
      const path = projectPath();
      if (!path || !view) return;
      const paths = [...checks].filter(([, cb]) => cb.checked).map(([p]) => p);
      if (paths.length === 0) return setMsg("run-apply-msg", "고른 파일이 없습니다", "error");
      const ok = await ask(`${paths.length}개 파일을 프로젝트 폴더에 반영할까요? 같은 경로의 기존 파일은 덮어씁니다.`, { title: "반영", kind: "warning" });
      if (!ok) return;
      try {
        const r = await api.runApply(path, view.file, o.task, paths);
        const skipped = r.skipped.map(([p, why]) => `${p} (${why})`).join(", ");
        setMsg("run-apply-msg", `${r.applied.length}개 반영${skipped ? ` · 건너뜀: ${skipped}` : ""}`, r.skipped.length ? "error" : "ok");
      } catch (e) {
        setMsg("run-apply-msg", errorText(e), "error");
      }
    }),
  );

  const parts: HTMLElement[] = [
    el("div", { className: "panel-head" }, el("h2", {}, `${o.task} 결과`), el("span", { className: "muted small mono" }, o.container)),
  ];
  if (o.report) parts.push(el("div", { className: "report" }, el("div", { className: "muted small" }, "Claude의 보고"), el("pre", { className: "report-text" }, o.report)));
  if (o.timed_out) parts.push(el("p", { className: "msg error" }, "시간 제한으로 출력 읽기를 멈췄습니다"));
  box.replaceChildren(
    ...parts,
    el("div", { className: "muted small" }, `바뀐 파일 ${o.files.length}개`),
    o.files.length ? el("div", { className: "file-list" }, ...o.files.map(row)) : el("p", { className: "muted small" }, "바뀐 파일이 없습니다"),
    el("details", {}, el("summary", {}, `diff 보기${o.diff_truncated ? " (일부만)" : ""}`), el("pre", { className: "output diff" }, o.diff || "(없음)")),
    el("div", { className: "savebar" }, apply, el("span", { id: "run-apply-msg", className: "msg", role: "status" })),
  );
}

export function initRun() {
  $("run-plan").addEventListener("change", () => void renderRun());
  const refresh = $<HTMLButtonElement>("run-refresh");
  refresh.addEventListener("click", () => busy(refresh, renderRun));
  void listen<RunEvent>("run-event", (e) => logEvent(e.payload));
  document.addEventListener("project-changed", () => {
    shown = null;
    $("run-log").replaceChildren();
    $("run-log").hidden = true;
    renderResult();
    if (current === "run") void renderRun();
  });
}
