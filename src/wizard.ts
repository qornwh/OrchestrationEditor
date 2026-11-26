// 첫 실행 마법사 3단계: Docker 확인 → 공급자 연결 → 프로젝트 열기 (기획서 20.4).
import { api, errorText } from "./api";
import { $, busy, setMsg } from "./dom";
import { refreshEngine } from "./engine";
import { openProject, pickProject } from "./project";
import { show, state } from "./state";


function go(n: number) {
  document.querySelectorAll<HTMLElement>("[data-step]").forEach((s) => {
    s.hidden = Number(s.dataset.step) !== n;
  });
  document.querySelectorAll<HTMLElement>("[data-dot]").forEach((d) => {
    const i = Number(d.dataset.dot);
    d.className = `dot ${i < n ? "done" : i === n ? "now" : ""}`;
  });
  if (n === 1) void checkDocker();
  // 다시 연 마법사는 한 단계만 고치러 온 것이다: 건너뛰기 대신 닫기, 프로젝트가 있으면 저장하고 끝
  const again = reopened();
  $("wiz-title").textContent = again ? "준비 마저 하기" : "시작하기";
  $("wiz-skip-2").textContent = again ? "닫기" : "나중에";
  $("wiz-later").textContent = again ? "닫기" : "나중에";
  $("wiz-token-save").textContent = again && state.project ? "저장" : "저장하고 다음";
}

async function checkDocker() {
  const out = $("wiz-docker");
  out.className = "wiz-status";
  out.textContent = "Docker 연결을 확인하는 중…";
  const s = await refreshEngine();
  if (s?.reachable) {
    out.className = "wiz-status ok";
    out.textContent = `연결됨 · 엔진 ${s.version ?? ""}`;
  } else {
    out.className = "wiz-status bad";
    out.textContent =
      "연결되지 않았습니다. Docker Desktop을 설치하고 실행한 뒤 '다시 확인'을 누르세요. 지금은 건너뛰고 나중에 연결해도 됩니다.";
  }
}

async function finish() {
  if (!state.app) state.app = await api.appSettingsGet();
  state.app.setup_done = true;
  state.app = await api.appSettingsSave(state.app);
  $("wizard").hidden = true;
  // 현황의 준비 안내와 왼쪽 아래 상태가 바로 바뀌게 알린다
  document.dispatchEvent(new CustomEvent("setup-changed"));
}

/** 마법사를 연다. 현황의 준비 안내에서는 빠진 단계(1 Docker, 2 토큰, 3 프로젝트)로 바로 간다 */
export function openWizard(step = 1) {
  $("wizard").hidden = false;
  go(step);
}

/** 처음 설정을 끝낸 뒤 다시 연 마법사인지 */
const reopened = () => !!state.app?.setup_done;

function close() {
  $("wizard").hidden = true;
  document.dispatchEvent(new CustomEvent("setup-changed"));
}

export function initWizard() {
  $("wiz-recheck").addEventListener("click", () => void checkDocker());
  $("wiz-next-1").addEventListener("click", () => go(2));
  $("wiz-back-2").addEventListener("click", () => go(1));
  $("wiz-skip-2").addEventListener("click", () => (reopened() ? close() : go(3)));
  $("wiz-back-3").addEventListener("click", () => go(2));

  const saveToken = $<HTMLButtonElement>("wiz-token-save");
  saveToken.addEventListener("click", () =>
    busy(saveToken, async () => {
      try {
        const info = await api.credentialsSave("claude", $<HTMLInputElement>("wiz-token").value);
        $<HTMLInputElement>("wiz-token").value = "";
        setMsg("wiz-token-msg", `저장했습니다 (${info.masked})`, "ok");
        // 이미 프로젝트를 열어 둔 사람(현황에서 토큰만 넣으러 온 경우)은 여기서 끝낸다
        if (state.project) await finish();
        else go(3);
      } catch (e) {
        setMsg("wiz-token-msg", errorText(e), "error");
      }
    }),
  );

  const pick = $<HTMLButtonElement>("wiz-open");
  pick.addEventListener("click", () =>
    busy(pick, async () => {
      const path = await pickProject();
      if (!path) return;
      await openProject(path);
      if (state.project) {
        await finish();
        show("project");
      }
    }),
  );
  // 건너뛴 사람은 무엇이 남았는지 볼 수 있게 현황으로 보낸다
  $("wiz-later").addEventListener("click", () => (reopened() ? close() : void finish().then(() => show("home"))));
  // 처음 설정을 이미 끝낸 사람이 다시 연 마법사는 Esc로 닫는다
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !$("wizard").hidden && reopened()) close();
  });
}
