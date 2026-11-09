// 앱 설정 화면: 실행 기본값, 실행 전 확인 범위, 공급자 토큰.
import { api, errorText, type ConfirmBeforeRun } from "./api";
import { renderCredentials } from "./credentials";
import { $, busy, setMsg } from "./dom";
import { state } from "./state";

const NUM_FIELDS = ["max_parallel", "max_rounds", "budget_minutes"] as const;

export async function renderAppSettings() {
  try {
    state.app = await api.appSettingsGet();
    for (const k of NUM_FIELDS) $<HTMLInputElement>(`app-${k}`).value = String(state.app.run[k]);
    $<HTMLSelectElement>("app-confirm").value = state.app.confirm_before_run;
  } catch (e) {
    setMsg("app-msg", errorText(e), "error");
  }
  await renderCredentials($("cred-rows"), $("cred-dir"));
}

export function initAppSettings() {
  const save = $<HTMLButtonElement>("app-save");
  save.addEventListener("click", () =>
    busy(save, async () => {
      if (!state.app) return;
      const next = structuredClone(state.app);
      for (const k of NUM_FIELDS) next.run[k] = Number($<HTMLInputElement>(`app-${k}`).value);
      next.confirm_before_run = $<HTMLSelectElement>("app-confirm").value as ConfirmBeforeRun;
      try {
        state.app = await api.appSettingsSave(next);
        setMsg("app-msg", "저장했습니다", "ok");
      } catch (e) {
        setMsg("app-msg", errorText(e), "error");
      }
    }),
  );
}
