// 작업 컨테이너 탭의 "실행 환경" 패널: 이미지 준비(빌드·불러오기), 스냅샷 내보내기·불러오기.
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";

import { api, errorText, type EnvStatus } from "./api";
import { $, busy, el, formatBytes } from "./dom";
import { state } from "./state";

let status: EnvStatus | null = null;

/** 작업 컨테이너 만들기 칸에 기본으로 넣을 이미지 */
export function envImageTag(): string | null {
  return status?.image_present ? status.tag : null;
}

function logLine(text: string) {
  const box = $("env-log");
  box.hidden = false;
  box.textContent += `${text}\n`;
  box.scrollTop = box.scrollHeight;
}

export async function renderEnvironment() {
  const box = $("env-status");
  const path = state.project?.path;
  if (!path) {
    box.replaceChildren(el("span", { className: "muted small" }, "먼저 왼쪽에서 프로젝트를 여세요."));
    return;
  }
  try {
    status = await api.envStatus(path);
  } catch (e) {
    box.replaceChildren(el("span", { className: "msg error" }, errorText(e)));
    return;
  }
  const s = status;
  const row = (label: string, value: Node | string) => el("div", { className: "env-row" }, el("span", { className: "muted" }, label), value);
  if (!s.has_dockerfile) {
    box.replaceChildren(
      row("설계도", el("span", { className: "pill pill-muted" }, "없음")),
      el("p", { className: "hint" }, `${s.dockerfile} 파일을 만들면 이 프로젝트 전용 이미지를 준비할 수 있습니다.`),
    );
    return;
  }
  box.replaceChildren(
    row("설계도", el("span", { className: "mono small" }, s.dockerfile)),
    row("이미지", el("span", {}, el("span", { className: "mono small" }, s.tag ?? ""), " ", el("span", { className: s.image_present ? "pill pill-ok" : "pill pill-unknown" }, s.image_present ? "준비됨" : "없음"))),
    row(
      "스냅샷",
      s.snapshot
        ? el("span", {}, el("span", { className: "mono small" }, s.snapshot), ` (${formatBytes(s.snapshot_bytes ?? 0)})`)
        : el("span", { className: "muted small" }, "아직 없음 — 환경 준비를 하면 자동으로 저장됩니다"),
    ),
  );
  const input = document.getElementById("create-image") as HTMLInputElement | null;
  if (input && !input.value && s.image_present && s.tag) input.value = s.tag;
}

export function initEnvironment() {
  void listen<string>("env-log", (e) => logLine(e.payload));

  const prepare = $<HTMLButtonElement>("env-prepare");
  prepare.addEventListener("click", () =>
    busy(prepare, async () => {
      const path = state.project?.path;
      if (!path) return;
      $("env-log").textContent = "";
      logLine("실행 환경 준비를 시작합니다…");
      try {
        status = await api.envPrepare(path);
        logLine("완료");
      } catch (e) {
        logLine(`실패: ${errorText(e)}`);
      }
      await renderEnvironment();
    }),
  );

  const exp = $<HTMLButtonElement>("env-export");
  exp.addEventListener("click", () =>
    busy(exp, async () => {
      const path = state.project?.path;
      if (!path || !status?.tag) return;
      const dest = await save({
        title: "스냅샷 내보내기",
        defaultPath: `${status.tag.replace(/[:/]/g, "_")}.tar`,
        filters: [{ name: "Docker 이미지 스냅샷", extensions: ["tar"] }],
      });
      if (!dest) return;
      logLine(`내보내는 중: ${dest}`);
      try {
        const bytes = await api.envExport(path, dest);
        logLine(`내보냈습니다 (${formatBytes(bytes)}). 다른 PC의 앱에서 '스냅샷 불러오기'로 여세요`);
      } catch (e) {
        logLine(`실패: ${errorText(e)}`);
      }
    }),
  );

  const imp = $<HTMLButtonElement>("env-import");
  imp.addEventListener("click", () =>
    busy(imp, async () => {
      const path = state.project?.path;
      if (!path) return;
      const src = await open({ title: "스냅샷 불러오기", multiple: false, filters: [{ name: "Docker 이미지 스냅샷", extensions: ["tar"] }] });
      if (typeof src !== "string") return;
      $("env-log").textContent = "";
      logLine(`불러오는 중: ${src}`);
      try {
        status = await api.envImport(path, src);
        logLine(status.image_present ? "불러왔습니다" : "불러왔지만 이 프로젝트 설계도와 맞는 이미지가 없습니다");
      } catch (e) {
        logLine(`실패: ${errorText(e)}`);
      }
      await renderEnvironment();
    }),
  );
}
