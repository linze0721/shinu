import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";

import {
  AuthenticationError,
  BadRequestError,
  DEFAULT_ENDPOINT,
  MAX_UPLOAD_BYTES,
  MethodNotAllowedError,
  NotFoundError,
  RateLimitError,
  ServerError,
  ShinuClient,
  ShinuConfigError,
  ShinuStreamError,
  type ExecEvent,
  type FetchLike,
} from "../src/index.js";
import { VALID_TOKEN, startMockShinuServer, type MockShinuServer } from "./mock-server.js";

describe("ShinuClient", () => {
  let mock: MockShinuServer;

  before(async () => {
    mock = await startMockShinuServer();
  });

  after(async () => {
    await mock.close();
  });

  it("reads SHINU_ENDPOINT and SHINU_TOKEN from environment with defaults and overrides", async () => {
    const prevEndpoint = process.env["SHINU_ENDPOINT"];
    const prevToken = process.env["SHINU_TOKEN"];
    try {
      process.env["SHINU_ENDPOINT"] = mock.endpoint;
      process.env["SHINU_TOKEN"] = VALID_TOKEN;

      const envClient = new ShinuClient();
      assert.equal(envClient.endpoint, mock.endpoint);
      const images = await envClient.listImages();
      assert.deepEqual(
        images.map((i) => i.image),
        ["void", "ubuntu", "arch", "rocky"],
      );

      delete process.env["SHINU_ENDPOINT"];
      const defaultClient = new ShinuClient({ token: VALID_TOKEN });
      assert.equal(defaultClient.endpoint, DEFAULT_ENDPOINT);
    } finally {
      if (prevEndpoint === undefined) delete process.env["SHINU_ENDPOINT"];
      else process.env["SHINU_ENDPOINT"] = prevEndpoint;
      if (prevToken === undefined) delete process.env["SHINU_TOKEN"];
      else process.env["SHINU_TOKEN"] = prevToken;
    }
  });

  it("supports https:// endpoints with base path and rejects invalid configuration", async () => {
    const fakeFetch: FetchLike = async (input, init) => {
      assert.equal(String(input), "https://shinu.example.com/prefix/v1/images");
      const headers = init?.headers as Record<string, string>;
      assert.equal(headers["Authorization"], `Bearer ${VALID_TOKEN}`);
      return new Response(JSON.stringify([{ image: "void", built: true }]), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    };

    const httpsClient = new ShinuClient({
      endpoint: "https://shinu.example.com/prefix/",
      token: VALID_TOKEN,
      fetch: fakeFetch,
    });
    const images = await httpsClient.listImages();
    assert.equal(images.length, 1);
    assert.equal(images[0]?.image, "void");

    assert.throws(() => new ShinuClient({ endpoint: "ftp://127.0.0.1:7878", token: VALID_TOKEN }), ShinuConfigError);
    assert.throws(() => new ShinuClient({ endpoint: "", token: VALID_TOKEN }), ShinuConfigError);
    assert.throws(() => new ShinuClient({ endpoint: mock.endpoint, token: "" }), ShinuConfigError);
    assert.throws(() => new ShinuClient({ endpoint: mock.endpoint, token: "bad\ntoken" }), ShinuConfigError);
  });

  it("covers space lifecycle and git-like versioning", async () => {
    const client = new ShinuClient({ endpoint: mock.endpoint, token: VALID_TOKEN });

    const space = await client.createSpace("web", {
      image: "ubuntu",
      vcpus: 4,
      mem_mib: 2048,
      disk_mib: 4096,
      network: "backend",
      ttl_seconds: 3600,
      readiness: { command: ["/usr/bin/true"], timeout_seconds: 30 },
    });
    assert.equal(space.name, "web");
    assert.equal(space.vcpus, 4);
    assert.ok(space.expires_at);

    const list = await client.listSpaces();
    assert.ok(list.spaces.some((s) => s.name === "web"));

    const resized = await client.resizeSpace("web", { vcpus: 2, mem_mib: null });
    assert.equal(resized.vcpus, 2);
    assert.equal(resized.mem_mib, null);

    const clearedLease = await client.setLease("web", null);
    assert.equal(clearedLease.expires_at, null);
    const setLease = await client.setLease("web", 7200);
    assert.ok(setLease.expires_at);

    const started = await client.startSpace("web");
    assert.equal(started.booted, true);

    const stopped = await client.stopSpace("web");
    assert.equal(stopped.stopped, "web");
    assert.equal(stopped.was_running, true);

    const compacted = await client.compactSpace("web");
    assert.equal(compacted.trimmed_bytes, 524288);

    const ckpt = await client.commit("web", { note: "initial", hot: true, snapshot: "full" });
    assert.equal(ckpt.note, "initial");
    assert.equal(ckpt.snapshot, "full");
    assert.equal(ckpt.consistency, "application");

    const log = await client.log("web");
    assert.equal(log.length, 1);
    assert.equal(log[0]?.id, ckpt.id);

    const reflog = await client.reflog("web");
    assert.equal(reflog.length, 1);

    const diff = await client.diff("web", { from: ckpt.id, all: true, limit: 50 });
    assert.equal(diff.total, 2);
    assert.equal(diff.limit, 50);

    const checked = await client.checkout("web", ckpt.id);
    assert.equal(checked.head, ckpt.id);
    assert.ok(checked.auto_commit);

    const forked = await client.fork(ckpt.id, "web-fork", {
      ttl_seconds: 600,
      write_cap_mib: 512,
    });
    assert.equal(forked.parent, ckpt.id);
    assert.equal(forked.write_cap_mib, 512);

    const deletedCkpt = await client.deleteCommit(ckpt.id, { detach: true });
    assert.equal(deletedCkpt.removed, ckpt.id);
    assert.deepEqual(deletedCkpt.detached, ["child-1"]);

    const deletedSpace = await client.deleteSpace("web-fork");
    assert.equal(deletedSpace.removed, "web-fork");
  });

  it("covers templates, detached jobs, usage, limits, and gc", async () => {
    const client = new ShinuClient({ endpoint: mock.endpoint, token: VALID_TOKEN });
    await client.createSpace("app");
    const ckpt = await client.commit("app", { note: "base" });

    const tpl = await client.createTemplate("baseline", ckpt.id);
    assert.equal(tpl.name, "baseline");
    assert.equal(tpl.checkpoint, ckpt.id);

    const templates = await client.listTemplates();
    assert.equal(templates.length, 1);

    const forkedFromTpl = await client.forkTemplate("baseline", "app-copy", { ttl_seconds: 900 });
    assert.equal(forkedFromTpl.head, ckpt.id);

    const rmTpl = await client.deleteTemplate("baseline");
    assert.equal(rmTpl.removed, "baseline");

    const job = await client.submitJob("app", ["sh", "-c", "echo hi"], { stdin: "hello" });
    assert.equal(job.state, "running");

    const jobList = await client.listJobs();
    assert.equal(jobList.jobs.length, 1);
    assert.equal(jobList.truncated, false);

    const fetchedJob = await client.getJob(job.id);
    assert.equal(fetchedJob.id, job.id);

    const logs = await client.getJobLogs(job.id);
    assert.equal(logs.data, "started\ndone\n");

    const canceled = await client.cancelJob(job.id);
    assert.equal(canceled.state, "canceling");

    const usage = await client.usage({ from: 100, to: 200 });
    assert.equal(usage.project, "demo");
    assert.equal(usage.api_calls, 42);

    const lim = await client.limits();
    assert.equal(lim.max_spaces, 5);

    const updatedLim = await client.setProjectLimits("demo", {
      max_spaces: 12,
      api_per_min: 300,
    });
    assert.equal(updatedLim.max_spaces, 12);
    assert.equal(updatedLim.api_per_min, 300);

    const fetchedLim = await client.getProjectLimits("demo");
    assert.equal(fetchedLim.max_spaces, 12);

    const cleared = await client.clearProjectLimits("demo");
    assert.equal(cleared.cleared, true);

    const gcRes = await client.gc({ free_below: 10_000_000, dry_run: true });
    assert.equal(gcRes.dry_run, true);
    assert.equal(gcRes.deleted.length, 1);
  });

  it("streams exec NDJSON incrementally, handles split chunks, and validates malformed streams", async () => {
    const client = new ShinuClient({ endpoint: mock.endpoint, token: VALID_TOKEN });
    await client.createSpace("runner");

    mock.state.execMode = "split_chunks";
    const events: ExecEvent[] = [];
    for await (const event of client.execStream("runner", ["echo", "hi"], {
      stdin: "abc",
      session: "s1",
    })) {
      events.push(event);
    }
    assert.equal(events.length, 3);
    assert.equal(events[0]?.type, "stdout");
    if (events[0]?.type === "stdout") {
      assert.match(events[0].data, /stdin=abc/);
      assert.match(events[0].data, /session=s1/);
    }
    assert.deepEqual(events[1], { type: "stderr", data: "warn: sample\n" });
    assert.deepEqual(events[2], { type: "exit", exitCode: 0 });

    mock.state.execMode = "normal";
    const collected = await client.exec("runner", ["uname", "-a"]);
    assert.match(collected.stdout, /uname -a/);
    assert.equal(collected.stderr, "warn: sample\n");
    assert.equal(collected.exitCode, 0);

    mock.state.execMode = "malformed";
    await assert.rejects(async () => {
      for await (const _ev of client.execStream("runner", ["bad"])) {
        // drain
      }
    }, ShinuStreamError);

    mock.state.execMode = "missing_exit";
    await assert.rejects(async () => {
      for await (const _ev of client.execStream("runner", ["eof"])) {
        // drain
      }
    }, ShinuStreamError);

    mock.state.execMode = "bad_exit";
    await assert.rejects(async () => {
      for await (const _ev of client.execStream("runner", ["bad-exit"])) {
        // drain
      }
    }, ShinuStreamError);

    mock.state.execMode = "error_429";
    await assert.rejects(async () => {
      for await (const _ev of client.execStream("runner", ["throttled"])) {
        // drain
      }
    }, RateLimitError);
    mock.state.execMode = "normal";
  });

  it("preserves raw binary fidelity on push and pull and maps non-200 errors", async () => {
    const client = new ShinuClient({ endpoint: mock.endpoint, token: VALID_TOKEN });
    await client.createSpace("files");

    // Build 128 KiB containing every byte value 0..255
    const payload = new Uint8Array(256 * 512);
    for (let i = 0; i < payload.length; i += 1) {
      payload[i] = i & 0xff;
    }

    const pushRes = await client.push("files", "/tmp/blob.bin", payload);
    assert.equal(pushRes.path, "/tmp/blob.bin");
    assert.equal(pushRes.bytes, payload.byteLength);

    const pulled = await client.pull("files", "/tmp/blob.bin");
    assert.deepEqual(pulled, payload);

    // Stream pull
    const pullStream = await client.pullStream("files", "/tmp/blob.bin");
    const reader = pullStream.getReader();
    const chunks: Uint8Array[] = [];
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      chunks.push(value);
    }
    const reassembled = Buffer.concat(chunks);
    assert.deepEqual(new Uint8Array(reassembled), payload);

    // ReadableStream push with explicit contentLength
    const small = new Uint8Array([0, 1, 2, 255, 254, 253]);
    const uploadStream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(small.slice(0, 3));
        controller.enqueue(small.slice(3));
        controller.close();
      },
    });
    const streamPushRes = await client.push("files", "/tmp/stream.bin", uploadStream, {
      contentLength: small.byteLength,
    });
    assert.equal(streamPushRes.bytes, small.byteLength);
    assert.deepEqual(await client.pull("files", "/tmp/stream.bin"), small);

    // Non-200 responses
    await assert.rejects(
      () => client.push("files", "/etc/forbidden_dir", new Uint8Array([1, 2, 3])),
      BadRequestError,
    );
    await assert.rejects(() => client.pull("files", "/tmp/missing.bin"), NotFoundError);

    // Client-side validation
    await assert.rejects(
      () => client.push("files", "relative/path", new Uint8Array([1])),
      ShinuConfigError,
    );
    const dummyStream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.close();
      },
    });
    await assert.rejects(
      () => client.push("files", "/tmp/huge", dummyStream, { contentLength: MAX_UPLOAD_BYTES + 1 }),
      ShinuConfigError,
    );
  });

  it("maps HTTP 400, 401, 404, 405, 429, and 500 into typed error subclasses", async () => {
    const client = new ShinuClient({ endpoint: mock.endpoint, token: VALID_TOKEN });
    const cases: Array<[number, new (...args: never[]) => Error]> = [
      [400, BadRequestError],
      [401, AuthenticationError],
      [404, NotFoundError],
      [405, MethodNotAllowedError],
      [429, RateLimitError],
      [500, ServerError],
    ];

    for (const [status, ErrorCtor] of cases) {
      mock.state.forceStatus = status;
      mock.state.forceErrorMessage = `simulated ${status}`;
      await assert.rejects(
        () => client.listSpaces(),
        (err: unknown) => {
          assert.ok(err instanceof ErrorCtor, `expected ${ErrorCtor.name} for HTTP ${status}`);
          return true;
        },
      );
    }
  });
});
