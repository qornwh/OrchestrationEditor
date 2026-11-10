// Rust 명령(src-tauri/src/commands.rs, settings_commands.rs)과 1:1로 맞춘 호출 함수와 타입.
import { invoke } from "@tauri-apps/api/core";

export type Provider = "claude" | "codex" | "gemini" | "grok";

export interface EngineStatus {
  reachable: boolean;
  version: string | null;
  api_version: string | null;
  os: string | null;
  error: string | null;
}

export interface TaskContainerInfo {
  task_id: string;
  container_id: string;
  name: string;
  image: string;
  state: string;
  status: string;
}

export interface ExecResult {
  exit_code: number | null;
  stdout: string;
  stderr: string;
  timed_out: boolean;
  truncated: boolean;
  secret_leak_detected: boolean;
}

export interface TaskStats {
  cpu_percent: number;
  memory_used_bytes: number;
  memory_limit_bytes: number;
  pids: number;
}

export interface CredentialInfo {
  provider: Provider;
  saved: boolean;
  saved_at: number | null;
  masked: string | null;
}

export interface CredentialOverview {
  dir: string;
  items: CredentialInfo[];
}

// ---- 설정 ----

export type ConfirmBeforeRun = "plan" | "plan_and_budget";

export interface AppSettings {
  setup_done: boolean;
  run: { max_parallel: number; max_rounds: number; budget_minutes: number };
  confirm_before_run: ConfirmBeforeRun;
  /** 열려 있는 프로젝트 탭 (탭 순서) */
  recent_projects: string[];
  last_project: string | null;
}

export interface Role {
  name: string;
  provider: Provider;
  can_write: boolean;
}

export interface ProjectSettings {
  project: { name: string };
  environment: { image: string; network: string[]; memory: string; cpus: number };
  policy: { protected: string[]; merge: "branch" | "patch" };
  roles: Role[];
  /** 비어 있으면 Rust가 생략해서 보낸다 */
  meta?: { unconfirmed: string[] };
}

export interface ProjectView {
  path: string;
  saved: boolean;
  settings: ProjectSettings;
  raw: string;
  notes: string[];
  file: string;
  /** 초안일 때 감지한 프로젝트 종류 id */
  stack: string | null;
  /** 초안일 때 빈 폴더였는지 */
  empty: boolean;
}


export interface Issue {
  level: "block" | "warn";
  field: string;
  message: string;
}

export interface PreflightReport {
  ready: boolean;
  saved: boolean;
  issues: Issue[];
}

// ---- 실행 환경 ----

export interface EnvStatus {
  has_dockerfile: boolean;
  dockerfile: string;
  tag: string | null;
  image_present: boolean;
  snapshot: string | null;
  snapshot_bytes: number | null;
}

// ---- 실행 ----

export interface PlanTask {
  id: string;
  title: string;
  role: string;
  owns: string[];
  deps: string[];
  brief: string;
  done: string[];
}

export interface Plan {
  goal: string;
  assumptions: string[];
  tasks: PlanTask[];
  goal_done: string[];
  limits: { max_parallel: number; max_rounds: number; budget_minutes: number };
}

export interface PlanInfo {
  file: string;
  goal: string;
  tasks: number;
  problem: string | null;
}

export type Phase = "idle" | "planning" | "planned" | "running" | "review" | "applied";
export type TaskStatus = "waiting" | "running" | "done" | "failed" | "blocked" | "stopped";

export interface TaskRun {
  id: string;
  title: string;
  role: string;
  deps: string[];
  owns: string[];
  done: string[];
  status: TaskStatus;
  started: number | null;
  ended: number | null;
  report: string;
  merged: string[];
  outside: string[];
  error: string | null;
}

export interface ReviewFile {
  status: "A" | "M" | "D";
  path: string;
}

export interface RunState {
  phase: Phase;
  goal: string;
  plan_file: string | null;
  assumptions: string[];
  goal_done: string[];
  max_parallel: number;
  started: number | null;
  ended: number | null;
  tasks: TaskRun[];
  review: ReviewFile[];
  applied: string[];
  message: string | null;
  stopped: boolean;
  /** 실행 환경 이미지를 준비(불러오기·빌드)하는 중 */
  preparing: boolean;
}

export interface RunEvent {
  task: string;
  kind: "info" | "text" | "tool" | "result" | "error";
  text: string;
}

// ---- 팀 (리더 고정 + 팀원 자율 협업) ----

export type TeamPhase = "idle" | "running" | "waiting_user" | "review" | "applied";
export type MemberStatus = "idle" | "working" | "failed";
export type MsgKind = "say" | "assign" | "report" | "direct" | "user" | "question" | "verdict" | "system";

export interface Member {
  name: string;
  role: string;
  can_write: boolean;
  color: number;
  status: MemberStatus;
  task: string;
  turns: number;
}

export interface ChatMessage {
  id: number;
  at: number;
  from: string;
  to: string | null;
  kind: MsgKind;
  text: string;
  files: string[];
  actions: string[];
  /** 몇 번째 라운드에 나온 말인지 (작업 흐름 그림의 순서) */
  round: number;
  /** 팀원 보고일 때 턴을 어떻게 끝냈는지 */
  outcome: "ok" | "partial" | "failed" | "limit" | null;
}

export interface TeamState {
  phase: TeamPhase;
  goal: string;
  round: number;
  max_rounds: number;
  max_parallel: number;
  leader_working: boolean;
  members: Member[];
  messages: ChatMessage[];
  question: string | null;
  preparing: boolean;
  started: number | null;
  ended: number | null;
  stopped: boolean;
  review: ReviewFile[];
  applied: string[];
  message: string | null;
  /** 사용량 한도로 멈췄으면 그 안내 */
  limit: string | null;
}

/** 지난 실행 목록의 한 줄 */
export interface HistoryItem {
  id: string;
  goal: string;
  started: number | null;
  ended: number | null;
  rounds: number;
  members: string[];
  messages: number;
  stopped: boolean;
  limit: string | null;
  applied: number;
}

// ---- 지식베이스 ----

export type DocMode = "always" | "skill" | "reference";
export type DocScope = "team" | "personal";

export interface DocMeta {
  title: string;
  mode: DocMode;
  roles: string[];
  description: string;
  as_of: string;
  source: string;
}

export interface Doc {
  id: string;
  scope: DocScope;
  meta: DocMeta;
  body: string;
}

export interface DocSummary {
  id: string;
  scope: DocScope;
  meta: DocMeta;
  path: string;
  tokens: number;
  stale: boolean;
  has_source: boolean;
  problem: string | null;
}

export interface KbOverview {
  docs: DocSummary[];
  team_dir: string;
  personal_dir: string;
  always_tokens: number;
  always_budget: number;
  supported: string[];
}

export interface ImportReport {
  imported: DocSummary[];
  failed: [string, string][];
}

export const api = {
  dockerStatus: () => invoke<EngineStatus>("docker_status"),
  listTasks: () => invoke<TaskContainerInfo[]>("docker_list_tasks"),
  createTask: (taskId: string, image: string) =>
    invoke<TaskContainerInfo>("docker_create_task", { taskId, image }),
  exec: (taskId: string, cmd: string[], inject: Provider | null, timeoutSecs: number) =>
    invoke<ExecResult>("docker_exec", {
      args: { task_id: taskId, cmd, inject, timeout_secs: timeoutSecs },
    }),
  stopTask: (taskId: string, immediate: boolean) =>
    invoke<void>("docker_stop_task", { taskId, immediate }),
  removeTask: (taskId: string, removeVolumes: boolean) =>
    invoke<void>("docker_remove_task", { taskId, removeVolumes }),
  taskStats: (taskId: string) => invoke<TaskStats>("docker_task_stats", { taskId }),
  credentialsList: () => invoke<CredentialOverview>("credentials_list"),
  credentialsSave: (provider: Provider, secret: string) =>
    invoke<CredentialInfo>("credentials_save", { provider, secret }),
  credentialsDelete: (provider: Provider) => invoke<void>("credentials_delete", { provider }),

  appSettingsGet: () => invoke<AppSettings>("app_settings_get"),
  appSettingsSave: (settings: AppSettings) => invoke<AppSettings>("app_settings_save", { settings }),
  projectOpen: (path: string) => invoke<ProjectView>("project_open", { path }),
  projectSave: (path: string, settings: ProjectSettings) =>
    invoke<ProjectView>("project_save", { path, settings }),
  projectSaveRaw: (path: string, raw: string) => invoke<ProjectView>("project_save_raw", { path, raw }),
  projectRender: (settings: ProjectSettings) => invoke<string>("project_render", { settings }),
  projectParse: (raw: string) => invoke<ProjectSettings>("project_parse", { raw }),
  preflight: (path: string) => invoke<PreflightReport>("preflight_check", { path }),
  projectClose: (path: string) => invoke<AppSettings>("project_close", { path }),

  teamState: (project: string) => invoke<TeamState>("team_state", { project }),
  teamStart: (project: string, goal: string) => invoke<TeamState>("team_start", { project, goal }),
  teamSay: (project: string, text: string) => invoke<TeamState>("team_say", { project, text }),
  teamStop: (project: string) => invoke<TeamState>("team_stop", { project }),
  teamLogs: (project: string, who: string) => invoke<RunEvent[]>("team_logs", { project, who }),
  teamFileDiff: (project: string, path: string) => invoke<string>("team_file_diff", { project, path }),
  teamApply: (project: string, paths: string[]) => invoke<TeamState>("team_apply", { project, paths }),
  teamReset: (project: string) => invoke<TeamState>("team_reset", { project }),
  /** 지난 실행 목록 (새로 시작하거나 처음으로 돌아갈 때 보관한 것, 최근 것부터) */
  teamHistory: (project: string) => invoke<HistoryItem[]>("team_history", { project }),
  teamHistoryGet: (project: string, id: string) => invoke<TeamState>("team_history_get", { project, id }),
  teamHistoryLogs: (project: string, id: string, who: string) => invoke<RunEvent[]>("team_history_logs", { project, id, who }),
  /** 멈춘 팀을 같은 팀원·대화·작업본으로 이어서 돌린다. note는 리더에게 함께 전할 말 */
  teamResume: (project: string, note: string | null) => invoke<TeamState>("team_resume", { project, note }),

  runState: (project: string) => invoke<RunState>("run_state", { project }),
  runPlans: (project: string) => invoke<PlanInfo[]>("run_plans", { project }),
  runMakePlan: (project: string, goal: string, feedback: string | null) => invoke<RunState>("run_make_plan", { project, goal, feedback }),
  runLoadPlan: (project: string, file: string) => invoke<RunState>("run_load_plan", { project, file }),
  runStart: (project: string) => invoke<RunState>("run_start", { project }),
  runStop: (project: string) => invoke<RunState>("run_stop", { project }),
  runLogs: (project: string, task: string) => invoke<RunEvent[]>("run_logs", { project, task }),
  runFileDiff: (project: string, path: string) => invoke<string>("run_file_diff", { project, path }),
  runApply: (project: string, paths: string[]) => invoke<RunState>("run_apply", { project, paths }),
  runReset: (project: string) => invoke<RunState>("run_reset", { project }),

  envStatus: (project: string) => invoke<EnvStatus>("env_status", { project }),
  envPrepare: (project: string) => invoke<EnvStatus>("env_prepare", { project }),
  envExport: (project: string, dest: string) => invoke<number>("env_export", { project, dest }),
  envImport: (project: string, src: string) => invoke<EnvStatus>("env_import", { project, src }),

  kbList: async (project: string) => {
    const o = await invoke<KbOverview>("kb_list", { project });
    return { ...o, docs: o.docs.map(withMeta) };
  },
  kbGet: async (project: string, scope: DocScope, id: string) => withMeta(await invoke<Doc>("kb_get", { project, scope, id })),
  kbSave: async (project: string, scope: DocScope, id: string | null, fromScope: DocScope | null, meta: DocMeta, body: string) =>
    withMeta(await invoke<Doc>("kb_save", { project, scope, id, fromScope, meta, body })),
  kbDelete: (project: string, scope: DocScope, id: string) => invoke<void>("kb_delete", { project, scope, id }),
  kbImport: async (project: string, scope: DocScope, files: string[]) => {
    const r = await invoke<ImportReport>("kb_import", { project, scope, files });
    return { ...r, imported: r.imported.map(withMeta) };
  },
};

/**
 * 문서 머리말은 파일을 짧게 쓰려고 빈 항목(역할 없음, 출처 없음 등)을 생략한다.
 * 화면에서는 항상 모든 항목이 있다고 볼 수 있게 기본값으로 채운다.
 */
export function normalizeMeta(m: Partial<DocMeta> | undefined): DocMeta {
  return {
    title: m?.title ?? "",
    mode: m?.mode ?? "reference",
    roles: m?.roles ?? [],
    description: m?.description ?? "",
    as_of: m?.as_of ?? "",
    source: m?.source ?? "",
  };
}

function withMeta<T extends { meta: Partial<DocMeta> }>(x: T): T & { meta: DocMeta } {
  return { ...x, meta: normalizeMeta(x.meta) };
}

/** Rust 쪽 오류는 문자열로 온다. */
export function errorText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}
