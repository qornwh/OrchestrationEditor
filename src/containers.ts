// 작업 컨테이너 화면: 컨테이너 표와 명령 실행.
import { api, errorText, type Provider, type TaskContainerInfo, type TaskStats } from "./api";
import { $, busy, el, formatBytes, setMsg } from "./dom";

let selectedTask: string | null = null;
const statsCache = new Map<string, TaskStats>();

function stateClass(s: string) {
  if (s === "running") return "pill pill-ok";
  if (s === "exited" || s === "dead") return "pill pill-muted";
  return "pill pill-unknown";
}

function renderTasks(tasks: TaskContainerInfo[]) {
  const body = $("task-rows");
  body.replaceChildren();
  if (tasks.length === 0) {
    body.append(
      el("tr", {}, el("td", { colSpan: 5, className: "empty" }, "아직 작업 컨테이너가 없습니다. 위에서 작업 ID와 이미지를 넣어 만드세요.")),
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

    const actions = el(
      "div",
      { className: "actions" },
      btn("선택", async () => selectTask(t.task_id)),
      btn("사용량", () => run(async () => { statsCache.set(t.task_id, await api.taskStats(t.task_id)); })),
      btn("턴 후 정지", () => run(() => api.stopTask(t.task_id, false))),
      btn("즉시 정지", () => run(() => api.stopTask(t.task_id, true))),
      btn("삭제", () => run(() => api.removeTask(t.task_id, false))),
      btn("볼륨까지 삭제", () => run(() => api.removeTask(t.task_id, true)), "danger"),
    );

    body.append(
      el(
        "tr",
        { className: t.task_id === selectedTask ? "selected" : "" },
        el("td", {}, el("div", { className: "mono" }, t.task_id), el("div", { className: "muted small mono" }, t.name)),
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
    renderTasks(await api.listTasks());
  } catch (e) {
    setMsg("create-msg", errorText(e), "error");
  }
}

function selectTask(taskId: string) {
  selectedTask = taskId;
  $("exec-target").textContent = `대상: ${taskId}`;
  document.querySelectorAll("#task-rows tr").forEach((tr) => {
    tr.classList.toggle("selected", tr.querySelector(".mono")?.textContent === taskId);
  });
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
