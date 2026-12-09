// 앱 시작점: 화면 전환, 첫 실행 마법사, 최근 프로젝트 열기.
import { api } from "./api";
import { initAppSettings, renderAppSettings } from "./appsettings";
import { initContainers, refreshTasks } from "./containers";
import { initEnvironment, renderEnvironment } from "./environment";
import { initKnowledge, renderKnowledge } from "./knowledge";
import { initTeam, renderTeam } from "./team";
import { $ } from "./dom";
import { initHelp, renderHelp } from "./help";
import { initHome, renderHome } from "./home";
import { refreshEngine } from "./engine";
import { runPreflight, initPreflight } from "./preflight";
import { initProject, openProject, renderTabs } from "./project";
import { onShow, show, state, type ViewName } from "./state";
import { initRemote, renderRemote } from "./remote";
import { isRemote, remoteLogin } from "./transport";
import { initWizard, openWizard } from "./wizard";
import { initResize } from "./resize";
import { initMaximize } from "./maximize";

function initNav() {
  document.querySelectorAll<HTMLButtonElement>("[data-nav]").forEach((b) =>
    b.addEventListener("click", () => show(b.dataset.nav as ViewName)),
  );
  onShow((view) => {
    if (view === "preflight") void runPreflight();
    if (view === "knowledge") void renderKnowledge();
    if (view === "run") void renderTeam();
    if (view === "home") void renderHome();
    if (view === "help") renderHelp();
    if (view === "app") {
      void renderAppSettings();
      void renderRemote();
    }
    if (view === "containers") {
      void refreshTasks();
      void renderEnvironment();
    }
  });
  $("engine-refresh").addEventListener("click", () => void refreshEngine());
}

window.addEventListener("DOMContentLoaded", async () => {
  // 모바일 접속(폰 브라우저): 등록된 기기인지 먼저 확인한다. 아니면 안내만 보여 주고 멈춘다
  if (isRemote) {
    document.body.classList.add("remote");
    const problem = await remoteLogin();
    if (problem) {
      $("remote-gate-text").textContent = problem;
      $("remote-gate").hidden = false;
      return;
    }
  }
  initNav();
  initPreflight();
  initContainers();
  initEnvironment();
  initKnowledge();
  initTeam();
  initResize();
  initMaximize();
  initAppSettings();
  initHome();
  initHelp();
  if (!isRemote) initRemote();
  initWizard();
  // 앱을 열면 실행 탭(목표 입력)부터 보여준다
  show("run");
  void refreshEngine();

  state.app = await api.appSettingsGet();
  await initProject();
  renderTabs();
  // 왼쪽 아래 사용량 한 줄을 채운다 (화면을 열지 않아도 보이게)
  void renderHome();
  const last = state.app.last_project ?? state.app.recent_projects[state.app.recent_projects.length - 1];
  if (!state.app.setup_done && !isRemote) {
    openWizard();
  } else if (last) {
    await openProject(last);
  }
});
