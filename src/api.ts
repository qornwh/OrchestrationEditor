// Rust 명령(src-tauri/src/commands.rs, settings_commands.rs)과 1:1로 맞춘 호출 함수와 타입.
// invoke는 통신 계층을 거친다: 앱 창이면 Tauri, 폰 브라우저면 내장 서버 (transport.ts)
import { call as invoke, isRemote, upload } from "./transport";

export type Provider = "claude" | "codex" | "gemini" | "grok";

export interface EngineStatus {
  reachable: boolean;
  /** 연결을 시도한 주소 */
  endpoint: string;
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

/** 외부 도구(MCP)용 비밀값 한 줄. 값은 가려져 온다 */
export interface ExtraSecretInfo {
  name: string;
  masked: string;
}

/** 프로젝트의 외부 도구(MCP) 설정 */
export interface McpView {
  raw: string;
  file: string;
  servers: string[];
  /** 설정에 ${이름}으로 적혔지만 앱에 값이 없는 것 */
  missing_secrets: string[];
  problem: string | null;
}

/** 토큰 사용량 (한 턴 또는 합계) */
export interface Usage {
  input: number;
  cache_write: number;
  cache_read: number;
  output: number;
  /** API 요금 기준 환산값 (구독 계정이면 실제 청구액이 아님) */
  cost_usd: number;
  calls: number;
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
  /** 실행 환경 스냅샷 폴더. 비어 있으면 기본 위치 */
  snapshot_dir: string;
  /** Docker 엔진 주소. 비어 있으면 자동으로 찾는다 */
  docker_host: string;
}

/** 스냅샷 폴더 정보 (앱 설정 화면) */
export interface SnapshotLocation {
  dir: string;
  is_default: boolean;
  default_dir: string;
  count: number;
  bytes: number;
  /** 방금 옮긴 파일 수와 옮기지 못한 파일 (바꿀 때만) */
  moved: number;
  failed: string[];
}

/** 팀이 쓸 Claude 모델. model 하나로 팀 전체를 정하고(빈 값이면 계정 기본),
 *  자리별 값은 비우면 팀 공통 모델을 따른다. 예전의 역할 목록을 대신한다 */
export interface TeamSeats {
  model: string;
  leader_model: string;
  worker_model: string;
  reviewer_model: string;
  /** 작업 강도 (low, medium, high, xhigh, max). 빈 값이면 모델 기본값 */
  effort: string;
}

/** 팀의 고정 자리. 지식 문서의 "받을 자리"에도 이 값을 쓴다 */
export const SEATS = [
  { id: "leader", label: "리더", desc: "판단과 지시 · 읽기 전용", key: "leader_model" },
  { id: "worker", label: "작업자", desc: "코드를 고침 · 리더가 필요한 만큼 투입", key: "worker_model" },
  { id: "reviewer", label: "리뷰", desc: "최종 확인 · 읽기 전용", key: "reviewer_model" },
] as const;

/** 프로젝트 메모리: 팀이 실행마다 이어서 쓰는 노트와 공유 산출물 볼륨 */
export interface ProjectMemory {
  /** 팀 노트 (컨테이너 안에서는 /team/notes.md) */
  notes: string;
  /** 노트가 저장된 폴더 (프로젝트의 .orchestration/memory) */
  dir: string;
  /** 공유 산출물(/team/cache)이 쌓이는 Docker 볼륨 */
  volume: string;
  /** 팀이 일하는 중이라 고칠 수 없음 */
  locked: boolean;
}

export interface ProjectSettings {
  project: { name: string };
  environment: { image: string; network: string[]; memory: string; cpus: number };
  policy: { protected: string[]; merge: "branch" | "patch"; auto_apply: boolean; pc_check: boolean };
  team: TeamSeats;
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
// limited: 사용량 한도에 걸려 턴을 마치지 못함 (실패와 구분)
export type MemberStatus = "idle" | "working" | "failed" | "limited";
export type MsgKind = "say" | "assign" | "report" | "direct" | "user" | "question" | "verdict" | "system";

export interface Member {
  name: string;
  role: string;
  can_write: boolean;
  color: number;
  status: MemberStatus;
  task: string;
  turns: number;
  /** 컨테이너 작업 ID (예전 기록에는 비어 있을 수 있음) */
  container?: string;
  /** 지금까지 쓴 토큰 (예전 기록에는 없음) */
  usage?: Usage;
  /** 지금 턴을 시작한 시각 (일하는 중일 때만) */
  turn_started?: number | null;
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
  /** 이 말을 만든 턴의 토큰 사용량 */
  usage?: Usage | null;
}

/** 리더가 끝낼 때 반드시 적는 빌드 정보 (사람 PC의 프로젝트 폴더에서 실행할 명령) */
export interface BuildInfo {
  command: string;
  test: string;
  /** 빌드 결과물 경로 (프로젝트 폴더 기준) */
  output: string;
}

/** 사람 PC에서 빌드·테스트를 돌려 본 결과 */
export interface PcCheck {
  running: boolean;
  build_ok: boolean | null;
  test_ok: boolean | null;
  output_exists: boolean | null;
  /** 실패한 단계 출력의 끝부분 */
  tail: string;
  at: number | null;
}

/** 리더가 토큰이 필요한 외부 도구를 붙이려 할 때 사람에게 묻는 것 */
export interface PendingSetup {
  servers: { name: string; summary: string; why: string; secrets: string[] }[];
  /** 앱에 아직 값이 없는 비밀값 이름 */
  missing_secrets: string[];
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
  /** 리더가 지금까지 쓴 토큰 (예전 기록에는 없음) */
  leader_usage?: Usage;
  leader_started?: number | null;
  /** 사람의 허용을 기다리는 외부 도구 연결 */
  pending_setup?: PendingSetup | null;
  /** 팀이 적은 빌드 방법과 결과물 경로 */
  build?: BuildInfo | null;
  /** 사람 PC에서 확인한 결과 */
  pc_check?: PcCheck | null;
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
  tokens: number;
  cost_usd: number;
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

/** 모바일 접속 상태 (앱 설정 화면) */
export interface RemoteStatus {
  enabled: boolean;
  running: boolean;
  port: number;
  error: string | null;
  local_url: string;
  tailscale_installed: boolean;
  /** 폰에서 여는 주소 (Tailscale이 켜져 있을 때) */
  tailscale_url: string | null;
  tailscale_note: string | null;
  devices: { id: string; name: string; added: number }[];
}

/** 폰을 등록할 일회용 QR 코드 */
export interface RemotePair {
  url: string;
  qr_svg: string;
  expires: number;
  /** 폰에서 열 수 있는 주소인지 (false면 이 PC 전용) */
  reachable: boolean;
}

export const api = {
  remoteStatus: () => invoke<RemoteStatus>("remote_status"),
  remoteSetEnabled: (enabled: boolean) => invoke<RemoteStatus>("remote_set_enabled", { enabled }),
  remotePairStart: () => invoke<RemotePair>("remote_pair_start"),
  remoteDeviceRemove: (id: string) => invoke<RemoteStatus>("remote_device_remove", { id }),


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
  mcpGet: (path: string) => invoke<McpView>("mcp_get", { path }),
  /** 빈 문자열을 저장하면 MCP 설정 파일을 지운다 */
  mcpSave: (path: string, raw: string) => invoke<McpView>("mcp_save", { path, raw }),
  secretsList: () => invoke<ExtraSecretInfo[]>("secrets_list"),
  secretSave: (name: string, secret: string) => invoke<ExtraSecretInfo>("secret_save", { name, secret }),
  secretDelete: (name: string) => invoke<void>("secret_delete", { name }),

  teamState: (project: string) => invoke<TeamState>("team_state", { project }),
  /** files: 함께 붙일 파일의 PC 경로. 팀은 /team/inbox에서 본다 */
  teamStart: (project: string, goal: string, files: string[]) => invoke<TeamState>("team_start", { project, goal, files }),
  teamSay: (project: string, text: string, files: string[]) => invoke<TeamState>("team_say", { project, text, files }),
  /** 붙여넣은 이미지를 파일로 저장하고 그 경로를 받는다 (보낼 때 files에 넣는다) */
  teamSavePaste: async (project: string, name: string, file: Blob) =>
    isRemote
      ? upload<string>("/api/upload", { project, name }, file)
      : invoke<string>("team_save_paste", { project, name, data: Array.from(new Uint8Array(await file.arrayBuffer())) }),
  teamStop: (project: string) => invoke<TeamState>("team_stop", { project }),
  /** 이 PC의 프로젝트 폴더에서 팀이 적은 빌드·테스트 명령을 돌린다 (결과는 team-state의 pc_check) */
  teamPcCheck: (project: string) => invoke<TeamState>("team_pc_check", { project }),
  /** 붙인 이미지의 미리보기용 내용 */
  teamPreview: (path: string) => invoke<ArrayBuffer>("team_preview", { path }),
  /** 리더가 붙이려는 외부 도구를 허용하거나 거절한다 (토큰 값은 먼저 secretSave로 저장) */
  teamSetupAnswer: (project: string, allow: boolean) => invoke<TeamState>("team_setup_answer", { project, allow }),
  teamLogs: (project: string, who: string) => invoke<RunEvent[]>("team_logs", { project, who }),
  teamFileDiff: (project: string, path: string) => invoke<string>("team_file_diff", { project, path }),
  teamApply: (project: string, paths: string[]) => invoke<TeamState>("team_apply", { project, paths }),
  teamReset: (project: string) => invoke<TeamState>("team_reset", { project }),
  /** 지난 실행 목록 (새로 시작하거나 처음으로 돌아갈 때 보관한 것, 최근 것부터) */
  teamHistory: (project: string) => invoke<HistoryItem[]>("team_history", { project }),
  teamHistoryGet: (project: string, id: string) => invoke<TeamState>("team_history_get", { project, id }),
  teamHistoryLogs: (project: string, id: string, who: string) => invoke<RunEvent[]>("team_history_logs", { project, id, who }),
  memoryGet: (project: string) => invoke<ProjectMemory>("memory_get", { project }),
  memorySave: (project: string, notes: string) => invoke<void>("memory_save", { project, notes }),
  memoryClearCache: (project: string) => invoke<void>("memory_clear_cache", { project }),
  /** 멈춘 팀을 같은 팀원·대화·작업본으로 이어서 돌린다. note는 리더에게 함께 전할 말 */
  teamResume: (project: string, note: string | null, files: string[]) => invoke<TeamState>("team_resume", { project, note, files }),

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
  snapshotLocationGet: () => invoke<SnapshotLocation>("snapshot_location_get"),
  /** 폴더를 바꾸고 기존 스냅샷을 옮긴다. 빈 문자열이면 기본 위치로 */
  snapshotLocationSet: (dir: string) => invoke<SnapshotLocation>("snapshot_location_set", { dir }),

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
