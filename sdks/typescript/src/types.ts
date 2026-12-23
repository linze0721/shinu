export type ImageName = "void" | "ubuntu" | "arch" | "rocky";
export type SnapshotMode = "none" | "full" | "diff";
export type JobState = "starting" | "running" | "canceling" | "exited" | "canceled" | "lost";
export type DiffStatus = "+" | "-" | "M";

export interface ReadySpec {
  command: string[];
  timeout_seconds: number;
}

export interface Space {
  id: string;
  name: string;
  project: string;
  image: string;
  parent: string | null;
  head: string | null;
  vcpus: number | null;
  mem_mib: number | null;
  disk_mib: number | null;
  network: string | null;
  expires_at: string | null;
  write_cap_mib: number;
  stopped_reason: string | null;
  readiness: ReadySpec | null;
  created_at: string;
  exclusive?: number;
  running?: boolean;
}

export interface Checkpoint {
  id: string;
  space: string;
  project: string;
  parent: string | null;
  auto: boolean;
  full: boolean;
  base: string | null;
  vcpus: number | null;
  mem_mib: number | null;
  disk_mib: number | null;
  snapshot_version: string | null;
  readiness: ReadySpec | null;
  note: string;
  created_at: string;
  snapshot: SnapshotMode | string;
  exclusive?: number;
  consistency?: string;
  pause_ms?: number;
  freeze_ms?: number;
  thaw_ms?: number;
}

export interface SpaceList {
  spaces: Space[];
  ckpts: Checkpoint[];
}

export interface CreateSpaceOptions {
  image?: ImageName | string;
  vcpus?: number;
  mem_mib?: number;
  disk_mib?: number;
  network?: string;
  ttl_seconds?: number;
  readiness?: ReadySpec;
}

export interface ResizeSpaceOptions {
  vcpus?: number | null;
  mem_mib?: number | null;
  disk_mib?: number | null;
  readiness?: ReadySpec | null;
}

export interface DeleteSpaceResult {
  removed: string;
  id?: string;
}

export interface StartSpaceResult {
  booted: boolean;
}

export interface StopSpaceResult {
  stopped: string;
  was_running: boolean;
}

export interface CompactSpaceResult {
  space: string;
  id: string;
  physical_before_bytes: number;
  physical_after_bytes: number;
  trimmed_bytes: number;
  elapsed_ms: number;
}

export interface ExecOptions {
  stdin?: string;
  session?: string;
  signal?: AbortSignal;
}

export interface ExecStdoutEvent {
  type: "stdout";
  data: string;
}

export interface ExecStderrEvent {
  type: "stderr";
  data: string;
}

export interface ExecExitEvent {
  type: "exit";
  exitCode: number;
}

export type ExecEvent = ExecStdoutEvent | ExecStderrEvent | ExecExitEvent;

export interface ExecResult {
  stdout: string;
  stderr: string;
  exitCode: number;
}

export type PushPayload = Uint8Array | ArrayBuffer | Blob | ReadableStream<Uint8Array>;

export interface PushOptions {
  contentLength?: number;
  signal?: AbortSignal;
}

export interface PushResult {
  path: string;
  bytes: number;
}

export interface CommitOptions {
  note?: string;
  hot?: boolean;
  snapshot?: SnapshotMode;
}

export interface DiffOptions {
  from?: string;
  to?: string;
  all?: boolean;
  limit?: number;
}

export interface DiffEntry {
  status: DiffStatus | string;
  path: string;
}

export interface DiffSummary {
  added: number;
  removed: number;
  modified: number;
  total: number;
  reported: number;
}

export interface DiffResult {
  comparison: string;
  entries: DiffEntry[];
  added: number;
  removed: number;
  modified: number;
  total: number;
  reported: number;
  summary: DiffSummary;
  limit: number;
  truncated: boolean;
  excluded: string[];
}

export interface CheckoutResult {
  head: string;
  auto_commit: string;
}

export interface ForkOptions {
  ttl_seconds?: number;
  write_cap_mib?: number;
  readiness?: ReadySpec;
}

export interface DeleteCommitOptions {
  detach?: boolean;
}

export interface DeleteCommitResult {
  removed: string;
  detached?: string[];
}

export interface Template {
  project?: string;
  name: string;
  checkpoint: string;
  created_at: string;
}

export interface DeleteTemplateResult {
  removed: string;
  checkpoint: string;
}

export interface ForkTemplateOptions {
  ttl_seconds?: number;
}

export interface SubmitJobOptions {
  stdin?: string;
}

export interface Job {
  id: string;
  project: string;
  space: string;
  command: string[];
  state: JobState | string;
  created_at: string;
  started_at: string | null;
  finished_at: string | null;
  exit_code: number | null;
  error: string | null;
  log_bytes: number;
  log_truncated: boolean;
}

export interface JobList {
  jobs: Job[];
  truncated: boolean;
}

export interface JobLogs {
  id: string;
  data: string;
  log_bytes: number;
  log_truncated: boolean;
  terminal: boolean;
}

export interface ImageInfo {
  image: string;
  built: boolean;
}

export interface UsageOptions {
  from?: number;
  to?: number;
}

export interface UsageSummary {
  project: string;
  spaces_created: number;
  vm_seconds: number;
  disk_mib_hour: number;
  api_calls: number;
}

export interface LimitsUsed {
  spaces: number;
  disk_mib: number;
  running: number;
}

export interface Limits {
  max_spaces: number;
  max_disk_mib: number;
  max_vcpus: number;
  max_mem_mib: number;
  max_running: number;
  api_per_min: number;
  used: LimitsUsed;
}

export interface SetProjectLimitsOptions {
  max_spaces?: number | null;
  max_disk_mib?: number | null;
  max_running?: number | null;
  api_per_min?: number | null;
}

export interface ClearLimitsResult {
  project: string;
  cleared: boolean;
}

export interface GcOptions {
  free_below: number;
  dry_run?: boolean;
}

export interface GcDeletedItem {
  id: string;
  note: string;
  exclusive: number;
}

export interface GcResult {
  dry_run: boolean;
  reclaimed: number;
  deleted: GcDeletedItem[];
}

export type FetchLike = (input: string | URL, init?: RequestInit) => Promise<Response>;

export interface ShinuClientOptions {
  endpoint?: string;
  token?: string;
  fetch?: FetchLike;
}
