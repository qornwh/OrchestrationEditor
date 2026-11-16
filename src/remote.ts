// 앱 설정 > 모바일 접속 (기획서 21장). PC 앱 창에서만 보인다.
// 스위치 하나로 켜고, QR 코드로 폰을 등록한다. 나머지(서버, Tailscale 연결)는 앱이 알아서 한다.
import { api, errorText, type RemoteStatus } from "./api";
import { $, busy, el, setMsg } from "./dom";
import { on } from "./transport";

let pairTimer: number | undefined;

function clearPair() {
  window.clearTimeout(pairTimer);
  $("remote-pair").replaceChildren();
  $("remote-pair").hidden = true;
}

function draw(s: RemoteStatus) {
  const toggle = $<HTMLButtonElement>("remote-toggle");
  toggle.textContent = s.enabled ? "끄기" : "켜기";
  toggle.className = s.enabled ? "" : "primary";
  toggle.dataset.next = String(!s.enabled);

  const pill = $("remote-pill");
  pill.textContent = s.running ? "켜짐" : s.enabled ? "켜지 못함" : "꺼짐";
  pill.className = `pill ${s.running ? "pill-ok" : s.enabled ? "pill-bad" : "pill-muted"}`;

  const lines: (HTMLElement | null)[] = [];
  if (s.error) lines.push(el("p", { className: "msg error" }, s.error));
  if (s.running) {
    if (s.tailscale_url) {
      lines.push(el("p", {}, "폰에서 여는 주소: ", el("span", { className: "mono" }, s.tailscale_url)));
    } else if (!s.tailscale_installed) {
      lines.push(
        el(
          "p",
          { className: "msg warn" },
          "이 PC에 Tailscale이 없어 폰에서는 아직 열 수 없습니다. PC와 폰에 Tailscale을 설치하고 같은 계정으로 로그인한 뒤, 여기서 껐다 켜 주세요.",
        ),
      );
    }
    if (s.tailscale_note) lines.push(el("p", { className: "msg warn" }, s.tailscale_note));
    lines.push(el("p", { className: "muted small" }, "이 PC에서 확인하는 주소: ", el("span", { className: "mono" }, s.local_url)));
  }
  $("remote-info").replaceChildren(...lines.filter((x): x is HTMLElement => x !== null));

  $("remote-pair-start").hidden = !s.running;
  if (!s.running) clearPair();

  const rows = s.devices.map((d) => {
    const remove = el("button", { type: "button", textContent: "등록 지우기" });
    remove.addEventListener("click", () =>
      busy(remove, async () => {
        try {
          draw(await api.remoteDeviceRemove(d.id));
        } catch (e) {
          setMsg("remote-msg", errorText(e), "error");
        }
      }),
    );
    const added = new Date(d.added * 1000).toLocaleString("ko-KR", { month: "long", day: "numeric", hour: "2-digit", minute: "2-digit" });
    return el("div", { className: "remote-device" }, el("strong", {}, d.name), el("span", { className: "muted small" }, `${added}에 등록`), remove);
  });
  $("remote-devices").replaceChildren(
    ...(rows.length ? rows : s.running ? [el("p", { className: "muted small" }, "등록된 기기가 없습니다. 아래 버튼으로 QR 코드를 만들어 폰으로 찍으세요.")] : []),
  );
}

export async function renderRemote() {
  try {
    draw(await api.remoteStatus());
  } catch (e) {
    setMsg("remote-msg", errorText(e), "error");
  }
}

export function initRemote() {
  const toggle = $<HTMLButtonElement>("remote-toggle");
  toggle.addEventListener("click", () =>
    busy(toggle, async () => {
      setMsg("remote-msg", toggle.dataset.next === "true" ? "켜는 중…" : "끄는 중…");
      try {
        draw(await api.remoteSetEnabled(toggle.dataset.next === "true"));
        setMsg("remote-msg", "");
      } catch (e) {
        setMsg("remote-msg", errorText(e), "error");
      }
    }),
  );

  const start = $<HTMLButtonElement>("remote-pair-start");
  start.addEventListener("click", () =>
    busy(start, async () => {
      try {
        const p = await api.remotePairStart();
        const qr = el("div", { className: "remote-qr" });
        // 앱이 직접 만든 SVG라 그대로 넣는다
        qr.innerHTML = p.qr_svg;
        const box = $("remote-pair");
        box.hidden = false;
        box.replaceChildren(
          qr,
          el(
            "div",
            { className: "remote-pair-text" },
            el("strong", {}, p.reachable ? "폰 카메라로 찍으세요" : "이 주소는 이 PC에서만 열립니다"),
            el("p", { className: "muted small" }, p.reachable ? "5분 안에 한 번만 쓸 수 있습니다. 등록한 폰은 다음부터 주소만 열면 됩니다." : "Tailscale이 연결되면 폰에서 찍을 수 있는 QR 코드가 됩니다. 지금은 이 PC의 브라우저에서 아래 주소를 열어 확인할 수 있습니다."),
            el("p", { className: "mono small remote-url" }, p.url),
          ),
        );
        window.clearTimeout(pairTimer);
        pairTimer = window.setTimeout(clearPair, Math.max(0, p.expires * 1000 - Date.now()));
      } catch (e) {
        setMsg("remote-msg", errorText(e), "error");
      }
    }),
  );

  // 폰이 등록됐거나, 앱을 켠 뒤 서버가 준비됐을 때 다시 그린다
  on("remote-changed", () => {
    clearPair();
    void renderRemote();
  });
}
