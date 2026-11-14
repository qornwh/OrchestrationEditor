// 실행 전 점검 화면 (기획서 20.4).
import { api, errorText } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { focusField } from "./project";
import { show, state } from "./state";

/** 점검하는 항목. 문제가 없으면 ✓로 보여 줘서 "무엇을 확인했는지" 알 수 있게 한다.
 *  fields: 이 항목에 속하는 문제의 field 이름 (앞부분 일치) */
const CHECKS: { label: string; fields: string[] }[] = [
  { label: "Docker 연결", fields: ["app.docker"] },
  { label: "Claude 토큰", fields: ["app.credentials"] },
  { label: "프로젝트 설정 저장", fields: ["project."] },
  { label: "실행 환경 설계도 (Dockerfile)", fields: ["environment.dockerfile"] },
  { label: "네트워크 허용 목록 · 메모리 · CPU", fields: ["environment.network", "environment.memory", "environment.cpus"] },
  { label: "팀 자리별 모델", fields: ["team"] },
  { label: "보호 경로", fields: ["policy."] },
];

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
    // 문제가 하나도 없는 점검 항목은 통과로 보여 준다
    const passed = CHECKS.filter((c) => !r.issues.some((i) => c.fields.some((f) => i.field.startsWith(f))));
    // 실행 환경 이미지는 막힘이 아니라 안내: 없으면 첫 실행 때 빌드한다
    const env = await api.envStatus(v.path).catch(() => null);
    const envRow =
      env?.has_dockerfile
        ? el(
            "li",
            { className: "issue pass" },
            el("span", { className: `pill ${env.image_present ? "pill-ok" : "pill-unknown"}` }, env.image_present ? "통과" : "안내"),
            el("span", { className: "issue-msg" }, env.image_present ? `실행 환경 이미지 준비됨 (${env.tag})` : "실행 환경 이미지가 아직 없습니다. 첫 실행 때 빌드합니다 (5~10분). 작업 컨테이너 탭에서 미리 준비할 수 있습니다"),
            env.image_present ? el("span") : goTo("미리 준비", () => show("containers")),
          )
        : null;
    list.replaceChildren(
      ...r.issues.map((i) => {
        const go = el("button", { type: "button", className: "link", textContent: "고치러 가기" });
        go.addEventListener("click", () => {
          if (i.field.startsWith("app.")) show("app");
          else if (i.field === "project.saved") show("project");
          // 설계도(Dockerfile) 상태와 '환경 준비'는 작업 컨테이너 탭에 있다
          else if (i.field === "environment.dockerfile") show("containers");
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
      // 문제를 먼저 보이고, 통과한 항목은 그 아래에
      ...(envRow ? [envRow] : []),
      ...passed.map((c) => el("li", { className: "issue pass" }, el("span", { className: "pill pill-ok" }, "통과"), el("span", { className: "issue-msg" }, c.label), el("span"))),
    );
  } catch (e) {
    setMsg("preflight-msg", errorText(e), "error");
  }
}

function goTo(text: string, onClick: () => void): HTMLElement {
  const b = el("button", { type: "button", className: "link", textContent: text });
  b.addEventListener("click", onClick);
  return b;
}

export function initPreflight() {
  const b = $<HTMLButtonElement>("preflight-run");
  b.addEventListener("click", () => busy(b, runPreflight));
}
