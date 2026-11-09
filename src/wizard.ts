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
}

export function openWizard() {
  $("wizard").hidden = false;
  go(1);
}

export function initWizard() {
  $("wiz-recheck").addEventListener("click", () => void checkDocker());
  $("wiz-next-1").addEventListener("click", () => go(2));
  $("wiz-back-2").addEventListener("click", () => go(1));
  $("wiz-skip-2").addEventListener("click", () => go(3));
  $("wiz-back-3").addEventListener("click", () => go(2));

  const saveToken = $<HTMLButtonElement>("wiz-token-save");
  saveToken.addEventListener("click", () =>
    busy(saveToken, async () => {
      try {
        const info = await api.credentialsSave("claude", $<HTMLInputElement>("wiz-token").value);
        $<HTMLInputElement>("wiz-token").value = "";
        setMsg("wiz-token-msg", `저장했습니다 (${info.masked})`, "ok");
        go(3);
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
  $("wiz-later").addEventListener("click", () => void finish());
}
