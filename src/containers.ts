// 작업 컨테이너 화면: 컨테이너 표와 명령 실행.
//
// 표는 앱이 만든 모든 컨테이너를 보여 준다. 지금 프로젝트 팀의 컨테이너는 위로 올리고
// "team-ab12cd-m3" 대신 "펜 입력 담당"처럼 팀원 이름을 함께 보여 준다.
import { ask } from "@tauri-apps/plugin-dialog";

import { api, errorText, type Provider, type TaskContainerInfo, type TaskStats } from "./api";
import { $, busy, el, formatBytes, setMsg } from "./dom";
import { state } from "./state";

let selectedTask: string | null = null;
const statsCache = new Map<string, TaskStats>();

function stateClass(s: string) {
  if (s === "running") return "pill pill-ok";
  if (s === "exited" || s === "dead") return "pill pill-muted";
  return "pill pill-unknown";
}

/** 지금 프로젝트 팀의 컨테이너 이름 → 팀원 이름 (리더 포함). 팀 기록이 없으면 비어 있다 */
async function teamNames(): Promise<Map<string, string>> {
  const names = new Map<string, string>();
  const path = state.project?.path;
  if (!path) return names;
  try {
    const team = await api.teamState(path);
    for (const m of team.members) {
      if (!m.container) continue;
      names.set(m.container, m.name);
      // 리더 컨테이너는 팀원 컨테이너와 같은 접두사에 -lead가 붙는다
      names.set(m.container.replace(/-m\d+$/, "-lead"), "리더");
    }
  } catch {
    /* 팀 상태를 못 읽으면 이름 없이 보여 준다 */
  }
  return names;
}

function renderTasks(all: TaskContainerInfo[], names: Map<string, string>) {
  const body = $("task-rows");
  body.replaceChildren();
  // 지금 프로젝트 팀 컨테이너를 먼저
  const tasks = [...all].sort((a, b) => Number(names.has(b.task_id)) - Number(names.has(a.task_id)));
  if (tasks.length === 0) {
    body.append(
      el("tr", {}, el("td", { colSpan: 5, className: "empty" }, "작업 컨테이너가 없습니다. 실행 탭에서 팀에게 일을 맡기면 팀원마다 하나씩 생깁니다.")),
    );
    return;
  }
  for (const t of tasks) {
    const stats = statsCache.get(t.task_id);
    const statsText = stats
      ? `${stats.cpu_percent.toFixed(1)}% · ${formatBytes(stats.memory_used_bytes)} / ${formatBytes(stats.memory_limit_bytes)}`
      : "—";

    const btn = (label: string, onClick: () => Promise<void>, cls = "") => {
      const b = el("button", { type: "button", textContent: label, className: cls });
      b.addEventListener("click", () => busy(b, onClick));
      return b;
    };

    const run = async (work: () => Promise<void>) => {
      try {
        await work();
        setMsg("create-msg", "");
      } catch (e) {
        setMsg("create-msg", errorText(e), "error");
      }
      await refreshTasks();
    };

    const who = names.get(t.task_id);
    const label = who ? `${who} (${t.task_id})` : t.task_id;
    // 지우기 전에 묻는다. 볼륨을 지우면 그 팀원의 Claude 세션 기록이 사라져 '이어서 하기'가 처음부터 다시 한다
    const remove = (volumes: boolean) =>
      run(async () => {
        const ok = await ask(
          volumes
            ? `${label} 컨테이너와 볼륨을 지울까요?

볼륨에는 이 팀원의 세션 기록과 내려받은 크레이트·패키지가 있습니다. 지우면 '이어서 하기' 때 이 팀원은 처음부터 다시 시작합니다.`
            : `${label} 컨테이너를 지울까요?

볼륨은 남기므로 다음 실행 때 컨테이너만 새로 만들고 세션은 이어집니다.`,
          { title: "컨테이너 삭제", kind: "warning" },
        );
        if (ok) await api.removeTask(t.task_id, volumes);
      });
    const running = t.state === "running";
    const actions = el(
      "div",
      { className: "actions" },
      btn("명령", async () => selectTask(t.task_id)),
      ...(running ? [btn("정지", () => run(() => api.stopTask(t.task_id, true)))] : []),
      btn("삭제", () => remove(false)),
      btn("볼륨까지 삭제", () => remove(true), "danger"),
    );

    body.append(
      el(
        "tr",
        { className: t.task_id === selectedTask ? "selected" : "" },
        el(
          "td",
          { dataset: { task: t.task_id } },
          who ? el("div", {}, el("strong", {}, who)) : null,
          el("div", { className: who ? "muted small mono" : "mono" }, t.task_id),
        ),
        el("td", {}, el("span", { className: stateClass(t.state) }, t.state), el("div", { className: "muted small" }, t.status)),
        el("td", { className: "mono small image-cell", title: t.image }, t.image),
        el("td", { className: "small num" }, statsText),
        el("td", {}, actions),
      ),
    );
  }
}

export async function refreshTasks() {
  try {
    const [tasks, names] = await Promise.all([api.listTasks(), teamNames()]);
    renderTasks(tasks, names);
    // 켜져 있는 컨테이너는 CPU·메모리를 바로 채운다 (하나씩 1초 남짓 걸려서 표를 먼저 그린 뒤)
    const fresh = tasks.filter((t) => t.state === "running" && !statsCache.has(t.task_id));
    if (fresh.length) {
      await Promise.all(fresh.map(async (t) => statsCache.set(t.task_id, await api.taskStats(t.task_id).catch(() => null as unknown as TaskStats))));
      for (const t of fresh) if (!statsCache.get(t.task_id)) statsCache.delete(t.task_id);
      renderTasks(tasks, names);
    }
  } catch (e) {
    setMsg("create-msg", errorText(e), "error");
    // 표에 "불러오는 중…"이 남지 않게 못 읽은 이유를 표 안에도 적는다
    $("task-rows").replaceChildren(el("tr", {}, el("td", { colSpan: 5, className: "empty" }, "컨테이너 목록을 읽지 못했습니다. Docker가 켜져 있는지 확인하세요.")));
  }
}

function selectTask(taskId: string) {
  selectedTask = taskId;
  $("exec-target").textContent = `대상: ${taskId}`;
  document.querySelectorAll<HTMLElement>("#task-rows tr").forEach((tr) => {
    tr.classList.toggle("selected", tr.querySelector<HTMLElement>("[data-task]")?.dataset.task === taskId);
  });
  // 명령 입력칸으로 바로 데려간다
  $("exec-cmd").scrollIntoView({ behavior: "smooth", block: "center" });
  $<HTMLInputElement>("exec-cmd").focus();
}

export function initContainers() {
  $("tasks-refresh").addEventListener("click", () => void refreshTasks());

  $("create-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const button = (e.target as HTMLFormElement).querySelector("button") as HTMLButtonElement;
    const taskId = $<HTMLInputElement>("create-task-id").value;
    const image = $<HTMLInputElement>("create-image").value;
    void busy(button, async () => {
      setMsg("create-msg", "이미지를 확인하고 컨테이너를 만드는 중…");
      try {
        const info = await api.createTask(taskId, image);
        setMsg("create-msg", `${info.task_id} 시작됨 (${info.name})`, "ok");
        selectTask(info.task_id);
      } catch (err) {
        setMsg("create-msg", errorText(err), "error");
      }
      await refreshTasks();
    });
  });

  $("exec-form").addEventListener("submit", (e) => {
    e.preventDefault();
    const button = (e.target as HTMLFormElement).querySelector("button") as HTMLButtonElement;
    const out = $("exec-output");
    const meta = $("exec-meta");
    if (!selectedTask) {
      out.textContent = "먼저 작업 컨테이너 표에서 '선택'을 누르세요.";
      return;
    }
    const task = selectedTask;
    const cmd = $<HTMLInputElement>("exec-cmd").value;
    const inject = ($<HTMLSelectElement>("exec-inject").value || null) as Provider | null;
    const timeout = Number($<HTMLInputElement>("exec-timeout").value) || 60;
    void busy(button, async () => {
      out.textContent = "실행 중…";
      meta.replaceChildren();
      try {
        const r = await api.exec(task, ["sh", "-c", cmd], inject, timeout);
        const tags: [string, string][] = [
          [r.timed_out ? "시간 초과" : `종료 코드 ${r.exit_code}`, r.exit_code === 0 ? "pill pill-ok" : "pill pill-bad"],
        ];
        if (r.truncated) tags.push(["출력 잘림", "pill pill-unknown"]);
        if (r.secret_leak_detected) tags.push(["출력에 토큰이 나타나 가림", "pill pill-bad"]);
        meta.append(...tags.map(([t, c]) => el("span", { className: c }, t)));
        out.textContent = [r.stdout, r.stderr && `--- stderr ---\n${r.stderr}`].filter(Boolean).join("\n") || "(출력 없음)";
      } catch (err) {
        out.textContent = errorText(err);
      }
    });
  });
}
