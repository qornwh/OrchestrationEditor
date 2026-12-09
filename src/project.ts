// 프로젝트 설정 화면: 폼 탭과 원문(TOML) 탭 (기획서 20.4).
import { open } from "@tauri-apps/plugin-dialog";

import { api, errorText, type McpView, type ProjectSettings, type ProjectView, SEATS } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { current, isAppView, show, state } from "./state";

type Tab = "form" | "raw";
let tab: Tab = "form";
/** 화면에서 고치는 중인 값 (저장 전) */
let draft: ProjectSettings | null = null;

interface FieldSpec {
  field: string;
  label: string;
  kind: "text" | "lines" | "number" | "check";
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
    // 컨테이너 이미지는 .orchestration/environment/Dockerfile로만 만든다 (예전 "이미지" 칸은 쓰이지 않아 뺐다)
    desc: "작업 컨테이너는 프로젝트의 .orchestration/environment/Dockerfile로 만든 이미지로 돌아갑니다. 이미지 준비는 작업 컨테이너 탭에서 합니다. 여기서는 그 컨테이너의 메모리와 CPU를 정합니다.",
    fields: [
      {
        field: "environment.network",
        label: "네트워크 허용 목록",
        kind: "lines",
        placeholder: "예: pypi.org",
        hint: "한 줄에 호스트 이름 하나. 팀이 접속할 곳을 적어 두는 기록이고, 지금은 접속을 막지 않습니다. 컨테이너는 인터넷 어디든 나갈 수 있습니다.",
      },
      {
        field: "environment.memory",
        label: "메모리",
        kind: "text",
        placeholder: "4GiB",
        hint: "컨테이너 하나가 쓸 수 있는 최대치. 숫자만 적으면 GiB로 저장합니다 (예: 16 → 16GiB)",
      },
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
      {
        field: "policy.auto_apply",
        label: "리뷰 담당의 최종 확인을 통과하면 프로젝트에 자동으로 반영",
        kind: "check",
        hint: "켜 두면 결과 확인 화면에서 누르지 않아도 바뀐 파일이 프로젝트 폴더에 들어갑니다. 팀이 일하는 동안 직접 고친 파일은 덮어쓰지 않고 남겨 둡니다. 통과하지 못했거나 중간에 멈춘 실행은 자동으로 반영하지 않습니다.",
      },
      {
        field: "policy.pc_check",
        label: "자동으로 반영한 뒤 이 PC에서 빌드·테스트까지 돌려 확인",
        kind: "check",
        hint: "팀은 컨테이너 안에서만 확인할 수 있습니다. 켜 두면 반영이 끝난 뒤 팀이 적은 빌드·테스트 명령을 이 PC의 프로젝트 폴더에서 실행해, 결과물이 실제로 만들어지는지까지 확인합니다. 팀이 적은 명령이 이 PC에서 실행되므로, 꺼 두면 결과 화면의 버튼을 눌렀을 때만 돌립니다. 위의 자동 반영이 켜져 있어야 동작합니다.",
      },
    ],
  },
];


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
  } else if (spec.kind === "check") {
    const cb = el("input", { id, type: "checkbox", checked: value === true });
    cb.dataset.field = spec.field;
    cb.addEventListener("change", () => setPath(draft!, spec.field, cb.checked));
    return el("div", { className: "field check-field" }, el("label", { className: "check", htmlFor: id }, cb, el("span", {}, spec.label)), spec.hint ? el("div", { className: "hint" }, spec.hint) : null);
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

/** 자주 쓰는 모델 별칭. 설정 파일에 전체 모델 ID를 직접 적었다면 그 값도 목록에 끼워 보여 준다 */
const EFFORT_CHOICES = [
  { value: "low", label: "낮음 · 빠르고 저렴" },
  { value: "medium", label: "보통" },
  { value: "high", label: "높음" },
  { value: "xhigh", label: "매우 높음" },
  { value: "max", label: "최대 · 가장 느리고 비쌈" },
];

const MODEL_CHOICES = [
  { value: "opus", label: "Opus · 가장 강함" },
  // Fable은 별칭이 없어 전체 모델 ID로 넘긴다
  { value: "claude-fable-5-2", label: "Fable 5.2" },
  { value: "sonnet", label: "Sonnet · 빠르고 저렴" },
  { value: "haiku", label: "Haiku · 가장 가벼움" },
];

/** 모델 드롭다운. 첫 항목(빈 값)의 뜻은 자리마다 다르다: 팀 공통은 "계정 기본", 자리는 "팀 모델 따름" */
function modelSelect(id: string, value: string, emptyLabel: string, onChange: (v: string) => void, choices = MODEL_CHOICES): HTMLSelectElement {
  const options = [{ value: "", label: emptyLabel }, ...choices];
  if (value && !options.some((o) => o.value === value)) options.push({ value, label: value });
  const select = el("select", { id }, ...options.map((o) => el("option", { value: o.value, textContent: o.label })));
  select.value = value;
  select.dataset.field = "team";
  select.addEventListener("change", () => onChange(select.value));
  return select;
}

/** 팀 모델: 팀 전체에 쓸 모델 하나를 고르고, 필요하면 자리별로만 바꾼다 */
function seatsSection(s: ProjectSettings): HTMLElement {
  const seatRows = SEATS.map((seat) => {
    const id = `f-team-${seat.id}`;
    return el(
      "div",
      { className: "seat-row" },
      el("label", { htmlFor: id }, el("strong", {}, seat.label), el("span", { className: "muted small" }, seat.desc)),
      modelSelect(id, s.team[seat.key], "팀 모델 따름", (v) => { s.team[seat.key] = v; }),
    );
  });
  // 자리별로 바꾼 값이 하나라도 있으면 처음부터 펼쳐 둔다
  const overridden = SEATS.some((seat) => s.team[seat.key].trim() !== "");
  const details = el(
    "details",
    { className: "seat-overrides", open: overridden },
    el("summary", {}, "자리별로 다른 모델 쓰기"),
    ...seatRows,
  );
  return el(
    "fieldset",
    { className: "section" },
    el("legend", {}, "팀 모델"),
    el(
      "p",
      { className: "section-desc" },
      "팀은 리더 · 작업자 · 리뷰 세 자리로 고정입니다. 작업자는 리더가 '로더 담당'처럼 이름을 붙여 필요한 만큼 투입합니다.",
    ),
    el(
      "div",
      { className: "seat-row" },
      el("label", { htmlFor: "f-team-model" }, el("strong", {}, "팀 전체"), el("span", { className: "muted small" }, "모든 자리가 이 모델을 씁니다")),
      modelSelect("f-team-model", s.team.model, "계정 기본 모델", (v) => { s.team.model = v; }),
    ),
    el(
      "div",
      { className: "seat-row" },
      el("label", { htmlFor: "f-team-effort" }, el("strong", {}, "작업 강도"), el("span", { className: "muted small" }, "높을수록 깊이 생각하고 토큰을 더 씁니다")),
      modelSelect("f-team-effort", s.team.effort ?? "", "모델 기본값", (v) => { s.team.effort = v; }, EFFORT_CHOICES),
    ),
    details,
  );
}

const MCP_EXAMPLE = `{
  "mcpServers": {
    "github": {
      "type": "http",
      "url": "https://api.githubcopilot.com/mcp/",
      "headers": { "Authorization": "Bearer \${GITHUB_TOKEN}" }
    }
  }
}`;

/** 외부 도구(MCP): 프로젝트의 .orchestration/mcp.json을 바로 고친다 (프로젝트 설정과 따로 저장) */
function mcpSection(path: string): HTMLElement {
  const text = el("textarea", { className: "mono", rows: 9, spellcheck: false, placeholder: MCP_EXAMPLE });
  text.setAttribute("aria-label", "MCP 설정 (JSON)");
  const status = el("p", { className: "muted small" });
  const msg = el("span", { className: "msg", role: "status" });
  const show = (v: McpView) => {
    text.value = v.raw;
    const parts = [v.servers.length ? `연결할 서버 ${v.servers.length}개: ${v.servers.join(", ")}` : "연결한 외부 도구가 없습니다"];
    if (v.problem) parts.push(`설정을 읽지 못해 팀은 외부 도구 없이 돕니다 — ${v.problem}`);
    if (v.missing_secrets.length) parts.push(`값이 저장되지 않은 비밀값: ${v.missing_secrets.join(", ")} (앱 설정 → 외부 도구 비밀값에서 추가)`);
    status.textContent = `${parts.join(" · ")} · 파일: ${v.file}`;
    status.className = v.problem || v.missing_secrets.length ? "msg warn" : "muted small";
  };
  const save = el("button", { type: "button", textContent: "외부 도구 설정 저장" });
  save.addEventListener("click", () =>
    busy(save, async () => {
      try {
        show(await api.mcpSave(path, text.value));
        setMsg(msg, text.value.trim() ? "저장했습니다. 다음 턴부터 팀이 씁니다." : "설정을 지웠습니다.", "ok");
      } catch (e) {
        setMsg(msg, errorText(e), "error");
      }
    }),
  );
  const sample = el("button", { type: "button", className: "link", textContent: "예시 넣기" });
  sample.addEventListener("click", () => {
    if (!text.value.trim()) text.value = MCP_EXAMPLE;
  });
  void api.mcpGet(path).then(show, (e) => setMsg(msg, errorText(e), "error"));
  return el(
    "fieldset",
    { className: "section" },
    el("legend", {}, "외부 도구 (MCP)"),
    el(
      "p",
      { className: "section-desc" },
      "여기는 채우지 않아도 됩니다. 팀의 리더가 일하다가 필요한 외부 도구를 스스로 정해 연결하고, 토큰이 필요할 때만 실행 화면에서 값을 묻습니다. 아래는 팀이 정한 내용을 확인하거나 고치고 싶을 때만 엽니다.",
    ),
    status,
    el(
      "details",
      { className: "seat-overrides" },
      el("summary", {}, "설정 보기 · 직접 고치기"),
      el("p", { className: "hint" }, "Claude Code와 같은 형식입니다. 토큰은 ${이름}으로만 적고, 값은 앱 설정의 '외부 도구 비밀값'에 둡니다."),
      text,
      el("div", { className: "plan-actions" }, sample, msg, save),
    ),
  );
}

/** 묶음 안의 입력란. 짧은 값(글자·숫자)이 이어지면 한 줄에 나란히 놓는다 */
function fieldNodes(fields: FieldSpec[], s: ProjectSettings): HTMLElement[] {
  const out: HTMLElement[] = [];
  let row: HTMLElement | null = null;
  for (const f of fields) {
    const node = input(f, s);
    if (f.kind === "text" || f.kind === "number") {
      if (!row) out.push((row = el("div", { className: "field-row" })));
      row.append(node);
    } else {
      row = null;
      out.push(node);
    }
  }
  return out;
}

function renderForm() {
  const form = $("project-form");
  if (!draft) {
    form.replaceChildren();
    return;
  }
  const s = draft;
  const [basic, environment, policy] = SECTIONS.map((sec) =>
    el(
      "fieldset",
      { className: "section" },
      el("legend", {}, sec.title),
      sec.desc ? el("p", { className: "section-desc" }, sec.desc) : null,
      ...fieldNodes(sec.fields, s),
    ),
  );
  // 넓은 창에서는 두 단으로 나눈다: 왼쪽은 프로젝트와 팀, 오른쪽은 규칙과 외부 도구. 좁으면 CSS가 한 단으로 쌓는다
  form.replaceChildren(
    el("div", { className: "form-col" }, basic, environment, seatsSection(s)),
    el(
      "div",
      { className: "form-col" },
      policy,
      // 저장된 프로젝트에만: 설정 폴더(.orchestration)가 있어야 파일을 둘 수 있다
      state.project?.saved ? mcpSection(state.project.path) : null,
    ),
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
        { className: `pitem${active ? " active" : ""}`, title: path, tabIndex: 0, dataset: { path } },
        el(
          "div",
          { className: "pitem-text" },
          el("span", { className: "pitem-name" }, baseName(path), unsaved ? el("span", { className: "pitem-draft", title: "프로젝트 설정 초안을 아직 저장하지 않았습니다" }, "초안") : null),
          el("span", { className: "pitem-path" }, path),
        ),
        close,
      );
      item.setAttribute("role", "tab");
      item.setAttribute("aria-selected", String(active));
      const activate = async () => {
        if (!active) await openProject(path);
        // 앱 설정·현황·사용법을 보다가 프로젝트를 누르면 그 프로젝트의 실행 화면으로 돌아간다
        if (current === "app") show("project");
        else if (isAppView(current)) show("run");
      };
      item.addEventListener("click", activate);
      item.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); activate(); } });
      return item;
    }),
  );
  // 좁은 화면에서는 목록이 가로로 밀리는 한 줄이다. 고른 프로젝트가 가려져 있으면 보이는 자리로 민다
  document.querySelector("#project-tabs .pitem.active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  // 목록을 새로 그렸다: 프로젝트마다 팀 상태 점을 다시 붙인다 (home.ts)
  document.dispatchEvent(new CustomEvent("tabs-rendered"));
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

/** 팀을 시작하면서 앱이 설정 초안을 저장했다: 프로젝트를 바꾸지 않고 "초안" 표시와 설정 화면만 새로 읽는다 */
async function refreshSaved() {
  const path = state.project?.path;
  if (!path) return;
  try {
    const v = await api.projectOpen(path);
    if (!samePath(state.project?.path, path)) return;
    state.project = v;
    draft = structuredClone(v.settings);
    $<HTMLTextAreaElement>("project-raw").value = v.raw;
    renderHeader(v);
    renderForm();
    renderTabs();
  } catch {
    /* 다음에 프로젝트를 열 때 다시 읽는다 */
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
  document.addEventListener("project-files-made", () => void refreshSaved());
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
  // 프로젝트 설정 화면에서 Ctrl+S로 저장 (다른 화면에서는 아무 일도 하지 않는다)
  document.addEventListener("keydown", (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s" && current === "project" && state.project && !saveBtn.disabled) {
      e.preventDefault();
      void save(saveBtn);
    }
  });
  saveBtn.title = "저장 (Ctrl+S)";
  $("project-check").addEventListener("click", () => show("preflight"));
  renderHeader(null);
}
