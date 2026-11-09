// 상단 Docker 연결 상태 표시.
import { api, errorText, type EngineStatus } from "./api";
import { $ } from "./dom";

export async function refreshEngine(): Promise<EngineStatus | null> {
  const pill = $("engine-pill");
  const detail = $("engine-detail");
  try {
    const s = await api.dockerStatus();
    if (s.reachable) {
      pill.textContent = "Docker 연결됨";
      pill.className = "pill pill-ok";
      detail.textContent = [s.version && `엔진 ${s.version}`, s.os].filter(Boolean).join(" · ");
      detail.title = "";
    } else {
      pill.textContent = "Docker 연결 안 됨";
      pill.className = "pill pill-bad";
      detail.textContent = "";
      detail.title = s.error ?? "";
    }
    return s;
  } catch (e) {
    pill.textContent = "Docker 확인 실패";
    pill.className = "pill pill-bad";
    detail.textContent = errorText(e);
    return null;
  }
}
