// 앱 설정 화면: 실행 기본값, 실행 전 확인 범위, Docker 주소, 스냅샷 저장 위치, 공급자 토큰.
import { ask, open } from "@tauri-apps/plugin-dialog";

import { api, errorText, type ConfirmBeforeRun, type SnapshotLocation } from "./api";
import { renderCredentials, renderSecrets } from "./credentials";
import { $, busy, formatBytes, setMsg } from "./dom";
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
  await renderDockerHost();
  await renderSnapshot();
  await renderCredentials($("cred-rows"), $("cred-dir"));
  await renderSecrets($("secret-rows"));
}

// ---- Docker 연결 ----

/** 지금 붙어 있는(붙으려 한) 주소와 연결 상태를 보여 준다. 연결됐으면 true */
async function showDockerEndpoint(): Promise<boolean> {
  const custom = !!state.app?.docker_host.trim();
  $("docker-host-reset").hidden = !custom;
  try {
    const s = await api.dockerStatus();
    const how = custom ? "직접 적은 주소" : "자동으로 찾은 주소";
    $("docker-host-info").textContent = `${how} · ${s.endpoint} · ${s.reachable ? `연결됨${s.version ? ` (Docker ${s.version})` : ""}` : "연결 안 됨"}`;
    return s.reachable;
  } catch (e) {
    $("docker-host-info").textContent = errorText(e);
    return false;
  }
}

async function renderDockerHost() {
  $<HTMLInputElement>("docker-host").value = state.app?.docker_host ?? "";
  setMsg("docker-host-msg", "");
  await showDockerEndpoint();
}

/** 주소를 저장하고 바로 연결해 본다. 연결이 안 돼도 저장은 한다 (엔진을 나중에 켤 수 있으므로) */
async function applyDockerHost(host: string) {
  if (!state.app) return;
  const next = structuredClone(state.app);
  next.docker_host = host;
  try {
    state.app = await api.appSettingsSave(next);
  } catch (e) {
    setMsg("docker-host-msg", errorText(e), "error");
    return;
  }
  $<HTMLInputElement>("docker-host").value = state.app.docker_host;
  setMsg("docker-host-msg", "연결을 확인하는 중…");
  if (await showDockerEndpoint()) setMsg("docker-host-msg", "저장했고 연결됐습니다", "ok");
  else setMsg("docker-host-msg", "저장했지만 이 주소로 연결되지 않습니다. 엔진이 켜져 있는지와 주소를 확인하세요", "error");
}

// ---- 스냅샷 저장 위치 ----

function showSnapshot(loc: SnapshotLocation) {
  $<HTMLInputElement>("snap-dir").value = loc.dir;
  $("snap-info").textContent = `${loc.is_default ? "기본 위치 · " : ""}스냅샷 ${loc.count}개 · ${formatBytes(loc.bytes)}`;
  $("snap-reset").hidden = loc.is_default;
  $("snap-reset").title = loc.default_dir;
  // 다른 화면에서 앱 설정을 저장할 때 예전 값으로 덮지 않게 함께 맞춰 둔다
  if (state.app) state.app.snapshot_dir = loc.is_default ? "" : loc.dir;
}

async function renderSnapshot() {
  try {
    showSnapshot(await api.snapshotLocationGet());
  } catch (e) {
    setMsg("snap-msg", errorText(e), "error");
  }
}

/** 폴더를 바꾸고 기존 스냅샷을 옮긴다. 다른 드라이브로 옮기면 1GB당 몇 초 걸린다 */
async function applySnapshot(dir: string) {
  const current = await api.snapshotLocationGet();
  if (current.count > 0) {
    const ok = await ask(
      `스냅샷 ${current.count}개(${formatBytes(current.bytes)})를 새 폴더로 옮깁니다.\n${current.dir}\n→ ${dir || current.default_dir}\n\n옮기는 동안 잠시 기다려 주세요.`,
      { title: "스냅샷 옮기기", kind: "info" },
    );
    if (!ok) return;
  }
  setMsg("snap-msg", current.count ? "옮기는 중…" : "저장하는 중…");
  try {
    const loc = await api.snapshotLocationSet(dir);
    showSnapshot(loc);
    const moved = loc.moved ? ` · ${loc.moved}개 옮김` : "";
    if (loc.failed.length) setMsg("snap-msg", `저장했지만 일부를 옮기지 못했습니다${moved}: ${loc.failed.join(" / ")}`, "error");
    else setMsg("snap-msg", `저장했습니다${moved}`, "ok");
  } catch (e) {
    setMsg("snap-msg", errorText(e), "error");
  }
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

  const hostSave = $<HTMLButtonElement>("docker-host-save");
  hostSave.addEventListener("click", () => busy(hostSave, () => applyDockerHost($<HTMLInputElement>("docker-host").value.trim())));
  $<HTMLInputElement>("docker-host").addEventListener("keydown", (e) => {
    if (e.key === "Enter") hostSave.click();
  });
  const hostReset = $<HTMLButtonElement>("docker-host-reset");
  hostReset.addEventListener("click", () => busy(hostReset, () => applyDockerHost("")));

  const pick = $<HTMLButtonElement>("snap-pick");
  pick.addEventListener("click", () =>
    busy(pick, async () => {
      const dir = await open({ directory: true, multiple: false, title: "스냅샷을 둘 폴더" });
      if (typeof dir === "string") $<HTMLInputElement>("snap-dir").value = dir;
    }),
  );
  const apply = $<HTMLButtonElement>("snap-apply");
  apply.addEventListener("click", () => busy(apply, () => applySnapshot($<HTMLInputElement>("snap-dir").value.trim())));
  $<HTMLInputElement>("snap-dir").addEventListener("keydown", (e) => {
    if (e.key === "Enter") apply.click();
  });
  const reset = $<HTMLButtonElement>("snap-reset");
  reset.addEventListener("click", () => busy(reset, () => applySnapshot("")));
}
