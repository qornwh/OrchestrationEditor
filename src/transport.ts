// 통신 계층 (기획서 21.3). 같은 화면이 두 곳에서 돈다:
// - PC 앱 창: Tauri의 invoke / listen
// - 폰 브라우저(모바일 접속): 앱 내장 서버의 /api/call/<명령> 과 /events WebSocket
// 화면 코드는 어느 쪽인지 몰라도 되게 call / on 만 쓴다.
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ask as tauriAsk, message as tauriMessage } from "@tauri-apps/plugin-dialog";

/** 폰 브라우저 등 앱 창 밖에서 열렸는지 */
export const isRemote = !("__TAURI_INTERNALS__" in window);

async function post<T>(url: string, body: unknown): Promise<T> {
  let res: Response;
  try {
    res = await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body ?? {}) });
  } catch {
    throw "PC 앱에 연결할 수 없습니다. PC와 앱이 켜져 있는지 확인하세요";
  }
  const data = await res.json().catch(() => null);
  // 오류는 Tauri와 같이 문자열로 던진다 (errorText가 그대로 보여 준다)
  if (!res.ok) throw typeof data === "string" ? data : `요청이 실패했습니다 (${res.status})`;
  return data as T;
}

export function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return isRemote ? post<T>(`/api/call/${cmd}`, args) : invoke<T>(cmd, args);
}

/** 폰에서 고른 사진·파일을 PC 앱으로 올린다 (모바일 접속 전용). 저장된 PC 경로를 돌려준다 */
export async function upload<T>(url: string, query: Record<string, string>, file: Blob): Promise<T> {
  let res: Response;
  try {
    res = await fetch(`${url}?${new URLSearchParams(query)}`, { method: "POST", headers: { "Content-Type": "application/octet-stream" }, body: file });
  } catch {
    throw "PC 앱에 연결할 수 없습니다. PC와 앱이 켜져 있는지 확인하세요";
  }
  const data = await res.json().catch(() => null);
  if (!res.ok) throw typeof data === "string" ? data : res.status === 413 ? "파일이 너무 큽니다 (25MB까지)" : `올리지 못했습니다 (${res.status})`;
  return data as T;
}

/** 확인 창. 앱 창에서는 Tauri 대화 상자, 폰 브라우저에서는 브라우저의 확인 창 */
export async function ask(message: string, options?: { title?: string; kind?: "info" | "warning" | "error"; okLabel?: string; cancelLabel?: string }): Promise<boolean> {
  return isRemote ? window.confirm(message) : tauriAsk(message, options);
}

/** 알림 창 (확인 버튼만). 앱 창에서는 Tauri 메시지 박스, 폰 브라우저에서는 브라우저의 알림 창 */
export async function notify(message: string, options?: { title?: string; kind?: "info" | "warning" | "error" }): Promise<void> {
  if (isRemote) window.alert(message);
  else await tauriMessage(message, options);
}

// ---- 이벤트 ----

type Handler = (payload: unknown) => void;
const handlers = new Map<string, Handler[]>();
let socket: WebSocket | null = null;
let retry = 1000;

/** 연결이 끊겼다 다시 붙었거나 이벤트를 놓쳤을 때: 화면이 상태를 다시 읽게 알린다 */
function resync() {
  document.dispatchEvent(new CustomEvent("remote-resync"));
}

function connect() {
  if (socket) return;
  const ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/events`);
  socket = ws;
  let opened = false;
  ws.onopen = () => {
    opened = true;
    retry = 1000;
    resync();
  };
  ws.onmessage = (m) => {
    try {
      const { event, payload } = JSON.parse(String(m.data)) as { event: string; payload: unknown };
      if (event === "resync") return resync();
      handlers.get(event)?.forEach((h) => h(payload));
    } catch {
      /* 모르는 모양이면 버린다 */
    }
  };
  ws.onclose = () => {
    socket = null;
    // 폰 화면을 껐다 켜면 끊겨 있다. 점점 간격을 늘려 다시 붙는다
    window.setTimeout(connect, retry);
    if (!opened) retry = Math.min(retry * 2, 15000);
  };
}

export function on<T>(event: string, handler: (payload: T) => void) {
  if (!isRemote) {
    void listen<T>(event, (e) => handler(e.payload));
    return;
  }
  handlers.set(event, [...(handlers.get(event) ?? []), handler as Handler]);
  connect();
}

if (isRemote) {
  // 이미 열어 둔 탭에서 QR 주소(#pair=…)로 옮겨 오면 주소의 # 뒤만 바뀌어 화면이 다시 뜨지 않는다. 등록이 되게 새로 읽는다
  window.addEventListener("hashchange", () => {
    if (/[#&]pair=/.test(location.hash)) location.reload();
  });
  // 화면이 다시 보이면 바로 다시 붙고 상태를 맞춘다 (기다리는 중인 재시도를 앞당긴다)
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible" || handlers.size === 0) return;
    if (socket?.readyState === WebSocket.OPEN) resync();
    else connect();
  });
}

// ---- 기기 등록 ----

/** 폰 브라우저가 등록된 기기인지 확인하고, 주소에 등록 코드(#pair=…)가 있으면 등록한다.
 *  등록되지 않았으면 안내 문구를 돌려준다 (등록됐으면 null). */
export async function remoteLogin(): Promise<string | null> {
  const code = /[#&]pair=([0-9a-f]+)/.exec(location.hash)?.[1];
  // 코드는 한 번만 쓴다. 주소창과 방문 기록에 남지 않게 바로 지운다
  if (code) history.replaceState(null, "", location.pathname);
  try {
    const s = (await (await fetch("/api/session")).json()) as { paired: boolean };
    if (s.paired) return null;
    if (code) {
      await post("/api/pair", { code });
      return null;
    }
  } catch (e) {
    return typeof e === "string" ? e : "PC 앱에 연결할 수 없습니다. PC와 앱이 켜져 있는지 확인하세요";
  }
  return "등록되지 않은 기기입니다. PC 앱의 앱 설정 → 모바일 접속에서 QR 코드를 만들어 이 폰으로 찍어 주세요.";
}
