// 공급자 토큰 관리 (앱 설정 화면).
import { api, errorText, type Provider } from "./api";
import { busy, el } from "./dom";

const LABEL: Record<Provider, string> = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini",
  grok: "Grok",
};

export async function renderCredentials(rows: HTMLElement, dirLabel: HTMLElement) {
  try {
    const overview = await api.credentialsList();
    dirLabel.textContent = overview.dir;
    rows.replaceChildren(
      ...overview.items.map((c) => {
        const input = el("input", {
          type: "password",
          placeholder: c.saved ? "새 토큰으로 바꾸기" : "토큰 붙여넣기",
          autocomplete: "off",
          id: `cred-input-${c.provider}`,
        });
        const save = el("button", { type: "button", textContent: "저장", className: "primary" });
        const del = el("button", { type: "button", textContent: "삭제", disabled: !c.saved });
        const status = el(
          "span",
          { className: c.saved ? "pill pill-ok" : "pill pill-muted" },
          c.saved ? `저장됨 ${c.masked ?? ""}` : "없음",
        );
        const note = el(
          "span",
          { className: "muted small" },
          c.provider === "claude"
            ? c.saved_at
              ? new Date(c.saved_at * 1000).toLocaleString("ko-KR")
              : ""
            : "아직 실행 지원 전",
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
            await renderCredentials(rows, dirLabel);
          }),
        );
        del.addEventListener("click", () =>
          busy(del, async () => {
            await api.credentialsDelete(c.provider);
            await renderCredentials(rows, dirLabel);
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
      }),
    );
  } catch (e) {
    rows.textContent = errorText(e);
  }
}
