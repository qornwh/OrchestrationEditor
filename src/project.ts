// 프로젝트 설정 화면: 폼 탭과 원문(TOML) 탭 (기획서 20.4).
import { open } from "@tauri-apps/plugin-dialog";

import { api, errorText, type ProjectSettings, type Provider, type ProjectView, type Role } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { current, show, state } from "./state";

type Tab = "form" | "raw";
let tab: Tab = "form";
/** 화면에서 고치는 중인 값 (저장 전) */
let draft: ProjectSettings | null = null;

interface FieldSpec {
  field: string;
  label: string;
  kind: "text" | "lines" | "number" | "merge";
  placeholder?: string;
  hint?: string;
}

interface SectionSpec {
  title: string;
  desc?: string;
  fields: FieldSpec[];
}

const SECTIONS: SectionSpec[] = [
  {
    title: "기본",
    fields: [{ field: "project.name", label: "프로젝트 이름", kind: "text", placeholder: "shop-api" }],
  },
  {
    title: "실행 환경",
    desc: "작업 컨테이너를 만들 때 쓰는 값입니다. 이미지를 비워 두면 앱 기본 개발 이미지를 씁니다.",
    fields: [
      {
        field: "environment.image",
        label: "이미지",
        kind: "text",
        placeholder: "예: python:3.12@sha256:…",
        hint: "비워 두면 앱 기본 개발 이미지를 씁니다. 적을 때는 digest(@sha256:…)로 고정해야 합니다",
      },
      {
        field: "environment.network",
        label: "네트워크 허용 목록",
        kind: "lines",
        placeholder: "예: pypi.org",
        hint: "한 줄에 호스트 이름 하나",
      },
      { field: "environment.memory", label: "메모리", kind: "text", placeholder: "4GiB" },
      { field: "environment.cpus", label: "CPU", kind: "number" },
    ],
  },
  {
    title: "규칙",
    fields: [
      {
        field: "policy.protected",
        label: "보호 경로",
        kind: "lines",
        placeholder: "migrations/**",
        hint: "에이전트가 고치지 못하는 경로. 한 줄에 하나. .orchestration/**는 항상 포함됩니다",
      },
      { field: "policy.merge", label: "결과 반영 방식", kind: "merge" },
    ],
  },
];

const PROVIDERS: Provider[] = ["claude", "codex", "gemini", "grok"];

// ---- 값 읽고 쓰기 ----

function getPath(s: ProjectSettings, field: string): unknown {
  return field.split(".").reduce<unknown>((o, k) => (o as Record<string, unknown>)?.[k], s);
}

function setPath(s: ProjectSettings, field: string, value: unknown) {
  const keys = field.split(".");
  const last = keys.pop()!;
  const parent = keys.reduce<Record<string, unknown>>((o, k) => o[k] as Record<string, unknown>, s as unknown as Record<string, unknown>);
  parent[last] = value;
}

function unconfirmed(): string[] {
  if (!draft) return [];
  draft.meta ??= { unconfirmed: [] };
  return draft.meta.unconfirmed;
}

function confirmField(field: string) {
  if (!draft?.meta) return;
  draft.meta.unconfirmed = draft.meta.unconfirmed.filter((f) => f !== field);
  document.querySelectorAll(`[data-badge="${field}"]`).forEach((b) => b.remove());
}

// ---- 폼 그리기 ----

function badge(field: string): HTMLElement | null {
  if (!unconfirmed().includes(field)) return null;
  const confirm = el("button", { type: "button", className: "link", textContent: "확인" });
  confirm.addEventListener("click", () => confirmField(field));
  return el("span", { className: "auto-badge", dataset: { badge: field } }, "자동 감지 · ", confirm);
}

function input(spec: FieldSpec, s: ProjectSettings): HTMLElement {
  const id = `f-${spec.field.replace(".", "-")}`;
  const value = getPath(s, spec.field);
  let control: HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement;
  if (spec.kind === "lines") {
    control = el("textarea", { id, rows: 3, value: (value as string[]).join("\n"), placeholder: spec.placeholder ?? "" });
    control.addEventListener("input", () =>
      setPath(draft!, spec.field, (control as HTMLTextAreaElement).value.split("\n").map((l) => l.trim()).filter(Boolean)),
    );
  } else if (spec.kind === "number") {
    control = el("input", { id, type: "number", min: "0.5", max: "64", step: "0.5", value: String(value) });
    control.addEventListener("input", () => setPath(draft!, spec.field, Number((control as HTMLInputElement).value)));
  } else if (spec.kind === "merge") {
    control = el(
      "select",
      { id },
      el("option", { value: "branch", textContent: "새 브랜치로 남기기 (권장)" }),
      el("option", { value: "patch", textContent: "패치 파일로만 남기기" }),
    );
    control.value = String(value);
    control.addEventListener("change", () => setPath(draft!, spec.field, (control as HTMLSelectElement).value));
  } else {
    control = el("input", { id, type: "text", value: String(value ?? ""), placeholder: spec.placeholder ?? "", autocomplete: "off" });
    control.addEventListener("input", () => setPath(draft!, spec.field, (control as HTMLInputElement).value));
  }
  control.dataset.field = spec.field;
  // 사용자가 직접 고치면 확인한 것으로 본다
  control.addEventListener("input", () => confirmField(spec.field));
  control.addEventListener("change", () => confirmField(spec.field));

  return el(
    "div",
    { className: "field" },
    el("div", { className: "field-label" }, el("label", { htmlFor: id }, spec.label), badge(spec.field)),
    control,
    spec.hint ? el("div", { className: "hint" }, spec.hint) : null,
  );
}

function rolesSection(s: ProjectSettings): HTMLElement {
  const body = el("div", { className: "roles" });
  const draw = () => {
    body.replaceChildren(
      el(
        "div",
        { className: "role-row role-head" },
        el("span", {}, "이름"),
        el("span", {}, "공급자"),
        el("span", {}, "파일 수정"),
        el("span", {}),
      ),
      ...s.roles.map((r, i) => roleRow(r, i, draw)),
    );
  };
  draw();
  const add = el("button", { type: "button", textContent: "역할 추가" });
  add.addEventListener("click", () => {
    s.roles.push({ name: "", provider: "claude", can_write: true });
    confirmField("roles");
    draw();
    body.querySelector<HTMLInputElement>(".role-row:last-child input")?.focus();
  });
  return el(
    "fieldset",
    { className: "section" },
    el("legend", {}, "역할 ", badge("roles")),
    el("p", { className: "hint" }, "여기 역할은 리더가 필요할 때 투입하는 팀원용입니다. 리더는 항상 있는 고정 역할이라 여기에 넣지 않습니다. 파일 수정을 끈 역할은 리뷰 담당처럼 읽고 확인만 하며, 리더가 끝났다고 할 때 최종 확인을 맡습니다. 역할마다 받을 문서는 '지식' 탭에서 정합니다."),
    body,
    add,
  );
}

function roleRow(r: Role, i: number, redraw: () => void): HTMLElement {
  const touch = () => confirmField("roles");
  const labelled = <T extends HTMLElement>(node: T, label: string) => {
    node.setAttribute("aria-label", label);
    return node;
  };
  const name = labelled(el("input", { type: "text", value: r.name, placeholder: "backend" }), "역할 이름");
  name.dataset.field = "roles";
  name.addEventListener("input", () => { r.name = name.value; touch(); });
  const provider = labelled(
    el("select", {}, ...PROVIDERS.map((p) => el("option", { value: p, textContent: p === "claude" ? "Claude" : `${p} (지원 전)` }))),
    "공급자",
  );
  provider.value = r.provider;
  provider.addEventListener("change", () => { r.provider = provider.value as Provider; touch(); });
  const write = labelled(el("input", { type: "checkbox", checked: r.can_write }), "파일 수정 허용");
  write.addEventListener("change", () => { r.can_write = write.checked; touch(); });
  const del = el("button", { type: "button", className: "link danger", textContent: "삭제" });
  del.addEventListener("click", () => { draft!.roles.splice(i, 1); touch(); redraw(); });
  return el("div", { className: "role-row" }, name, provider, el("label", { className: "check" }, write, "허용"), del);
}

function renderForm() {
  const form = $("project-form");
  if (!draft) {
    form.replaceChildren();
    return;
  }
  const s = draft;
  form.replaceChildren(
    ...SECTIONS.map((sec) =>
      el(
        "fieldset",
        { className: "section" },
        el("legend", {}, sec.title),
        sec.desc ? el("p", { className: "section-desc" }, sec.desc) : null,
        ...sec.fields.map((f) => input(f, s)),
      ),
    ),
    rolesSection(s),
  );
}

// ---- 프로젝트 탭 (VS Code처럼) ----

const baseName = (p: string) => p.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || p;
const samePath = (a?: string | null, b?: string | null) => !!a && !!b && a.toLowerCase() === b.toLowerCase();

export function renderTabs() {
  const list = $("project-tabs");
  const paths = state.app?.recent_projects ?? [];
  if (paths.length === 0) {
    list.replaceChildren(el("p", { className: "plist-empty" }, "열린 프로젝트가 없습니다. + 를 눌러 폴더를 여세요."));
    return;
  }
  list.replaceChildren(
    ...paths.map((path) => {
      const active = samePath(path, state.project?.path);
      const unsaved = active && state.project && !state.project.saved;
      const close = el("span", { className: "pitem-close", textContent: "×", title: "목록에서 닫기" });
      close.setAttribute("role", "button");
      close.setAttribute("aria-label", `${baseName(path)} 닫기`);
      close.addEventListener("click", (e) => {
        e.stopPropagation();
        void closeProject(path);
      });
      const item = el(
        "div",
        { className: `pitem${active ? " active" : ""}`, title: path, tabIndex: 0 },
        el(
          "div",
          { className: "pitem-text" },
          el("span", { className: "pitem-name" }, baseName(path), unsaved ? el("span", { className: "pitem-dot", title: "저장하지 않은 초안" }, " ●") : null),
          el("span", { className: "pitem-path" }, path),
        ),
        close,
      );
      item.setAttribute("role", "tab");
      item.setAttribute("aria-selected", String(active));
      const activate = async () => {
        if (!active) await openProject(path);
        // 앱 설정을 보다가 프로젝트를 누르면 그 프로젝트 화면으로 돌아간다
        if (current === "app") show("project");
      };
      item.addEventListener("click", activate);
      item.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); activate(); } });
      return item;
    }),
  );
}

async function closeProject(path: string) {
  try {
    state.app = await api.projectClose(path);
    if (samePath(path, state.project?.path)) {
      state.project = null;
      draft = null;
      const next = state.app.last_project;
      if (next) {
        await openProject(next);
        return;
      }
      renderHeader(null);
      renderForm();
      document.dispatchEvent(new CustomEvent("project-changed"));
    }
    renderTabs();
  } catch (e) {
    setMsg("project-msg", errorText(e), "error");
  }
}

function renderHeader(v: ProjectView | null) {
  $("pbar-name").textContent = v ? v.settings.project.name || baseName(v.path) : "열린 프로젝트 없음";
  $("project-path").textContent = v ? v.path : "왼쪽 + 를 눌러 프로젝트 폴더를 여세요";
  $("project-empty").hidden = !!v;
  $("project-editor").hidden = !v;
  $("project-actions").hidden = !v || current !== "project";
  const banner = $("project-draft");
  banner.hidden = !v || v.saved;
  if (v && !v.saved) {
    banner.replaceChildren(
      el("strong", {}, v.empty ? "새 프로젝트 폴더입니다. " : "아직 저장하지 않은 초안입니다. "),
      v.empty
        ? `확인하고 저장하면 ${v.file}이 만들어집니다.`
        : `폴더를 훑어 값을 채웠습니다. 확인하고 저장하면 ${v.file}이 만들어집니다.`,
      el("ul", {}, ...v.notes.map((n) => el("li", {}, n))),
    );
  }
  renderTabs();
}

function setTab(next: Tab) {
  tab = next;
  $("project-form").hidden = next !== "form";
  $("project-raw-wrap").hidden = next !== "raw";
  document.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((b) => {
    b.classList.toggle("active", b.dataset.tab === next);
    b.setAttribute("aria-selected", String(b.dataset.tab === next));
  });
}

async function switchTab(next: Tab) {
  if (next === tab || !draft) return setTab(next);
  setMsg("project-msg", "");
  try {
    if (next === "raw") {
      $<HTMLTextAreaElement>("project-raw").value = await api.projectRender(draft);
    } else {
      draft = await api.projectParse($<HTMLTextAreaElement>("project-raw").value);
      renderForm();
    }
    setTab(next);
  } catch (e) {
    setMsg("project-msg", `${errorText(e)} — 원문을 고친 뒤 다시 바꾸세요`, "error");
  }
}

// ---- 열기, 저장 ----

export async function openProject(path: string) {
  setMsg("project-msg", "");
  try {
    const v = await api.projectOpen(path);
    state.project = v;
    state.app = await api.appSettingsGet();
    draft = structuredClone(v.settings);
    $<HTMLTextAreaElement>("project-raw").value = v.raw;
    renderHeader(v);
    renderForm();
    setTab("form");
    document.dispatchEvent(new CustomEvent("project-changed"));
  } catch (e) {
    setMsg("project-msg", errorText(e), "error");
  }
}

export async function pickProject(): Promise<string | null> {
  const picked = await open({ directory: true, multiple: false, title: "프로젝트 폴더 선택" });
  return typeof picked === "string" ? picked : null;
}

async function save(button: HTMLButtonElement) {
  const v = state.project;
  if (!v || !draft) return;
  await busy(button, async () => {
    try {
      const saved =
        tab === "raw"
          ? await api.projectSaveRaw(v.path, $<HTMLTextAreaElement>("project-raw").value)
          : await api.projectSave(v.path, draft!);
      state.project = saved;
      draft = structuredClone(saved.settings);
      $<HTMLTextAreaElement>("project-raw").value = saved.raw;
      renderHeader(saved);
      if (tab === "form") renderForm();
      setMsg("project-msg", `저장했습니다 · ${saved.file}`, "ok");
    } catch (e) {
      setMsg("project-msg", errorText(e), "error");
    }
  });
}

/** 실행 전 점검에서 "고치러 가기"를 누르면 해당 입력란으로 이동한다. */
export async function focusField(field: string) {
  show("project");
  if (tab !== "form") await switchTab("form");
  const target = document.querySelector<HTMLElement>(`[data-field="${field}"]`);
  if (target) {
    target.scrollIntoView({ block: "center", behavior: "smooth" });
    target.focus({ preventScroll: true });
    target.classList.add("flash");
    setTimeout(() => target.classList.remove("flash"), 1600);
  }
}

export async function initProject() {
  for (const id of ["project-open-empty", "project-add"]) {
    const b = $<HTMLButtonElement>(id);
    b.addEventListener("click", () =>
      busy(b, async () => {
        const path = await pickProject();
        if (path) {
          await openProject(path);
          show("project");
        }
      }),
    );
  }

  document.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((b) =>
    b.addEventListener("click", () => void switchTab(b.dataset.tab as Tab)),
  );
  const saveBtn = $<HTMLButtonElement>("project-save");
  saveBtn.addEventListener("click", () => void save(saveBtn));
  $("project-check").addEventListener("click", () => show("preflight"));
  renderHeader(null);
}
