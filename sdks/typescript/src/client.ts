import {
  ShinuConfigError,
  ShinuStreamError,
  errorForStatus,
} from "./errors.js";
import { iterateExecNdjson } from "./stream.js";
import type {
  Checkpoint,
  CheckoutResult,
  ClearLimitsResult,
  CommitOptions,
  CompactSpaceResult,
  CreateSpaceOptions,
  DeleteCommitOptions,
  DeleteCommitResult,
  DeleteSpaceResult,
  DeleteTemplateResult,
  DiffOptions,
  DiffResult,
  ExecEvent,
  ExecOptions,
  ExecResult,
  FetchLike,
  ForkOptions,
  ForkTemplateOptions,
  GcOptions,
  GcResult,
  ImageInfo,
  Job,
  JobList,
  JobLogs,
  Limits,
  PushOptions,
  PushPayload,
  PushResult,
  ResizeSpaceOptions,
  SetProjectLimitsOptions,
  ShinuClientOptions,
  Space,
  SpaceList,
  StartSpaceResult,
  StopSpaceResult,
  SubmitJobOptions,
  Template,
  UsageOptions,
  UsageSummary,
} from "./types.js";

export const DEFAULT_ENDPOINT = "http://127.0.0.1:7878";
export const MAX_UPLOAD_BYTES = 256 * 1024 * 1024; // 256 MiB

function resolveEndpoint(endpoint?: string): string {
  const fromEnv =
    typeof process !== "undefined" && process.env ? process.env["SHINU_ENDPOINT"] : undefined;
  let raw = endpoint !== undefined ? endpoint : (fromEnv ?? "");
  raw = raw.trim();

  if (!raw) {
    if (endpoint !== undefined) {
      throw new ShinuConfigError("endpoint must not be empty");
    }
    raw = DEFAULT_ENDPOINT;
  }

  for (let i = 0; i < raw.length; i += 1) {
    const code = raw.charCodeAt(i);
    if (code < 32 || /\s/.test(raw[i] ?? "")) {
      throw new ShinuConfigError("endpoint must not contain whitespace or control characters");
    }
  }

  let parsed: URL;
  try {
    parsed = new URL(raw);
  } catch {
    throw new ShinuConfigError(`invalid endpoint URL: ${raw}`);
  }

  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new ShinuConfigError("endpoint must use the http:// or https:// scheme");
  }
  if (!parsed.hostname) {
    throw new ShinuConfigError("endpoint must contain a valid host");
  }
  if (parsed.search || parsed.hash) {
    throw new ShinuConfigError("endpoint must not contain query parameters or fragments");
  }

  return raw.replace(/\/+$/, "");
}

function resolveToken(token?: string): string {
  const fromEnv =
    typeof process !== "undefined" && process.env ? process.env["SHINU_TOKEN"] : undefined;
  const raw = token !== undefined ? token : (fromEnv ?? "");
  if (!raw) {
    throw new ShinuConfigError(
      "missing bearer token; set SHINU_TOKEN or pass token explicitly",
    );
  }
  if (raw.includes("\r") || raw.includes("\n")) {
    throw new ShinuConfigError("token must not contain carriage returns or newlines");
  }
  return raw;
}

function encodeSegment(value: string): string {
  return encodeURIComponent(value);
}

function validateGuestPath(path: string): void {
  if (!path.startsWith("/")) {
    throw new ShinuConfigError(`guest path must be absolute: ${JSON.stringify(path)}`);
  }
}

function validateUploadLength(length: number): void {
  if (!Number.isInteger(length) || length < 0) {
    throw new ShinuConfigError("upload contentLength must be a non-negative integer");
  }
  if (length > MAX_UPLOAD_BYTES) {
    throw new ShinuConfigError(
      `upload payload (${length} bytes) exceeds maximum of ${MAX_UPLOAD_BYTES} bytes (256 MiB)`,
    );
  }
}

function isReadableStream(value: PushPayload): value is ReadableStream<Uint8Array> {
  return typeof (value as ReadableStream<Uint8Array>).getReader === "function";
}

async function collectReadableStream(
  stream: ReadableStream<Uint8Array>,
): Promise<Uint8Array<ArrayBuffer>> {
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) {
        break;
      }
      total += value.byteLength;
      validateUploadLength(total);
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }
  const combined = new Uint8Array(new ArrayBuffer(total));
  let offset = 0;
  for (const chunk of chunks) {
    combined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return combined;
}

function toBodyUint8Array(data: Uint8Array): Uint8Array<ArrayBuffer> {
  if (data.buffer instanceof ArrayBuffer) {
    return data as Uint8Array<ArrayBuffer>;
  }
  const copy = new Uint8Array(new ArrayBuffer(data.byteLength));
  copy.set(data);
  return copy;
}

/**
 * Official TypeScript client for the Shinu HTTP/HTTPS REST API (Node.js 18+, zero runtime deps).
 */
export class ShinuClient {
  readonly endpoint: string;
  private readonly token: string;
  private readonly fetchImpl: FetchLike;

  constructor(options: ShinuClientOptions = {}) {
    this.endpoint = resolveEndpoint(options.endpoint);
    this.token = resolveToken(options.token);
    this.fetchImpl = options.fetch ?? globalThis.fetch.bind(globalThis);
  }

  private url(path: string, query?: Record<string, string>): string {
    const full = `${this.endpoint}${path}`;
    if (!query || Object.keys(query).length === 0) {
      return full;
    }
    const params = new URLSearchParams(query);
    return `${full}?${params.toString()}`;
  }

  private headers(extra?: Record<string, string>): Record<string, string> {
    return {
      Authorization: `Bearer ${this.token}`,
      ...extra,
    };
  }

  private async requestJson<T>(
    method: string,
    path: string,
    options?: {
      body?: Record<string, unknown>;
      query?: Record<string, string>;
      signal?: AbortSignal;
    },
  ): Promise<T> {
    const hasBody = options?.body !== undefined;
    const init: RequestInit = {
      method,
      headers: this.headers(hasBody ? { "Content-Type": "application/json" } : undefined),
      signal: options?.signal,
    };
    if (hasBody) {
      init.body = JSON.stringify(options.body);
    }

    const response = await this.fetchImpl(this.url(path, options?.query), init);
    if (!response.ok) {
      const text = await response.text();
      throw errorForStatus(response.status, text);
    }
    return (await response.json()) as T;
  }

  // ── Space Lifecycle ──────────────────────────────────────────────────

  /** Create a new space (POST /v1/spaces). */
  async createSpace(name: string, options: CreateSpaceOptions = {}): Promise<Space> {
    const body: Record<string, unknown> = { name };
    if (options.image !== undefined) body["image"] = options.image;
    if (options.vcpus !== undefined) body["vcpus"] = options.vcpus;
    if (options.mem_mib !== undefined) body["mem_mib"] = options.mem_mib;
    if (options.disk_mib !== undefined) body["disk_mib"] = options.disk_mib;
    if (options.network !== undefined) body["network"] = options.network;
    if (options.ttl_seconds !== undefined) body["ttl_seconds"] = options.ttl_seconds;
    if (options.readiness !== undefined) body["readiness"] = options.readiness;
    return this.requestJson<Space>("POST", "/v1/spaces", { body });
  }

  /** List spaces and checkpoints in the authenticated project (GET /v1/spaces). */
  async listSpaces(): Promise<SpaceList> {
    return this.requestJson<SpaceList>("GET", "/v1/spaces");
  }

  /** Delete a space and its images (DELETE /v1/spaces/{name}). */
  async deleteSpace(name: string): Promise<DeleteSpaceResult> {
    return this.requestJson<DeleteSpaceResult>("DELETE", `/v1/spaces/${encodeSegment(name)}`);
  }

  /** Resize a stopped space (PATCH /v1/spaces/{name}). */
  async resizeSpace(name: string, options: ResizeSpaceOptions): Promise<Space> {
    const body: Record<string, unknown> = {};
    if ("vcpus" in options && options.vcpus !== undefined) body["vcpus"] = options.vcpus;
    if ("mem_mib" in options && options.mem_mib !== undefined) body["mem_mib"] = options.mem_mib;
    if ("disk_mib" in options && options.disk_mib !== undefined) body["disk_mib"] = options.disk_mib;
    if ("readiness" in options && options.readiness !== undefined) {
      body["readiness"] = options.readiness;
    }
    return this.requestJson<Space>("PATCH", `/v1/spaces/${encodeSegment(name)}`, { body });
  }

  /** Set or clear a space lease (PATCH /v1/spaces/{name}/lease). */
  async setLease(name: string, ttlSeconds: number | null): Promise<Space> {
    return this.requestJson<Space>("PATCH", `/v1/spaces/${encodeSegment(name)}/lease`, {
      body: { ttl_seconds: ttlSeconds },
    });
  }

  /** Start a stopped space VM (POST /v1/spaces/{name}/start). */
  async startSpace(name: string): Promise<StartSpaceResult> {
    return this.requestJson<StartSpaceResult>("POST", `/v1/spaces/${encodeSegment(name)}/start`);
  }

  /** Stop a running space VM (POST /v1/spaces/{name}/stop). */
  async stopSpace(name: string): Promise<StopSpaceResult> {
    return this.requestJson<StopSpaceResult>("POST", `/v1/spaces/${encodeSegment(name)}/stop`);
  }

  /** Compact a stopped space image (POST /v1/spaces/{name}/compact). */
  async compactSpace(name: string): Promise<CompactSpaceResult> {
    return this.requestJson<CompactSpaceResult>(
      "POST",
      `/v1/spaces/${encodeSegment(name)}/compact`,
    );
  }

  // ── Command Execution & Binary File Transfer ─────────────────────────

  /** Stream chunked NDJSON events from POST /v1/spaces/{name}/exec. */
  async *execStream(
    space: string,
    cmd: string[],
    options: ExecOptions = {},
  ): AsyncGenerator<ExecEvent, void, undefined> {
    if (cmd.length === 0) {
      throw new ShinuConfigError("cmd must not be empty");
    }
    const body: Record<string, unknown> = { cmd };
    if (options.stdin !== undefined) body["stdin"] = options.stdin;
    if (options.session !== undefined) body["session"] = options.session;

    const response = await this.fetchImpl(this.url(`/v1/spaces/${encodeSegment(space)}/exec`), {
      method: "POST",
      headers: this.headers({ "Content-Type": "application/json" }),
      body: JSON.stringify(body),
      signal: options.signal,
    });

    if (!response.ok) {
      const text = await response.text();
      throw errorForStatus(response.status, text);
    }

    if (!response.body) {
      throw new ShinuStreamError("exec response contained no body stream");
    }

    yield* iterateExecNdjson(response.body);
  }

  /** Execute a command and collect complete stdout, stderr, and exitCode. */
  async exec(space: string, cmd: string[], options: ExecOptions = {}): Promise<ExecResult> {
    const stdoutChunks: string[] = [];
    const stderrChunks: string[] = [];
    let exitCode: number | undefined;

    for await (const event of this.execStream(space, cmd, options)) {
      if (event.type === "stdout") {
        stdoutChunks.push(event.data);
      } else if (event.type === "stderr") {
        stderrChunks.push(event.data);
      } else {
        exitCode = event.exitCode;
      }
    }

    if (exitCode === undefined) {
      throw new ShinuStreamError("exec stream ended without a terminal exit event");
    }

    return {
      stdout: stdoutChunks.join(""),
      stderr: stderrChunks.join(""),
      exitCode,
    };
  }

  /** Stream raw binary bytes (up to 256 MiB) into a guest file (POST /v1/spaces/{name}/push). */
  async push(
    space: string,
    path: string,
    data: PushPayload,
    options: PushOptions = {},
  ): Promise<PushResult> {
    validateGuestPath(path);

    let body: BodyInit;
    let length: number;
    let needsDuplex = false;

    if (data instanceof Uint8Array) {
      length = data.byteLength;
      if (options.contentLength !== undefined && options.contentLength !== length) {
        throw new ShinuConfigError(
          `contentLength (${options.contentLength}) does not match data length (${length})`,
        );
      }
      validateUploadLength(length);
      body = toBodyUint8Array(data);
    } else if (data instanceof ArrayBuffer) {
      length = data.byteLength;
      if (options.contentLength !== undefined && options.contentLength !== length) {
        throw new ShinuConfigError(
          `contentLength (${options.contentLength}) does not match data length (${length})`,
        );
      }
      validateUploadLength(length);
      body = data;
    } else if (typeof Blob !== "undefined" && data instanceof Blob) {
      length = data.size;
      if (options.contentLength !== undefined && options.contentLength !== length) {
        throw new ShinuConfigError(
          `contentLength (${options.contentLength}) does not match data length (${length})`,
        );
      }
      validateUploadLength(length);
      body = data;
    } else if (isReadableStream(data)) {
      if (options.contentLength !== undefined) {
        validateUploadLength(options.contentLength);
        length = options.contentLength;
        body = data;
        needsDuplex = true;
      } else {
        const collected = await collectReadableStream(data);
        length = collected.byteLength;
        body = collected;
      }
    } else {
      throw new ShinuConfigError("unsupported push payload type");
    }

    const init: RequestInit & { duplex?: "half" } = {
      method: "POST",
      headers: this.headers({
        "Content-Type": "application/octet-stream",
        "Content-Length": String(length),
      }),
      body,
      signal: options.signal,
    };
    if (needsDuplex) {
      init.duplex = "half";
    }

    const response = await this.fetchImpl(
      this.url(`/v1/spaces/${encodeSegment(space)}/push`, { path }),
      init,
    );
    if (!response.ok) {
      const text = await response.text();
      throw errorForStatus(response.status, text);
    }
    return (await response.json()) as PushResult;
  }

  /** Stream raw binary bytes from a guest file (GET /v1/spaces/{name}/pull). */
  async pullStream(
    space: string,
    path: string,
    options?: { signal?: AbortSignal },
  ): Promise<ReadableStream<Uint8Array>> {
    validateGuestPath(path);
    const response = await this.fetchImpl(
      this.url(`/v1/spaces/${encodeSegment(space)}/pull`, { path }),
      {
        method: "GET",
        headers: this.headers(),
        signal: options?.signal,
      },
    );
    if (!response.ok) {
      const text = await response.text();
      throw errorForStatus(response.status, text);
    }
    if (!response.body) {
      return new ReadableStream<Uint8Array>({
        start(controller) {
          controller.close();
        },
      });
    }
    return response.body;
  }

  /** Download a raw binary file from a guest space as a Uint8Array. */
  async pull(
    space: string,
    path: string,
    options?: { signal?: AbortSignal },
  ): Promise<Uint8Array> {
    validateGuestPath(path);
    const response = await this.fetchImpl(
      this.url(`/v1/spaces/${encodeSegment(space)}/pull`, { path }),
      {
        method: "GET",
        headers: this.headers(),
        signal: options?.signal,
      },
    );
    if (!response.ok) {
      const text = await response.text();
      throw errorForStatus(response.status, text);
    }
    const buf = await response.arrayBuffer();
    return new Uint8Array(buf);
  }

  // ── Git-like Versioning ──────────────────────────────────────────────

  /** Create an immutable checkpoint commit (POST /v1/spaces/{name}/commits). */
  async commit(space: string, options: CommitOptions = {}): Promise<Checkpoint> {
    return this.requestJson<Checkpoint>("POST", `/v1/spaces/${encodeSegment(space)}/commits`, {
      body: {
        note: options.note ?? "",
        hot: options.hot ?? false,
        snapshot: options.snapshot ?? "none",
      },
    });
  }

  /** Fetch commit history reachable from HEAD (GET /v1/spaces/{name}/log). */
  async log(space: string): Promise<Checkpoint[]> {
    const res = await this.requestJson<{ commits: Checkpoint[] }>(
      "GET",
      `/v1/spaces/${encodeSegment(space)}/log`,
    );
    return res.commits;
  }

  /** Fetch full reflog history (GET /v1/spaces/{name}/reflog). */
  async reflog(space: string): Promise<Checkpoint[]> {
    const res = await this.requestJson<{ entries: Checkpoint[] }>(
      "GET",
      `/v1/spaces/${encodeSegment(space)}/reflog`,
    );
    return res.entries;
  }

  /** Compare filesystem trees (GET /v1/spaces/{name}/diff). */
  async diff(space: string, options: DiffOptions = {}): Promise<DiffResult> {
    const query: Record<string, string> = {};
    if (options.from !== undefined) query["from"] = options.from;
    if (options.to !== undefined) query["to"] = options.to;
    if (options.all) query["all"] = "1";
    if (options.limit !== undefined) query["limit"] = String(options.limit);
    return this.requestJson<DiffResult>("GET", `/v1/spaces/${encodeSegment(space)}/diff`, {
      query,
    });
  }

  /** Rewind a space to a commit (POST /v1/spaces/{name}/checkout). */
  async checkout(space: string, commit: string): Promise<CheckoutResult> {
    return this.requestJson<CheckoutResult>(
      "POST",
      `/v1/spaces/${encodeSegment(space)}/checkout`,
      { body: { commit } },
    );
  }

  /** Fork a new space from an existing commit (POST /v1/commits/{id}/fork). */
  async fork(commitId: string, name: string, options: ForkOptions = {}): Promise<Space> {
    const body: Record<string, unknown> = { name };
    if (options.ttl_seconds !== undefined) body["ttl_seconds"] = options.ttl_seconds;
    if (options.write_cap_mib !== undefined) body["write_cap_mib"] = options.write_cap_mib;
    if (options.readiness !== undefined) body["readiness"] = options.readiness;
    return this.requestJson<Space>("POST", `/v1/commits/${encodeSegment(commitId)}/fork`, {
      body,
    });
  }

  /** Delete an unreferenced commit (DELETE /v1/commits/{id}). */
  async deleteCommit(
    commitId: string,
    options: DeleteCommitOptions = {},
  ): Promise<DeleteCommitResult> {
    return this.requestJson<DeleteCommitResult>(
      "DELETE",
      `/v1/commits/${encodeSegment(commitId)}`,
      options.detach ? { body: { detach: true } } : undefined,
    );
  }

  // ── Templates ────────────────────────────────────────────────────────

  /** List project-scoped checkpoint templates (GET /v1/templates). */
  async listTemplates(): Promise<Template[]> {
    const res = await this.requestJson<{ templates: Template[] }>("GET", "/v1/templates");
    return res.templates;
  }

  /** Create an immutable checkpoint template (POST /v1/templates). */
  async createTemplate(name: string, checkpoint: string): Promise<Template> {
    return this.requestJson<Template>("POST", "/v1/templates", {
      body: { name, checkpoint },
    });
  }

  /** Delete a template reference (DELETE /v1/templates/{name}). */
  async deleteTemplate(name: string): Promise<DeleteTemplateResult> {
    return this.requestJson<DeleteTemplateResult>(
      "DELETE",
      `/v1/templates/${encodeSegment(name)}`,
    );
  }

  /** Fork a space from a checkpoint template (POST /v1/templates/{name}/fork). */
  async forkTemplate(
    template: string,
    name: string,
    options: ForkTemplateOptions = {},
  ): Promise<Space> {
    const body: Record<string, unknown> = { name };
    if (options.ttl_seconds !== undefined) body["ttl_seconds"] = options.ttl_seconds;
    return this.requestJson<Space>(
      "POST",
      `/v1/templates/${encodeSegment(template)}/fork`,
      { body },
    );
  }

  // ── Detached Jobs ────────────────────────────────────────────────────

  /** Submit a detached job (POST /v1/spaces/{name}/jobs). */
  async submitJob(
    space: string,
    cmd: string[],
    options: SubmitJobOptions = {},
  ): Promise<Job> {
    if (cmd.length === 0) {
      throw new ShinuConfigError("cmd must not be empty");
    }
    const body: Record<string, unknown> = { cmd };
    if (options.stdin !== undefined) body["stdin"] = options.stdin;
    return this.requestJson<Job>("POST", `/v1/spaces/${encodeSegment(space)}/jobs`, { body });
  }

  /** List detached jobs in the authenticated project (GET /v1/jobs). */
  async listJobs(): Promise<JobList> {
    return this.requestJson<JobList>("GET", "/v1/jobs");
  }

  /** Retrieve a detached job by ID (GET /v1/jobs/{id}). */
  async getJob(jobId: string): Promise<Job> {
    return this.requestJson<Job>("GET", `/v1/jobs/${encodeSegment(jobId)}`);
  }

  /** Retrieve terminal-rendered logs for a detached job (GET /v1/jobs/{id}/logs). */
  async getJobLogs(jobId: string): Promise<JobLogs> {
    return this.requestJson<JobLogs>("GET", `/v1/jobs/${encodeSegment(jobId)}/logs`);
  }

  /** Request cancellation of a detached job (POST /v1/jobs/{id}/cancel). */
  async cancelJob(jobId: string): Promise<Job> {
    return this.requestJson<Job>("POST", `/v1/jobs/${encodeSegment(jobId)}/cancel`);
  }

  // ── Images, Usage, Limits & GC ───────────────────────────────────────

  /** List available guest base images (GET /v1/images). */
  async listImages(): Promise<ImageInfo[]> {
    const res = await this.requestJson<ImageInfo[] | { images: ImageInfo[] }>(
      "GET",
      "/v1/images",
    );
    if (Array.isArray(res)) {
      return res;
    }
    if (typeof res === "object" && res !== null && Array.isArray(res.images)) {
      return res.images;
    }
    throw new ShinuStreamError("unexpected images response shape");
  }

  /** Query project usage summary metrics (GET /v1/usage). */
  async usage(options: UsageOptions = {}): Promise<UsageSummary> {
    const query: Record<string, string> = {};
    if (options.from !== undefined) query["from"] = String(options.from);
    if (options.to !== undefined) query["to"] = String(options.to);
    return this.requestJson<UsageSummary>("GET", "/v1/usage", { query });
  }

  /** Query quota limits and current usage for the authenticated project (GET /v1/limits). */
  async limits(): Promise<Limits> {
    return this.requestJson<Limits>("GET", "/v1/limits");
  }

  /** Query quota limits for a specific project (GET /v1/projects/{project}/limits). */
  async getProjectLimits(project: string): Promise<Limits> {
    return this.requestJson<Limits>(
      "GET",
      `/v1/projects/${encodeSegment(project)}/limits`,
    );
  }

  /** Set per-project quota overrides (PATCH /v1/projects/{project}/limits, admin token). */
  async setProjectLimits(
    project: string,
    options: SetProjectLimitsOptions,
  ): Promise<Limits> {
    const body: Record<string, unknown> = {};
    if ("max_spaces" in options && options.max_spaces !== undefined) {
      body["max_spaces"] = options.max_spaces;
    }
    if ("max_disk_mib" in options && options.max_disk_mib !== undefined) {
      body["max_disk_mib"] = options.max_disk_mib;
    }
    if ("max_running" in options && options.max_running !== undefined) {
      body["max_running"] = options.max_running;
    }
    if ("api_per_min" in options && options.api_per_min !== undefined) {
      body["api_per_min"] = options.api_per_min;
    }
    return this.requestJson<Limits>(
      "PATCH",
      `/v1/projects/${encodeSegment(project)}/limits`,
      { body },
    );
  }

  /** Clear per-project quota overrides (DELETE /v1/projects/{project}/limits). */
  async clearProjectLimits(project: string): Promise<ClearLimitsResult> {
    return this.requestJson<ClearLimitsResult>(
      "DELETE",
      `/v1/projects/${encodeSegment(project)}/limits`,
    );
  }

  /** Run garbage collection on unreferenced checkpoints (POST /v1/gc). */
  async gc(options: GcOptions): Promise<GcResult> {
    return this.requestJson<GcResult>("POST", "/v1/gc", {
      body: {
        free_below: options.free_below,
        dry_run: options.dry_run ?? false,
      },
    });
  }
}
