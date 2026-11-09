// 지식 탭: 문서 목록, 편집, 파일 가져오기(끌어다 놓기 포함) (기획서 8장, 20.3).
import { ask, open } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";

import { api, errorText, type DocMeta, type DocMode, type DocScope, type DocSummary, type KbOverview } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { current, state } from "./state";

const MODES: { mode: DocMode; label: string; short: string; desc: string }[] = [
  {
    mode: "always",
    label: "항상 지킬 규칙",
    short: "규칙",
    desc: "짧고 늘 지켜야 하는 것. 모든 세션 시작 때 에이전트가 읽습니다 (코딩 규칙, 금지 사항).",
  },
  {
    mode: "skill",
    label: "작업 절차",
    short: "절차",
    desc: "특정 작업을 할 때만 필요한 순서. 관련 작업일 때 꺼내 봅니다 (배포 순서, 마이그레이션 방법).",
  },
  {
    mode: "reference",
    label: "참고 자료",
    short: "참고",
    desc: "길거나 가끔 보는 자료. 에이전트가 필요할 때 검색해 읽습니다 (명세서, 매뉴얼, PDF).",
  },
];

const SCOPE_LABEL: Record<DocScope, string> = { team: "팀", personal: "개인" };

let overview: KbOverview | null = null;
/** 편집 중인 문서. id가 null이면 새 문서 */
let editing: { id: string | null; scope: DocScope; fromScope: DocScope | null; meta: DocMeta; body: string } | null = null;
let dirty = false;

const today = () => new Date().toISOString().slice(0, 10);

function projectPath(): string | null {
  return state.project?.path ?? null;
}

// ---- 목록 ----

export async function renderKnowledge() {
  const path = projectPath();
  const list = $("kb-list");
  if (!path) {
    overview = null;
    list.replaceChildren(el("p", { className: "muted small" }, "먼저 왼쪽에서 프로젝트를 여세요."));
    renderEditor();
    return;
  }
  try {
    overview = await api.kbList(path);
  } catch (e) {
    setMsg("kb-msg", errorText(e), "error");
    return;
  }
  renderSummary();
  renderList();
  renderEditor();
}

function renderSummary() {
  if (!overview) return;
  const o = overview;
  const team = o.docs.filter((d) => d.scope === "team").length;
  const personal = o.docs.length - team;
  $("kb-summary").textContent = `팀 문서 ${team}개 · 개인 문서 ${personal}개`;
  const budget = $("kb-budget");
  const over = o.always_tokens > o.always_budget;
  budget.className = `budget${over ? " over" : ""}`;
  const pct = Math.min(100, Math.round((o.always_tokens / o.always_budget) * 100));
  const fill = el("span", { className: "fill" });
  fill.style.width = `${pct}%`;
  const parts: HTMLElement[] = [
    el("span", {}, `항상 지킬 규칙 분량 약 ${o.always_tokens.toLocaleString()} / ${o.always_budget.toLocaleString()} 토큰`),
    el("span", { className: "bar" }, fill),
  ];
  if (over) parts.push(el("span", { className: "budget-note" }, "너무 깁니다. 일부를 '참고 자료'로 바꾸세요. 매 세션마다 읽혀 비용이 늘어납니다."));
  budget.replaceChildren(...parts);
}

function renderList() {
  const list = $("kb-list");
  if (!overview) return;
  if (overview.docs.length === 0) {
    list.replaceChildren(
      el(
        "div",
        { className: "kb-empty" },
        el("p", {}, "아직 문서가 없습니다."),
        el("p", { className: "muted small" }, "‘새 문서’로 직접 쓰거나, PDF·Word·txt·md 파일을 이 화면에 끌어다 놓으세요."),
      ),
    );
    return;
  }
  list.replaceChildren(
    ...MODES.map(({ mode, label }) => {
      const docs = overview!.docs.filter((d) => d.meta.mode === mode);
      return el(
        "div",
        { className: "kb-group" },
        el("div", { className: "kb-group-head" }, el("span", {}, label), el("span", { className: "muted" }, String(docs.length))),
        ...(docs.length ? docs.map(docItem) : [el("div", { className: "kb-none" }, "없음")]),
      );
    }),
  );
}

function docItem(d: DocSummary): HTMLElement {
  const active = editing && editing.id === d.id && (editing.fromScope ?? editing.scope) === d.scope;
  const tags = [
    el("span", { className: `tag ${d.scope}` }, SCOPE_LABEL[d.scope]),
    d.has_source ? el("span", { className: "tag" }, "원본") : null,
    d.stale ? el("span", { className: "tag warn", title: "기준일이 없거나 180일보다 오래됐습니다" }, "최신성 미확인") : null,
    d.problem ? el("span", { className: "tag bad", title: d.problem }, "머리말 오류") : null,
  ];
  const item = el(
    "button",
    { type: "button", className: `kb-item${active ? " active" : ""}`, title: d.path },
    el("span", { className: "kb-title" }, d.meta.title),
    el(
      "span",
      { className: "kb-sub" },
      ...tags,
      el("span", { className: "muted" }, d.meta.roles.length ? d.meta.roles.join(", ") : "모든 역할"),
      el("span", { className: "muted" }, `약 ${d.tokens.toLocaleString()} 토큰`),
    ),
  );
  item.addEventListener("click", () => void openDoc(d.scope, d.id));
  return item;
}

// ---- 편집 ----

async function confirmDiscard(): Promise<boolean> {
  if (!dirty) return true;
  return ask("저장하지 않은 변경이 있습니다. 버리고 넘어갈까요?", { title: "지식", kind: "warning" });
}

async function openDoc(scope: DocScope, id: string) {
  const path = projectPath();
  if (!path || !(await confirmDiscard())) return;
  try {
    const doc = await api.kbGet(path, scope, id);
    editing = { id: doc.id, scope: doc.scope, fromScope: doc.scope, meta: doc.meta, body: doc.body };
    dirty = false;
    setMsg("kb-msg", "");
    renderList();
    renderEditor();
  } catch (e) {
    setMsg("kb-msg", errorText(e), "error");
  }
}

async function newDoc() {
  if (!(await confirmDiscard())) return;
  editing = {
    id: null,
    scope: "team",
    fromScope: null,
    meta: { title: "", mode: "always", roles: [], description: "", as_of: today(), source: "" },
    body: "",
  };
  dirty = false;
  setMsg("kb-msg", "");
  renderList();
  renderEditor();
  $<HTMLInputElement>("kb-f-title")?.focus();
}

function field(label: string, control: HTMLElement, hint?: string): HTMLElement {
  return el("div", { className: "field" }, el("div", { className: "field-label" }, el("label", { htmlFor: control.id }, label)), control, hint ? el("div", { className: "hint" }, hint) : null);
}

function renderEditor() {
  const box = $("kb-editor");
  if (!editing) {
    box.replaceChildren(
      el(
        "div",
        { className: "kb-help" },
        el("h2", {}, "문서를 넣는 세 가지 방식"),
        ...MODES.map((m) => el("div", { className: "kb-help-row" }, el("strong", {}, m.label), el("span", { className: "muted" }, m.desc))),
        el(
          "p",
          { className: "muted small" },
          "팀 문서는 저장소의 .orchestration/docs/에 저장돼 git으로 공유되고, 개인 문서는 이 PC에만 저장됩니다. 실행할 때 모든 작업 컨테이너가 /docs에서 읽기 전용으로 봅니다.",
        ),
      ),
    );
    return;
  }
  const e = editing;
  const touch = () => { dirty = true; };

  const title = el("input", { id: "kb-f-title", type: "text", value: e.meta.title, placeholder: "예: 코딩 규칙" });
  title.addEventListener("input", () => { e.meta.title = title.value; touch(); });

  const modes = el(
    "div",
    { className: "mode-cards" },
    ...MODES.map((m) => {
      const radio = el("input", { type: "radio", name: "kb-mode", value: m.mode, checked: e.meta.mode === m.mode });
      radio.addEventListener("change", () => { e.meta.mode = m.mode; touch(); });
      return el("label", { className: "mode-card" }, radio, el("span", { className: "mode-text" }, el("strong", {}, m.label), el("span", { className: "muted small" }, m.desc)));
    }),
  );
  modes.setAttribute("role", "radiogroup");

  const roleNames = state.project?.settings.roles.map((r) => r.name).filter(Boolean) ?? [];
  const roles = el(
    "div",
    { className: "checks" },
    ...(roleNames.length
      ? roleNames.map((name) => {
          const cb = el("input", { type: "checkbox", checked: e.meta.roles.includes(name) });
          cb.addEventListener("change", () => {
            e.meta.roles = cb.checked ? [...e.meta.roles, name] : e.meta.roles.filter((r) => r !== name);
            touch();
          });
          return el("label", { className: "check" }, cb, name);
        })
      : [el("span", { className: "muted small" }, "프로젝트 설정에 역할이 없습니다")]),
  );

  const scope = el(
    "select",
    { id: "kb-f-scope" },
    el("option", { value: "team", textContent: "팀 문서 (저장소에 저장, git으로 공유)" }),
    el("option", { value: "personal", textContent: "개인 문서 (이 PC에만 저장)" }),
  );
  scope.value = e.scope;
  scope.addEventListener("change", () => { e.scope = scope.value as DocScope; touch(); });

  const asOf = el("input", { id: "kb-f-asof", type: "date", value: e.meta.as_of });
  asOf.addEventListener("input", () => { e.meta.as_of = asOf.value; touch(); });
  const source = el("input", { id: "kb-f-source", type: "text", value: e.meta.source, placeholder: "예: 사내 위키, spec.pdf" });
  source.addEventListener("input", () => { e.meta.source = source.value; touch(); });
  const desc = el("input", { id: "kb-f-desc", type: "text", value: e.meta.description, placeholder: "한 줄 요약 (에이전트가 문서를 고를 때 봅니다)" });
  desc.addEventListener("input", () => { e.meta.description = desc.value; touch(); });

  const body = el("textarea", { id: "kb-f-body", className: "kb-body", value: e.body, spellcheck: false, placeholder: "Markdown으로 쓰세요.\n\n# 예시\n- API 오류는 RFC 9457 형식으로 응답한다\n- DB 마이그레이션 파일은 수정하지 않는다" });
  body.addEventListener("input", () => { e.body = body.value; touch(); });

  const save = el("button", { type: "button", className: "primary", textContent: e.id ? "저장" : "만들기" });
  save.addEventListener("click", () => busy(save, saveDoc));
  const del = el("button", { type: "button", className: "danger", textContent: "삭제" });
  del.hidden = !e.id;
  del.addEventListener("click", () => busy(del, deleteDoc));

  box.replaceChildren(
    el("div", { className: "kb-editor-head" }, el("h2", {}, e.id ? "문서 편집" : "새 문서"), el("div", { className: "head-actions" }, del, save)),
    field("제목", title),
    el("div", { className: "field" }, el("div", { className: "field-label" }, el("span", { className: "label-text" }, "방식")), modes),
    el("div", { className: "field" }, el("div", { className: "field-label" }, el("span", { className: "label-text" }, "받을 역할")), roles, el("div", { className: "hint" }, "아무것도 고르지 않으면 모든 역할이 받습니다")),
    el("div", { className: "grid3" }, field("위치", scope), field("기준일", asOf, "오래되면 '최신성 미확인'으로 표시"), field("출처", source)),
    field("요약", desc),
    field("본문", body),
  );
}

async function saveDoc() {
  const path = projectPath();
  if (!path || !editing) return;
  const e = editing;
  try {
    const doc = await api.kbSave(path, e.scope, e.id, e.fromScope, e.meta, e.body);
    editing = { id: doc.id, scope: doc.scope, fromScope: doc.scope, meta: doc.meta, body: doc.body };
    dirty = false;
    overview = await api.kbList(path);
    renderSummary();
    renderList();
    renderEditor();
    setMsg("kb-msg", `저장했습니다 · ${doc.id}.md`, "ok");
  } catch (err) {
    setMsg("kb-msg", errorText(err), "error");
  }
}

async function deleteDoc() {
  const path = projectPath();
  if (!path || !editing?.id) return;
  const e = editing;
  const ok = await ask(`'${e.meta.title}' 문서를 지울까요? 원본 파일(_source)도 함께 지워지며 되돌릴 수 없습니다.`, { title: "문서 삭제", kind: "warning" });
  if (!ok) return;
  try {
    await api.kbDelete(path, e.fromScope ?? e.scope, e.id!);
    editing = null;
    dirty = false;
    await renderKnowledge();
    setMsg("kb-msg", "삭제했습니다", "ok");
  } catch (err) {
    setMsg("kb-msg", errorText(err), "error");
  }
}

// ---- 가져오기 ----

async function importFiles(files: string[]) {
  const path = projectPath();
  if (!path || files.length === 0) return;
  const scope = $<HTMLSelectElement>("kb-import-scope").value as DocScope;
  setMsg("kb-msg", `${files.length}개 파일을 가져오는 중…`);
  try {
    const r = await api.kbImport(path, scope, files);
    const parts = [`${r.imported.length}개 가져옴`];
    if (r.failed.length) parts.push(`${r.failed.length}개 실패: ${r.failed.map(([f, why]) => `${f} (${why})`).join(", ")}`);
    setMsg("kb-msg", parts.join(" · "), r.failed.length ? "error" : "ok");
    overview = await api.kbList(path);
    renderSummary();
    renderList();
    if (r.imported.length === 1) await openDoc(r.imported[0].scope, r.imported[0].id);
  } catch (e) {
    setMsg("kb-msg", errorText(e), "error");
  }
}

async function pickFiles() {
  const picked = await open({
    multiple: true,
    title: "문서 가져오기",
    filters: [{ name: "문서", extensions: overview?.supported ?? ["md", "txt", "pdf", "docx"] }],
  });
  const files = Array.isArray(picked) ? picked : typeof picked === "string" ? [picked] : [];
  await importFiles(files);
}

export function initKnowledge() {
  $("kb-new").addEventListener("click", () => void newDoc());
  const imp = $<HTMLButtonElement>("kb-import");
  imp.addEventListener("click", () => busy(imp, pickFiles));
  document.addEventListener("project-changed", () => {
    editing = null;
    dirty = false;
    if (current === "knowledge") void renderKnowledge();
  });

  // 파일을 창에 끌어다 놓으면 지식 탭일 때만 가져온다
  const drop = $("kb-drop");
  void getCurrentWebview().onDragDropEvent((event) => {
    if (current !== "knowledge" || !projectPath()) return;
    const p = event.payload;
    if (p.type === "enter" || p.type === "over") drop.hidden = false;
    else if (p.type === "leave") drop.hidden = true;
    else if (p.type === "drop") {
      drop.hidden = true;
      void importFiles(p.paths);
    }
  });
}
