import { ShinuStreamError } from "./errors.js";
import type { ExecEvent } from "./types.js";

/**
 * Parse a single NDJSON line emitted by POST /v1/spaces/{name}/exec.
 * Returns null for empty/whitespace-only lines.
 */
export function parseNdjsonLine(line: string): ExecEvent | null {
  const trimmed = line.trim();
  if (!trimmed) {
    return null;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(trimmed);
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    throw new ShinuStreamError(`malformed NDJSON line from exec stream: ${detail}`);
  }

  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new ShinuStreamError("expected JSON object in exec NDJSON stream");
  }

  const record = parsed as Record<string, unknown>;
  if ("exit" in record) {
    const exitVal = record["exit"];
    if (typeof exitVal !== "number" || !Number.isInteger(exitVal)) {
      throw new ShinuStreamError(`invalid exit code in exec stream: ${String(exitVal)}`);
    }
    return { type: "exit", exitCode: exitVal };
  }

  const stream = record["stream"];
  const data = record["data"];
  if (stream === "stdout" && typeof data === "string") {
    return { type: "stdout", data };
  }
  if (stream === "stderr" && typeof data === "string") {
    return { type: "stderr", data };
  }

  throw new ShinuStreamError(`unrecognized event in exec NDJSON stream: ${trimmed}`);
}

/**
 * Incrementally decode a ReadableStream<Uint8Array> of NDJSON lines into typed ExecEvent objects.
 * Verifies that the stream terminates with an {"exit": N} event.
 */
export async function* iterateExecNdjson(
  body: ReadableStream<Uint8Array>,
): AsyncGenerator<ExecEvent, void, undefined> {
  const reader = body.getReader();
  const decoder = new TextDecoder("utf-8");
  let buffer = "";
  let sawExit = false;

  try {
    while (true) {
      const { value, done } = await reader.read();
      if (done) {
        break;
      }
      buffer += decoder.decode(value, { stream: true });

      let newlineIdx = buffer.indexOf("\n");
      while (newlineIdx !== -1) {
        const line = buffer.slice(0, newlineIdx);
        buffer = buffer.slice(newlineIdx + 1);
        const event = parseNdjsonLine(line);
        if (event !== null) {
          if (event.type === "exit") {
            sawExit = true;
          }
          yield event;
        }
        newlineIdx = buffer.indexOf("\n");
      }
    }

    buffer += decoder.decode();
    if (buffer.trim().length > 0) {
      const event = parseNdjsonLine(buffer);
      if (event !== null) {
        if (event.type === "exit") {
          sawExit = true;
        }
        yield event;
      }
    }

    if (!sawExit) {
      throw new ShinuStreamError("exec stream ended without a terminal exit event");
    }
  } finally {
    reader.releaseLock();
  }
}
