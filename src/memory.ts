// 프로젝트 메모리 (지식 탭 아래): 팀이 실행마다 이어 쓰는 노트와 공유 산출물.
// 노트는 팀원이 /team/notes.md에 덧붙이고 리더가 정리한다. 사람도 여기서 보고 고칠 수 있다.
import { ask } from "@tauri-apps/plugin-dialog";

import { api, errorText, type ProjectMemory } from "./api";
import { busy, el, setMsg } from "./dom";

/** 지식 탭을 그릴 때 함께 그린다. 프로젝트가 없으면 비워 둔다 */
export async function renderMemory(project: string | null) {
  const box = document.getElementById("kb-memory");
  if (!box) return;
  if (!project) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  let mem: ProjectMemory;
  try {
    mem = await api.memoryGet(project);
  } catch (e) {
    box.replaceChildren(el("p", { className: "msg error" }, errorText(e)));
    return;
  }

  const msg = el("span", { className: "msg", role: "status" });
  const text = el("textarea", {
    className: "mono kb-body memory-notes",
    value: mem.notes,
    spellcheck: false,
    disabled: mem.locked,
    placeholder: "아직 비어 있습니다. 팀을 돌리면 팀원이 알아낸 사실(크레이트 구조, 테스트 돌리는 법, 기준 빌드 위치 등)을 여기에 적습니다.",
  });
  text.setAttribute("aria-label", "팀 노트");

  const save = el("button", { type: "button", className: "primary", textContent: "노트 저장", disabled: mem.locked });
  save.addEventListener("click", () =>
    busy(save, async () => {
      try {
        await api.memorySave(project, text.value);
        setMsg(msg, "저장했습니다. 다음 실행부터 팀이 이 노트를 봅니다.", "ok");
      } catch (e) {
        setMsg(msg, errorText(e), "error");
      }
    }),
  );

  const clearNotes = el("button", { type: "button", textContent: "노트 비우기", disabled: mem.locked });
  clearNotes.addEventListener("click", () =>
    busy(clearNotes, async () => {
      if (!(await ask("팀 노트를 모두 지울까요? 다음 실행의 팀은 처음부터 다시 조사합니다.", { title: "노트 비우기", kind: "warning" }))) return;
      try {
        await api.memorySave(project, "");
        text.value = "";
        setMsg(msg, "노트를 비웠습니다.", "ok");
      } catch (e) {
        setMsg(msg, errorText(e), "error");
      }
    }),
  );

  const clearCache = el("button", { type: "button", textContent: "공유 산출물 비우기", disabled: mem.locked });
  clearCache.addEventListener("click", () =>
    busy(clearCache, async () => {
      if (!(await ask("기준 빌드 같은 공유 산출물(/team/cache)을 지울까요? 노트는 남습니다. 팀 컨테이너도 정리되지만 대화 세션은 남습니다.", { title: "공유 산출물 비우기", kind: "warning" }))) return;
      try {
        await api.memoryClearCache(project);
        setMsg(msg, "공유 산출물을 비웠습니다.", "ok");
      } catch (e) {
        setMsg(msg, errorText(e), "error");
      }
    }),
  );

  box.replaceChildren(
    el(
      "div",
      { className: "panel-head" },
      el("h2", {}, "프로젝트 메모리"),
      el("div", { className: "head-actions" }, msg, clearCache, clearNotes, save),
    ),
    el(
      "p",
      { className: "muted small" },
      mem.locked
        ? "팀이 일하는 중이라 고칠 수 없습니다. 팀원이 적는 내용은 턴이 끝날 때마다 여기에 반영됩니다."
        : "팀원이 알아낸 사실을 적어 두는 노트입니다. 다음 실행의 팀은 이 노트를 먼저 읽고, 이미 적힌 것은 다시 조사하지 않습니다. 틀린 내용은 직접 고치세요.",
    ),
    text,
    el("p", { className: "muted small mono" }, `노트 위치: ${mem.dir} (프로젝트 폴더와 함께 옮겨집니다) · 공유 산출물: Docker 볼륨 ${mem.volume} (이 PC 전용)`),
  );
}
