import { randomUUID } from "node:crypto";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

export const VALID_TOKEN = "shinu_tok_ts_test_123456";
const NOW_ISO = "2026-12-22T00:00:00Z";

export type ExecMode = "normal" | "split_chunks" | "malformed" | "missing_exit" | "bad_exit" | "error_429";

export interface MockShinuServer {
  endpoint: string;
  state: {
    spaces: Map<string, Record<string, unknown>>;
    ckpts: Map<string, Record<string, unknown>>;
    templates: Map<string, Record<string, unknown>>;
    jobs: Map<string, Record<string, unknown>>;
    files: Map<string, Buffer>;
    projectLimits: Map<string, Record<string, unknown>>;
    requests: Array<{ method: string; path: string; body?: unknown }>;
    execMode: ExecMode;
    forceStatus: number | null;
    forceErrorMessage: string;
  };
  close: () => Promise<void>;
}

function sendJson(res: ServerResponse, status: number, payload: unknown): void {
  const raw = Buffer.from(JSON.stringify(payload), "utf-8");
  res.writeHead(status, {
    "Content-Type": "application/json",
    "Content-Length": String(raw.length),
  });
  res.end(raw);
}

function sendError(res: ServerResponse, status: number, message: string): void {
  sendJson(res, status, { error: message });
}

async function readRawBody(req: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
  }
  return Buffer.concat(chunks);
}

async function readJsonBody(req: IncomingMessage): Promise<Record<string, unknown>> {
  const raw = await readRawBody(req);
  if (raw.length === 0) return {};
  return JSON.parse(raw.toString("utf-8")) as Record<string, unknown>;
}

export async function startMockShinuServer(): Promise<MockShinuServer> {
  const state: MockShinuServer["state"] = {
    spaces: new Map(),
    ckpts: new Map(),
    templates: new Map(),
    jobs: new Map(),
    files: new Map(),
    projectLimits: new Map(),
    requests: [],
    execMode: "normal",
    forceStatus: null,
    forceErrorMessage: "forced error",
  };

  function limitsPayload(project: string): Record<string, unknown> {
    const overrides = state.projectLimits.get(project) ?? {};
    return {
      max_spaces: overrides["max_spaces"] ?? 5,
      max_disk_mib: overrides["max_disk_mib"] ?? 10240,
      max_vcpus: 16,
      max_mem_mib: 32768,
      max_running: overrides["max_running"] ?? 2,
      api_per_min: overrides["api_per_min"] ?? 120,
      used: { spaces: state.spaces.size, disk_mib: 2048, running: 1 },
    };
  }

  const server: Server = createServer(async (req, res) => {
    try {
      const method = req.method ?? "GET";
      const parsed = new URL(req.url ?? "/", "http://127.0.0.1");
      const pathname = parsed.pathname;

      if (state.forceStatus !== null) {
        const status = state.forceStatus;
        const message = state.forceErrorMessage;
        state.forceStatus = null;
        sendError(res, status, message);
        return;
      }

      if (req.headers["authorization"] !== `Bearer ${VALID_TOKEN}`) {
        sendError(res, 401, "unauthorized: invalid or missing bearer token");
        return;
      }

      const segments = pathname
        .split("/")
        .filter((s) => s.length > 0)
        .map((s) => decodeURIComponent(s));

      if (segments[0] !== "v1") {
        sendError(res, 404, `unknown route: ${pathname}`);
        return;
      }
      const rest = segments.slice(1);

      // /v1/spaces
      if (rest.length === 1 && rest[0] === "spaces") {
        if (method === "GET") {
          sendJson(res, 200, {
            spaces: Array.from(state.spaces.values()),
            ckpts: Array.from(state.ckpts.values()),
          });
          return;
        }
        if (method === "POST") {
          const body = await readJsonBody(req);
          state.requests.push({ method, path: pathname, body });
          const name = body["name"];
          if (typeof name !== "string" || !name) {
            sendError(res, 400, "body field name must be a string");
            return;
          }
          if (state.spaces.has(name)) {
            sendError(res, 400, `space name already exists: ${name}`);
            return;
          }
          const space: Record<string, unknown> = {
            id: randomUUID(),
            name,
            project: "demo",
            image: body["image"] ?? "void",
            parent: null,
            head: null,
            vcpus: body["vcpus"] ?? null,
            mem_mib: body["mem_mib"] ?? null,
            disk_mib: body["disk_mib"] ?? null,
            network: body["network"] ?? null,
            expires_at: body["ttl_seconds"] ? "2026-12-22T01:00:00Z" : null,
            write_cap_mib: 0,
            stopped_reason: null,
            readiness: body["readiness"] ?? null,
            created_at: NOW_ISO,
            exclusive: 0,
            running: false,
          };
          state.spaces.set(name, space);
          sendJson(res, 201, space);
          return;
        }
        sendError(res, 405, "method not allowed");
        return;
      }

      // /v1/spaces/{name}
      if (rest.length === 2 && rest[0] === "spaces") {
        const name = rest[1]!;
        const space = state.spaces.get(name);
        if (!space) {
          sendError(res, 404, `space "${name}" not found`);
          return;
        }
        if (method === "DELETE") {
          state.spaces.delete(name);
          sendJson(res, 200, { removed: name, id: space["id"] });
          return;
        }
        if (method === "PATCH") {
          const body = await readJsonBody(req);
          state.requests.push({ method, path: pathname, body });
          for (const key of ["vcpus", "mem_mib", "disk_mib", "readiness"]) {
            if (key in body) space[key] = body[key];
          }
          sendJson(res, 200, space);
          return;
        }
        sendError(res, 405, "method not allowed");
        return;
      }

      // /v1/spaces/{name}/{action}
      if (rest.length === 3 && rest[0] === "spaces") {
        const name = rest[1]!;
        const action = rest[2]!;
        const space = state.spaces.get(name);
        if (!space) {
          sendError(res, 404, `space "${name}" not found`);
          return;
        }

        if (action === "lease" && method === "PATCH") {
          const body = await readJsonBody(req);
          state.requests.push({ method, path: pathname, body });
          if (!("ttl_seconds" in body)) {
            sendError(res, 400, "body field ttl_seconds is required");
            return;
          }
          space["expires_at"] = body["ttl_seconds"] !== null ? "2026-12-22T02:00:00Z" : null;
          sendJson(res, 200, space);
          return;
        }
        if (action === "start" && method === "POST") {
          const wasRunning = Boolean(space["running"]);
          space["running"] = true;
          sendJson(res, 200, { booted: !wasRunning });
          return;
        }
        if (action === "stop" && method === "POST") {
          const wasRunning = Boolean(space["running"]);
          space["running"] = false;
          sendJson(res, 200, { stopped: name, was_running: wasRunning });
          return;
        }
        if (action === "compact" && method === "POST") {
          sendJson(res, 200, {
            space: name,
            id: space["id"],
            physical_before_bytes: 1048576,
            physical_after_bytes: 524288,
            trimmed_bytes: 524288,
            elapsed_ms: 9,
          });
          return;
        }
        if (action === "exec" && method === "POST") {
          const body = await readJsonBody(req);
          state.requests.push({ method, path: pathname, body });
          if (state.execMode === "error_429") {
            sendError(res, 429, "quota: api rate limit exceeded");
            return;
          }
          res.writeHead(200, {
            "Content-Type": "application/x-ndjson",
            "Transfer-Encoding": "chunked",
          });
          if (state.execMode === "malformed") {
            res.write('{"stream":"stdout","data":"ok\\n"}\n');
            res.write("{not-valid-json\n");
            res.end();
            return;
          }
          if (state.execMode === "missing_exit") {
            res.write('{"stream":"stdout","data":"partial"}\n');
            res.end();
            return;
          }
          if (state.execMode === "bad_exit") {
            res.write('{"exit":"nope"}\n');
            res.end();
            return;
          }
          const cmd = (body["cmd"] as string[]).join(" ");
          const stdinNote = body["stdin"] !== undefined ? ` stdin=${String(body["stdin"])}` : "";
          const sessNote = body["session"] !== undefined ? ` session=${String(body["session"])}` : "";
          const line1 = JSON.stringify({ stream: "stdout", data: `cmd=${cmd}${stdinNote}${sessNote}\n` }) + "\n";
          const line2 = JSON.stringify({ stream: "stderr", data: "warn: sample\n" }) + "\n";
          const line3 = JSON.stringify({ exit: 0 }) + "\n";

          if (state.execMode === "split_chunks") {
            // Deliberately split JSON lines across arbitrary chunk boundaries
            const combined = line1 + line2 + line3;
            for (let i = 0; i < combined.length; i += 7) {
              res.write(combined.slice(i, i + 7));
              await new Promise((r) => setTimeout(r, 2));
            }
            res.end();
            return;
          }

          res.write(line1);
          await new Promise((r) => setTimeout(r, 5));
          res.write(line2);
          res.write(line3);
          res.end();
          return;
        }
        if (action === "push" && method === "POST") {
          const guestPath = parsed.searchParams.get("path");
          if (!guestPath || !guestPath.startsWith("/")) {
            sendError(res, 400, "path must be absolute");
            return;
          }
          if (!req.headers["content-length"]) {
            sendError(res, 400, "Content-Length is required for push");
            return;
          }
          const raw = await readRawBody(req);
          if (guestPath === "/etc/forbidden_dir") {
            sendError(res, 400, "path is a directory");
            return;
          }
          state.files.set(`${name}:${guestPath}`, raw);
          sendJson(res, 200, { path: guestPath, bytes: raw.length });
          return;
        }
        if (action === "pull" && method === "GET") {
          const guestPath = parsed.searchParams.get("path");
          if (!guestPath || !guestPath.startsWith("/")) {
            sendError(res, 400, "path must be absolute");
            return;
          }
          const raw = state.files.get(`${name}:${guestPath}`);
          if (!raw) {
            sendError(res, 404, `file not found: ${guestPath}`);
            return;
          }
          res.writeHead(200, {
            "Content-Type": "application/octet-stream",
            "Content-Length": String(raw.length),
          });
          res.end(raw);
          return;
        }
        if (action === "commits" && method === "POST") {
          const body = await readJsonBody(req);
          const ckptId = randomUUID();
          const snap = String(body["snapshot"] ?? "none");
          const ckpt: Record<string, unknown> = {
            id: ckptId,
            space: space["id"],
            project: "demo",
            parent: space["head"],
            auto: false,
            full: snap === "full",
            base: null,
            vcpus: space["vcpus"],
            mem_mib: space["mem_mib"],
            disk_mib: space["disk_mib"],
            snapshot_version: snap === "none" ? null : "12.0.0",
            readiness: space["readiness"],
            note: body["note"] ?? "",
            created_at: NOW_ISO,
            snapshot: snap,
            consistency: body["hot"] ? "application" : "crash",
            pause_ms: body["hot"] ? 14 : 0,
            freeze_ms: body["hot"] ? 4 : 0,
            thaw_ms: body["hot"] ? 3 : 0,
          };
          state.ckpts.set(ckptId, ckpt);
          space["head"] = ckptId;
          sendJson(res, 201, ckpt);
          return;
        }
        if (action === "log" && method === "GET") {
          const commits = Array.from(state.ckpts.values()).filter((c) => c["space"] === space["id"]);
          sendJson(res, 200, { commits });
          return;
        }
        if (action === "reflog" && method === "GET") {
          const entries = Array.from(state.ckpts.values()).filter((c) => c["space"] === space["id"]);
          sendJson(res, 200, { entries });
          return;
        }
        if (action === "diff" && method === "GET") {
          const limit = Number(parsed.searchParams.get("limit") ?? "10000");
          const all = parsed.searchParams.get("all") === "1";
          sendJson(res, 200, {
            comparison: "size_or_mtime",
            entries: [
              { status: "+", path: "/tmp/hello.sh" },
              { status: "M", path: "/etc/hosts" },
            ],
            added: 1,
            removed: 0,
            modified: 1,
            total: 2,
            reported: 2,
            summary: { added: 1, removed: 0, modified: 1, total: 2, reported: 2 },
            limit,
            truncated: false,
            excluded: all ? [] : ["/proc", "/sys"],
          });
          return;
        }
        if (action === "checkout" && method === "POST") {
          const body = await readJsonBody(req);
          const commitId = String(body["commit"] ?? "");
          if (!state.ckpts.has(commitId)) {
            sendError(res, 404, `commit ${commitId} not found`);
            return;
          }
          space["head"] = commitId;
          sendJson(res, 200, { head: commitId, auto_commit: randomUUID() });
          return;
        }
        if (action === "jobs" && method === "POST") {
          const body = await readJsonBody(req);
          const jobId = randomUUID();
          const job: Record<string, unknown> = {
            id: jobId,
            project: "demo",
            space: space["id"],
            command: body["cmd"],
            state: "running",
            created_at: NOW_ISO,
            started_at: NOW_ISO,
            finished_at: null,
            exit_code: null,
            error: null,
            log_bytes: 13,
            log_truncated: false,
          };
          state.jobs.set(jobId, job);
          sendJson(res, 202, job);
          return;
        }
      }

      // /v1/commits/{id} and /v1/commits/{id}/fork
      if (rest.length >= 2 && rest[0] === "commits") {
        const commitId = rest[1]!;
        if (!state.ckpts.has(commitId)) {
          sendError(res, 404, `commit ${commitId} not found`);
          return;
        }
        if (rest.length === 2 && method === "DELETE") {
          const body = await readJsonBody(req);
          state.ckpts.delete(commitId);
          const resp: Record<string, unknown> = { removed: commitId };
          if (body["detach"]) resp["detached"] = ["child-1"];
          sendJson(res, 200, resp);
          return;
        }
        if (rest.length === 3 && rest[2] === "fork" && method === "POST") {
          const body = await readJsonBody(req);
          const forkName = String(body["name"]);
          const space: Record<string, unknown> = {
            id: randomUUID(),
            name: forkName,
            project: "demo",
            image: "void",
            parent: commitId,
            head: commitId,
            vcpus: 2,
            mem_mib: 1024,
            disk_mib: 2048,
            network: null,
            expires_at: body["ttl_seconds"] ? "2026-12-22T01:00:00Z" : null,
            write_cap_mib: body["write_cap_mib"] ?? 0,
            stopped_reason: null,
            readiness: body["readiness"] ?? null,
            created_at: NOW_ISO,
          };
          state.spaces.set(forkName, space);
          sendJson(res, 201, space);
          return;
        }
      }

      // /v1/templates
      if (rest.length === 1 && rest[0] === "templates") {
        if (method === "GET") {
          sendJson(res, 200, { templates: Array.from(state.templates.values()) });
          return;
        }
        if (method === "POST") {
          const body = await readJsonBody(req);
          const tname = String(body["name"]);
          const ckpt = String(body["checkpoint"]);
          if (!state.ckpts.has(ckpt)) {
            sendError(res, 404, `checkpoint ${ckpt} not found`);
            return;
          }
          const tpl = { project: "demo", name: tname, checkpoint: ckpt, created_at: NOW_ISO };
          state.templates.set(tname, tpl);
          sendJson(res, 201, tpl);
          return;
        }
      }

      if (rest.length >= 2 && rest[0] === "templates") {
        const tname = rest[1]!;
        const tpl = state.templates.get(tname);
        if (!tpl) {
          sendError(res, 404, `template ${tname} not found`);
          return;
        }
        if (rest.length === 2 && method === "DELETE") {
          state.templates.delete(tname);
          sendJson(res, 200, { removed: tname, checkpoint: tpl["checkpoint"] });
          return;
        }
        if (rest.length === 3 && rest[2] === "fork" && method === "POST") {
          const body = await readJsonBody(req);
          const forkName = String(body["name"]);
          const space: Record<string, unknown> = {
            id: randomUUID(),
            name: forkName,
            project: "demo",
            image: "void",
            parent: tpl["checkpoint"],
            head: tpl["checkpoint"],
            vcpus: 2,
            mem_mib: 1024,
            disk_mib: 2048,
            network: null,
            expires_at: body["ttl_seconds"] ? "2026-12-22T01:00:00Z" : null,
            write_cap_mib: 0,
            stopped_reason: null,
            readiness: null,
            created_at: NOW_ISO,
          };
          state.spaces.set(forkName, space);
          sendJson(res, 201, space);
          return;
        }
      }

      // /v1/jobs
      if (rest.length === 1 && rest[0] === "jobs" && method === "GET") {
        sendJson(res, 200, { jobs: Array.from(state.jobs.values()), truncated: false });
        return;
      }
      if (rest.length >= 2 && rest[0] === "jobs") {
        const jobId = rest[1]!;
        const job = state.jobs.get(jobId);
        if (!job) {
          sendError(res, 404, `job ${jobId} not found`);
          return;
        }
        if (rest.length === 2 && method === "GET") {
          sendJson(res, 200, job);
          return;
        }
        if (rest.length === 3 && rest[2] === "logs" && method === "GET") {
          sendJson(res, 200, {
            id: jobId,
            data: "started\ndone\n",
            log_bytes: 13,
            log_truncated: false,
            terminal: false,
          });
          return;
        }
        if (rest.length === 3 && rest[2] === "cancel" && method === "POST") {
          job["state"] = "canceling";
          sendJson(res, 200, job);
          return;
        }
      }

      // /v1/images
      if (rest.length === 1 && rest[0] === "images" && method === "GET") {
        sendJson(res, 200, [
          { image: "void", built: true },
          { image: "ubuntu", built: true },
          { image: "arch", built: false },
          { image: "rocky", built: false },
        ]);
        return;
      }

      // /v1/usage
      if (rest.length === 1 && rest[0] === "usage" && method === "GET") {
        sendJson(res, 200, {
          project: "demo",
          spaces_created: 3,
          vm_seconds: 1800,
          disk_mib_hour: 10240,
          api_calls: 42,
        });
        return;
      }

      // /v1/limits
      if (rest.length === 1 && rest[0] === "limits" && method === "GET") {
        sendJson(res, 200, limitsPayload("demo"));
        return;
      }

      // /v1/projects/{project}/limits
      if (rest.length === 3 && rest[0] === "projects" && rest[2] === "limits") {
        const project = rest[1]!;
        if (method === "GET") {
          sendJson(res, 200, limitsPayload(project));
          return;
        }
        if (method === "PATCH") {
          const body = await readJsonBody(req);
          const overrides = state.projectLimits.get(project) ?? {};
          for (const [k, v] of Object.entries(body)) {
            if (v === null) delete overrides[k];
            else overrides[k] = v;
          }
          state.projectLimits.set(project, overrides);
          sendJson(res, 200, limitsPayload(project));
          return;
        }
        if (method === "DELETE") {
          state.projectLimits.delete(project);
          sendJson(res, 200, { project, cleared: true });
          return;
        }
      }

      // /v1/gc
      if (rest.length === 1 && rest[0] === "gc" && method === "POST") {
        const body = await readJsonBody(req);
        const dryRun = Boolean(body["dry_run"]);
        sendJson(res, 200, {
          dry_run: dryRun,
          reclaimed: dryRun ? 0 : 2048,
          deleted: [{ id: "ckpt-old", note: "auto", exclusive: 2048 }],
        });
        return;
      }

      sendError(res, 404, `unknown route: ${pathname}`);
    } catch (err) {
      sendError(res, 500, err instanceof Error ? err.message : String(err));
    }
  });

  await new Promise<void>((resolve) => {
    server.listen(0, "127.0.0.1", () => resolve());
  });
  const addr = server.address() as AddressInfo;

  return {
    endpoint: `http://127.0.0.1:${addr.port}`,
    state,
    close: () =>
      new Promise<void>((resolve, reject) => {
        server.close((err) => (err ? reject(err) : resolve()));
      }),
  };
}
