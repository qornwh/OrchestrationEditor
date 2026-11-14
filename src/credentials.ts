// 공급자 토큰 관리 (앱 설정 화면).
// 지금 실행에 쓰는 Claude는 위에 크게, 아직 실행을 지원하지 않는 공급자는 접힌 칸 안에 둔다.
import { api, errorText, type CredentialInfo, type ExtraSecretInfo, type Provider } from "./api";
import { ask } from "@tauri-apps/plugin-dialog";
import { busy, el } from "./dom";

const LABEL: Record<Provider, string> = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini",
  grok: "Grok",
};

/** 지금 팀 실행에 실제로 쓰는 공급자 */
const ACTIVE: Provider[] = ["claude"];

export async function renderCredentials(rows: HTMLElement, dirLabel: HTMLElement) {
  try {
    const overview = await api.credentialsList();
    dirLabel.textContent = overview.dir;
    const row = (c: CredentialInfo) => credRow(c, () => renderCredentials(rows, dirLabel));
    const active = overview.items.filter((c) => ACTIVE.includes(c.provider));
    const later = overview.items.filter((c) => !ACTIVE.includes(c.provider));
    const anyLaterSaved = later.some((c) => c.saved);
    const more = el(
      "details",
      { className: "cred-more", open: anyLaterSaved },
      el("summary", {}, `다른 공급자 ${later.length}개 · 아직 실행에 쓰지 않음`),
      ...later.map(row),
    );
    rows.replaceChildren(...active.map(row), ...(later.length ? [more] : []));
  } catch (e) {
    rows.textContent = errorText(e);
  }
}

function credRow(c: CredentialInfo, refresh: () => Promise<void>): HTMLElement {
  const input = el("input", {
    type: "password",
    placeholder: c.saved ? "새 토큰으로 바꾸기" : "토큰 붙여넣기",
    autocomplete: "off",
    id: `cred-input-${c.provider}`,
  });
  // 저장은 칸에 무언가 적었을 때만 누를 수 있고, 적으면 강조색으로 바뀐다 (줄마다 주황 버튼이 늘어서지 않게)
  const save = el("button", { type: "button", textContent: "저장", disabled: true });
  input.addEventListener("input", () => {
    const has = input.value.trim().length > 0;
    save.disabled = !has;
    save.className = has ? "primary" : "";
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !save.disabled) save.click();
  });
  const del = el("button", { type: "button", textContent: "삭제", className: "danger", disabled: !c.saved });
  const status = el(
    "span",
    { className: c.saved ? "pill pill-ok" : "pill pill-muted" },
    c.saved ? `저장됨 ${c.masked ?? ""}` : "없음",
  );
  const note = el(
    "span",
    { className: "muted small" },
    c.saved_at ? `${new Date(c.saved_at * 1000).toLocaleString("ko-KR")} 저장` : "",
  );
  save.addEventListener("click", () =>
    busy(save, async () => {
      try {
        await api.credentialsSave(c.provider, input.value);
        input.value = "";
      } catch (e) {
        note.textContent = errorText(e);
        note.className = "msg error";
        return;
      }
      await refresh();
    }),
  );
  del.addEventListener("click", () =>
    busy(del, async () => {
      // 지운 토큰은 되살릴 수 없어 한 번 묻는다
      if (!(await ask(`${LABEL[c.provider]} 토큰을 지울까요? 다시 쓰려면 토큰을 새로 붙여 넣어야 합니다.`, { title: "토큰 삭제", kind: "warning" }))) return;
      await api.credentialsDelete(c.provider);
      await refresh();
    }),
  );
  return el(
    "div",
    { className: "cred-row" },
    el("label", { htmlFor: input.id, className: "cred-name" }, LABEL[c.provider]),
    status,
    input,
    save,
    del,
    note,
  );
}

// ---- 외부 도구(MCP)용 비밀값 ----
// 프로젝트의 mcp.json에는 ${GITHUB_TOKEN}처럼 이름만 적고, 값은 여기에 저장한다.

export async function renderSecrets(box: HTMLElement) {
  let items: ExtraSecretInfo[] = [];
  try {
    items = await api.secretsList();
  } catch (e) {
    box.textContent = errorText(e);
    return;
  }
  const refresh = () => renderSecrets(box);
  const note = el("span", { className: "msg", role: "status" });
  const rows = items.map((it) => {
    const del = el("button", { type: "button", textContent: "삭제", className: "danger" });
    del.addEventListener("click", () =>
      busy(del, async () => {
        if (!(await ask(`${it.name} 값을 지울까요? 이 이름을 쓰는 외부 도구는 연결되지 않습니다.`, { title: "비밀값 삭제", kind: "warning" }))) return;
        await api.secretDelete(it.name);
        await refresh();
      }),
    );
    return el("div", { className: "secret-row" }, el("span", { className: "mono" }, it.name), el("span", { className: "pill pill-ok" }, `저장됨 ${it.masked}`), del);
  });
  const name = el("input", { type: "text", placeholder: "이름 (예: GITHUB_TOKEN)", autocomplete: "off", spellcheck: false });
  name.setAttribute("aria-label", "비밀값 이름");
  const value = el("input", { type: "password", placeholder: "값 붙여넣기", autocomplete: "off" });
  value.setAttribute("aria-label", "비밀값");
  const add = el("button", { type: "button", textContent: "추가", disabled: true });
  const check = () => {
    const ok = name.value.trim().length > 0 && value.value.trim().length > 0;
    add.disabled = !ok;
    add.className = ok ? "primary" : "";
  };
  name.addEventListener("input", () => {
    name.value = name.value.toUpperCase().replace(/[^A-Z0-9_]/g, "_");
    check();
  });
  value.addEventListener("input", check);
  value.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !add.disabled) add.click();
  });
  add.addEventListener("click", () =>
    busy(add, async () => {
      try {
        await api.secretSave(name.value.trim(), value.value);
      } catch (e) {
        note.textContent = errorText(e);
        note.className = "msg error";
        return;
      }
      await refresh();
    }),
  );
  box.replaceChildren(...(rows.length ? rows : [el("p", { className: "muted small" }, "저장된 비밀값이 없습니다.")]), el("div", { className: "secret-row secret-add" }, name, value, add), note);
}
