// 실행 탭의 칸 너비를 끌어서 바꾼다.
// - 대화 | 작업 흐름 (창이 아주 넓어 둘이 나란히 놓일 때)
// - 왼쪽 | 팀원 칸
// 손잡이를 끌거나, 손잡이에 초점을 두고 ←/→ 로 바꾸고, 두 번 누르면 처음 너비로 돌아간다.
// 바꾼 너비는 이 PC에만 남는다 (화면 취향이라 프로젝트 설정에 넣지 않는다).

import { $ } from "./dom";

interface Spec {
  /** 손잡이 id */
  handle: string;
  /** 너비를 담는 CSS 변수와, 그 변수를 둘 요소 */
  prop: string;
  host: string;
  unit: "px" | "%";
  initial: number;
  /** 지금 칸 크기를 보고 허용 범위를 정한다 */
  range: (host: HTMLElement) => [number, number];
  /** 마우스 위치(x)를 값으로 바꾼다 */
  fromX: (host: HTMLElement, x: number) => number;
  step: number;
}

const SPECS: Spec[] = [
  {
    // 팀원 칸은 오른쪽에 있어서, 손잡이를 왼쪽으로 끌면 넓어진다
    handle: "resize-side",
    prop: "--side-w",
    host: "team-board",
    unit: "px",
    initial: 320,
    range: (b) => [240, Math.max(240, Math.min(720, b.clientWidth - 420))],
    fromX: (b, x) => b.getBoundingClientRect().right - x - 10,
    step: 20,
  },
  {
    // 대화 칸이 차지하는 몫 (나머지는 작업 흐름)
    handle: "resize-chat",
    prop: "--chat-w",
    host: "team-main",
    unit: "%",
    initial: 55,
    range: (m) => {
      const min = Math.min(45, (300 / Math.max(m.clientWidth, 1)) * 100);
      return [min, 100 - min];
    },
    fromX: (m, x) => {
      const r = m.getBoundingClientRect();
      return ((x - r.left - 10) / Math.max(r.width, 1)) * 100;
    },
    step: 3,
  },
];

const KEY = "oe.run-widths";

function load(): Record<string, number> {
  try {
    const v = JSON.parse(localStorage.getItem(KEY) ?? "{}");
    return v && typeof v === "object" ? v : {};
  } catch {
    return {};
  }
}

function save(all: Record<string, number>) {
  try {
    localStorage.setItem(KEY, JSON.stringify(all));
  } catch {
    // 저장하지 못해도 이번 화면에서는 바뀐 너비로 보인다
  }
}

const clamp = (v: number, [lo, hi]: [number, number]) => Math.min(hi, Math.max(lo, v));
const round = (s: Spec, v: number) => (s.unit === "px" ? Math.round(v) : Math.round(v * 10) / 10);

function apply(s: Spec, host: HTMLElement, value: number | null) {
  const handle = $(s.handle);
  if (value === null) {
    host.style.removeProperty(s.prop);
    handle.setAttribute("aria-valuenow", String(s.initial));
    return;
  }
  host.style.setProperty(s.prop, `${value}${s.unit}`);
  handle.setAttribute("aria-valuenow", String(value));
}

export function initResize() {
  const saved = load();
  for (const s of SPECS) {
    const handle = $(s.handle);
    const host = $(s.host);
    handle.setAttribute("aria-valuemin", "0");
    handle.setAttribute("aria-valuemax", s.unit === "%" ? "100" : "2000");
    let value: number | null = typeof saved[s.handle] === "number" ? saved[s.handle] : null;
    apply(s, host, value);

    const set = (v: number | null) => {
      value = v === null ? null : round(s, clamp(v, s.range(host)));
      apply(s, host, value);
    };
    const commit = () => {
      const all = load();
      if (value === null) delete all[s.handle];
      else all[s.handle] = value;
      save(all);
      // 너비에 맞춰 그리는 그림(작업 흐름)이 다시 그리게 알린다
      document.dispatchEvent(new CustomEvent("panel-resized"));
    };

    handle.addEventListener("pointerdown", (e) => {
      if (e.button !== 0) return;
      e.preventDefault();
      handle.setPointerCapture(e.pointerId);
      document.body.classList.add("col-resizing");
      handle.classList.add("dragging");
      const move = (ev: PointerEvent) => set(s.fromX(host, ev.clientX));
      const up = () => {
        handle.removeEventListener("pointermove", move);
        handle.removeEventListener("pointerup", up);
        handle.removeEventListener("pointercancel", up);
        document.body.classList.remove("col-resizing");
        handle.classList.remove("dragging");
        commit();
      };
      handle.addEventListener("pointermove", move);
      handle.addEventListener("pointerup", up);
      handle.addEventListener("pointercancel", up);
    });

    handle.addEventListener("dblclick", () => {
      set(null);
      commit();
    });

    handle.addEventListener("keydown", (e) => {
      // 팀원 칸 손잡이는 왼쪽으로 갈수록 팀원 칸이 넓어진다
      const dir = e.key === "ArrowLeft" ? -1 : e.key === "ArrowRight" ? 1 : 0;
      if (e.key === "Home" || e.key === "Escape") {
        e.preventDefault();
        set(null);
        commit();
        return;
      }
      if (!dir) return;
      e.preventDefault();
      const now = value ?? s.initial;
      set(now + (s.handle === "resize-side" ? -dir : dir) * s.step * (e.shiftKey ? 3 : 1));
      commit();
    });
  }

  // 창을 줄였을 때 저장된 너비가 너무 넓으면 맞춰 줄인다 (저장값은 그대로 둔다)
  window.addEventListener("resize", () => {
    const all = load();
    for (const s of SPECS) {
      const v = all[s.handle];
      const host = $(s.host);
      // 실행 탭이 가려져 있으면 크기를 잴 수 없다
      if (typeof v === "number" && host.clientWidth > 0) apply(s, host, round(s, clamp(v, s.range(host))));
    }
  });
}
