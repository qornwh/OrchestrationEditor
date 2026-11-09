// 작은 DOM 도우미. 프레임워크 없이 화면을 그린다.

export const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Partial<HTMLElementTagNameMap[K]> & { dataset?: Record<string, string> } = {},
  ...children: (Node | string | null | false)[]
): HTMLElementTagNameMap[K] {
  const { dataset, ...rest } = props;
  const node = Object.assign(document.createElement(tag), rest);
  if (dataset) Object.assign(node.dataset, dataset);
  node.append(...(children.filter(Boolean) as (Node | string)[]));
  return node;
}

export function setMsg(target: string | HTMLElement, text: string, kind: "ok" | "error" | "" = "") {
  const node = typeof target === "string" ? $(target) : target;
  node.textContent = text;
  node.className = `msg ${kind}`;
}

/** 작업하는 동안 버튼을 잠근다. */
export async function busy(button: HTMLButtonElement, work: () => Promise<void>) {
  button.disabled = true;
  try {
    await work();
  } finally {
    button.disabled = false;
  }
}

export function formatBytes(n: number): string {
  if (n <= 0) return "0";
  const units = ["B", "KiB", "MiB", "GiB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v.toFixed(i === 0 ? 0 : 1)} ${units[i]}`;
}
