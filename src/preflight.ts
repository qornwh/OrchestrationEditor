// 실행 전 점검 화면 (기획서 20.4).
import { api, errorText } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { focusField } from "./project";
import { show, state } from "./state";

export async function runPreflight() {
  const list = $("preflight-list");
  const summary = $("preflight-summary");
  const v = state.project;
  if (!v) {
    summary.className = "summary";
    summary.textContent = "먼저 프로젝트를 여세요.";
    list.replaceChildren();
    return;
  }
  setMsg("preflight-msg", "점검 중…");
  try {
    const r = await api.preflight(v.path);
    setMsg("preflight-msg", "");
    const blocks = r.issues.filter((i) => i.level === "block").length;
    const warns = r.issues.length - blocks;
    summary.className = `summary ${r.ready ? "ready" : "blocked"}`;
    summary.textContent = r.ready
      ? warns
        ? `실행할 수 있습니다. 확인을 권하는 항목이 ${warns}개 있습니다.`
        : "실행 준비가 끝났습니다."
      : `막힌 항목 ${blocks}개를 고쳐야 실행할 수 있습니다${warns ? ` (확인 권장 ${warns}개)` : ""}.`;
    list.replaceChildren(
      ...r.issues.map((i) => {
        const go = el("button", { type: "button", className: "link", textContent: "고치러 가기" });
        go.addEventListener("click", () => {
          if (i.field.startsWith("app.")) show("app");
          else if (i.field === "project.saved") show("project");
          else void focusField(i.field);
        });
        return el(
          "li",
          { className: `issue ${i.level}` },
          el("span", { className: `pill ${i.level === "block" ? "pill-bad" : "pill-unknown"}` }, i.level === "block" ? "막힘" : "확인"),
          el("span", { className: "issue-msg" }, i.message),
          go,
        );
      }),
    );
  } catch (e) {
    setMsg("preflight-msg", errorText(e), "error");
  }
}

export function initPreflight() {
  const b = $<HTMLButtonElement>("preflight-run");
  b.addEventListener("click", () => busy(b, runPreflight));
}
