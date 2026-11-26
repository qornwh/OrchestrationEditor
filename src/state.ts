// 화면 사이에서 공유하는 상태와 화면 전환.
import type { AppSettings, ProjectView } from "./api";

export type ViewName = "run" | "project" | "knowledge" | "preflight" | "containers" | "app" | "home" | "help";

export const state: {
  app: AppSettings | null;
  project: ProjectView | null;
} = { app: null, project: null };

type Listener = (view: ViewName) => void;
const listeners: Listener[] = [];

export function onShow(fn: Listener) {
  listeners.push(fn);
}

/** 프로젝트와 상관없는 앱 전체 화면인지 */
export const isAppView = (view: ViewName) => view === "app" || view === "home" || view === "help";

/** 지금 보고 있는 화면 */
export let current: ViewName = "project";

export function show(view: ViewName) {
  current = view;
  // 앱 설정·현황·사용법은 프로젝트와 상관없는 화면이라 프로젝트 머리말과 탭을 숨긴다
  const bar = document.getElementById("project-bar");
  if (bar) bar.hidden = isAppView(view);
  const actions = document.getElementById("project-actions");
  if (actions) actions.hidden = view !== "project" || !state.project;
  document.querySelectorAll<HTMLElement>("[data-view]").forEach((sec) => {
    sec.hidden = sec.dataset.view !== view;
  });
  document.querySelectorAll<HTMLButtonElement>("[data-nav]").forEach((b) => {
    b.classList.toggle("active", b.dataset.nav === view);
    b.setAttribute("aria-current", b.dataset.nav === view ? "page" : "false");
  });
  listeners.forEach((fn) => fn(view));
}
