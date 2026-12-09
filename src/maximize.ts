// 실행 탭의 칸을 창 가득 크게 본다.
// 칸마다 오른쪽 위에 버튼을 붙인다. 누르면 그 칸이 창을 가득 채우고, 같은 버튼이나 Esc로 되돌린다.
// 칸의 내용은 그릴 때마다 통째로 바뀌므로(replaceChildren), 버튼이 지워지면 다시 붙인다.
// 화면 모양은 styles.css의 .maxable / .maxed / .max-btn 이 정한다.

import { $ } from "./dom";

const TARGETS: { id: string; name: string }[] = [
  { id: "team-review", name: "결과" },
  { id: "team-chat", name: "대화" },
  { id: "team-flow", name: "작업 흐름" },
  { id: "team-side", name: "팀원" },
  { id: "team-history", name: "지난 실행" },
];

/** 지금 크게 보는 칸 (한 번에 하나) */
let current: HTMLElement | null = null;
const buttons = new Map<HTMLElement, { btn: HTMLButtonElement; name: string }>();

function sync(target: HTMLElement) {
  const b = buttons.get(target);
  if (!b) return;
  const on = target === current;
  b.btn.title = on ? "원래 크기로 (Esc)" : "크게 보기";
  b.btn.setAttribute("aria-label", on ? `${b.name} 원래 크기로` : `${b.name} 크게 보기`);
  b.btn.setAttribute("aria-pressed", String(on));
}

/** 맨 아래를 보고 있던 스크롤 칸 (크기가 바뀐 뒤에도 맨 아래를 보게 한다) */
function atBottom(box: HTMLElement): HTMLElement[] {
  return [...box.querySelectorAll<HTMLElement>(".timeline, .flow-scroll, .run-log")].filter((s) => s.clientHeight > 0 && s.scrollTop + s.clientHeight >= s.scrollHeight - 40);
}

// 크게 보던 칸이 화면에서 사라지면(팀이 다시 시작해 결과 칸이 숨는 경우 등) 원래대로 돌린다.
// 그러지 않으면 다음에 그 칸이 나타날 때 갑자기 창을 가득 덮는다
const gone = new ResizeObserver(() => {
  if (current && current.getClientRects().length === 0) setMax(null);
});

function setMax(target: HTMLElement | null) {
  if (target === current) return;
  const follow = [current, target].flatMap((b) => (b ? atBottom(b) : []));
  const prev = current;
  current = target;
  if (prev) {
    prev.classList.remove("maxed");
    gone.unobserve(prev);
    sync(prev);
  }
  if (target) {
    target.classList.add("maxed");
    gone.observe(target);
    sync(target);
  }
  for (const s of follow) s.scrollTop = s.scrollHeight;
  // 칸 크기가 바뀌었다: 너비에 맞춰 그리는 그림(작업 흐름)이 다시 그리게 알린다
  document.dispatchEvent(new CustomEvent("panel-resized"));
}

/** 다른 칸을 보여 줘야 할 때 부른다: 그 칸이 아닌 것을 크게 보고 있으면 원래대로 돌린다 */
export function revealPanel(id: string) {
  if (current && current.id !== id) setMax(null);
}

export function initMaximize() {
  for (const { id, name } of TARGETS) {
    const target = $(id);
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "max-btn";
    buttons.set(target, { btn, name });
    target.classList.add("maxable");
    sync(target);
    btn.addEventListener("click", (e) => {
      e.stopPropagation();
      setMax(current === target ? null : target);
    });

    // 내용을 다시 그리면 버튼도 같이 지워진다. 초점을 갖고 있었으면 초점도 돌려준다.
    // 지워질 때도 blur가 난다 (지워지기 직전에). 그래서 blur 직후에 버튼이 아직 화면에 붙어 있을 때만
    // "사람이 초점을 옮겼다"로 본다
    let focused = false;
    btn.addEventListener("focus", () => (focused = true));
    btn.addEventListener("blur", () =>
      queueMicrotask(() => {
        if (btn.isConnected) focused = false;
      }),
    );
    target.append(btn);
    new MutationObserver(() => {
      if (btn.parentElement === target) return;
      target.append(btn);
      if (focused) btn.focus({ preventScroll: true });
    }).observe(target, { childList: true });
  }

  document.addEventListener("keydown", (e) => {
    if (e.key !== "Escape" || !current || e.isComposing) return;
    // 시작 안내가 위에 떠 있으면 Esc는 그쪽 것이다
    if (!$("wizard").hidden) return;
    const b = buttons.get(current)?.btn;
    e.preventDefault();
    setMax(null);
    b?.focus({ preventScroll: true });
  });

  // 폰 배치로 넘어가면 칸이 이미 화면을 가득 쓴다 (버튼도 숨는다)
  window.matchMedia("(max-width: 760px)").addEventListener("change", (e) => {
    if (e.matches) setMax(null);
  });
}
