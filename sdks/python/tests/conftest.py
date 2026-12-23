"""Hermetic local mock Shinu HTTP server for Python SDK contract tests."""

from __future__ import annotations

import json
import threading
import time
import uuid
from collections.abc import Iterator
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any
from urllib.parse import parse_qs, unquote, urlsplit

import pytest

VALID_TOKEN = "shinu_tok_test_1234567890"
NOW_ISO = "2026-12-22T00:00:00Z"


class MockShinuState:
    """In-memory state backing the mock Shinu HTTP server."""

    def __init__(self) -> None:
        self.reset()

    def reset(self) -> None:
        self.spaces: dict[str, dict[str, Any]] = {}
        self.ckpts: dict[str, dict[str, Any]] = {}
        self.templates: dict[str, dict[str, Any]] = {}
        self.jobs: dict[str, dict[str, Any]] = {}
        self.files: dict[tuple[str, str], bytes] = {}
        self.project_limits: dict[str, dict[str, Any]] = {}
        self.requests: list[dict[str, Any]] = []
        self.exec_mode: str = "normal"  # normal | malformed | missing_exit | bad_exit | error_429
        self.force_status: int | None = None
        self.force_error_message: str = "forced error"


class _MockShinuHandler(BaseHTTPRequestHandler):
    state: MockShinuState

    def log_message(self, format: str, *args: Any) -> None:
        return

    def _send_json(self, status: int, payload: Any) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _send_error(self, status: int, message: str) -> None:
        self._send_json(status, {"error": message})

    def _read_raw_body(self) -> bytes:
        raw_len = self.headers.get("Content-Length")
        if raw_len is None:
            return b""
        length = int(raw_len)
        return self.rfile.read(length) if length > 0 else b""

    def _read_json_body(self) -> dict[str, Any]:
        raw = self._read_raw_body()
        if not raw:
            return {}
        parsed: dict[str, Any] = json.loads(raw.decode("utf-8"))
        return parsed

    def _check_auth(self) -> bool:
        auth = self.headers.get("Authorization")
        if auth != f"Bearer {VALID_TOKEN}":
            self._send_error(401, "unauthorized: invalid or missing bearer token")
            return False
        return True

    def _handle(self, method: str) -> None:
        parsed = urlsplit(self.path)
        path = parsed.path
        query = parse_qs(parsed.query, keep_blank_values=True)

        if self.state.force_status is not None:
            status = self.state.force_status
            msg = self.state.force_error_message
            self.state.force_status = None
            self._send_error(status, msg)
            return

        if not self._check_auth():
            return

        segments = [unquote(seg) for seg in path.split("/") if seg]
        if not segments or segments[0] != "v1":
            self._send_error(404, f"unknown route: {path}")
            return

        # Strip /v1
        rest = segments[1:]

        # /v1/spaces
        if rest == ["spaces"]:
            if method == "GET":
                self._send_json(
                    200,
                    {
                        "spaces": list(self.state.spaces.values()),
                        "ckpts": list(self.state.ckpts.values()),
                    },
                )
                return
            if method == "POST":
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                name = body.get("name")
                if not name:
                    self._send_error(400, "body field name must be a string")
                    return
                if name in self.state.spaces:
                    self._send_error(400, f"space name already exists: {name}")
                    return
                space = {
                    "id": str(uuid.uuid4()),
                    "name": name,
                    "project": "demo",
                    "image": body.get("image", "void"),
                    "parent": None,
                    "head": None,
                    "vcpus": body.get("vcpus"),
                    "mem_mib": body.get("mem_mib"),
                    "disk_mib": body.get("disk_mib"),
                    "network": body.get("network"),
                    "expires_at": "2026-12-22T01:00:00Z" if body.get("ttl_seconds") else None,
                    "write_cap_mib": 0,
                    "stopped_reason": None,
                    "readiness": body.get("readiness"),
                    "created_at": NOW_ISO,
                    "exclusive": 0,
                    "running": False,
                }
                self.state.spaces[name] = space
                self._send_json(201, space)
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/spaces/{name}
        if len(rest) == 2 and rest[0] == "spaces":
            name = rest[1]
            if name not in self.state.spaces:
                self._send_error(404, f'space "{name}" not found')
                return
            if method == "DELETE":
                removed = self.state.spaces.pop(name)
                self._send_json(200, {"removed": name, "id": removed["id"]})
                return
            if method == "PATCH":
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                space = self.state.spaces[name]
                for field in ("vcpus", "mem_mib", "disk_mib", "readiness"):
                    if field in body:
                        space[field] = body[field]
                self._send_json(200, space)
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/spaces/{name}/{action}
        if len(rest) == 3 and rest[0] == "spaces":
            name, action = rest[1], rest[2]
            if name not in self.state.spaces:
                self._send_error(404, f'space "{name}" not found')
                return
            space = self.state.spaces[name]

            if action == "lease":
                if method != "PATCH":
                    self._send_error(405, "method not allowed")
                    return
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                if "ttl_seconds" not in body:
                    self._send_error(400, "body field ttl_seconds is required")
                    return
                space["expires_at"] = (
                    "2026-12-22T02:00:00Z" if body["ttl_seconds"] is not None else None
                )
                self._send_json(200, space)
                return

            if action == "start":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                was_running = bool(space.get("running", False))
                space["running"] = True
                self._send_json(200, {"booted": not was_running})
                return

            if action == "stop":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                was_running = bool(space.get("running", False))
                space["running"] = False
                self._send_json(200, {"stopped": name, "was_running": was_running})
                return

            if action == "compact":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                self._send_json(
                    200,
                    {
                        "space": name,
                        "id": space["id"],
                        "physical_before_bytes": 1048576,
                        "physical_after_bytes": 524288,
                        "trimmed_bytes": 524288,
                        "elapsed_ms": 12,
                    },
                )
                return

            if action == "exec":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                self._handle_exec(body)
                return

            if action == "push":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                guest_paths = query.get("path")
                if not guest_paths or not guest_paths[0].startswith("/"):
                    self._send_error(400, "path must be absolute")
                    return
                if self.headers.get("Content-Length") is None:
                    self._send_error(400, "Content-Length is required for push")
                    return
                raw = self._read_raw_body()
                guest_path = guest_paths[0]
                if guest_path == "/etc/forbidden_dir":
                    self._send_error(400, "path is a directory")
                    return
                self.state.files[(name, guest_path)] = raw
                self._send_json(200, {"path": guest_path, "bytes": len(raw)})
                return

            if action == "pull":
                if method != "GET":
                    self._send_error(405, "method not allowed")
                    return
                guest_paths = query.get("path")
                if not guest_paths or not guest_paths[0].startswith("/"):
                    self._send_error(400, "path must be absolute")
                    return
                guest_path = guest_paths[0]
                if (name, guest_path) not in self.state.files:
                    self._send_error(404, f"file not found: {guest_path}")
                    return
                raw = self.state.files[(name, guest_path)]
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
                return

            if action == "commits":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                ckpt_id = str(uuid.uuid4())
                snap = body.get("snapshot", "none")
                ckpt = {
                    "id": ckpt_id,
                    "space": space["id"],
                    "project": "demo",
                    "parent": space["head"],
                    "auto": False,
                    "full": snap == "full",
                    "base": None,
                    "vcpus": space["vcpus"],
                    "mem_mib": space["mem_mib"],
                    "disk_mib": space["disk_mib"],
                    "snapshot_version": "12.0.0" if snap in ("full", "diff") else None,
                    "readiness": space["readiness"],
                    "note": body.get("note", ""),
                    "created_at": NOW_ISO,
                    "snapshot": snap,
                    "consistency": "application" if body.get("hot") else "crash",
                    "pause_ms": 15 if body.get("hot") else 0,
                    "freeze_ms": 5 if body.get("hot") else 0,
                    "thaw_ms": 4 if body.get("hot") else 0,
                }
                self.state.ckpts[ckpt_id] = ckpt
                space["head"] = ckpt_id
                self._send_json(201, ckpt)
                return

            if action == "log":
                if method != "GET":
                    self._send_error(405, "method not allowed")
                    return
                commits = [c for c in self.state.ckpts.values() if c["space"] == space["id"]]
                self._send_json(200, {"commits": commits})
                return

            if action == "reflog":
                if method != "GET":
                    self._send_error(405, "method not allowed")
                    return
                entries = [c for c in self.state.ckpts.values() if c["space"] == space["id"]]
                self._send_json(200, {"entries": entries})
                return

            if action == "diff":
                if method != "GET":
                    self._send_error(405, "method not allowed")
                    return
                self.state.requests.append({"method": method, "path": self.path, "query": query})
                self._send_json(
                    200,
                    {
                        "comparison": "size_or_mtime",
                        "entries": [
                            {"status": "+", "path": "/tmp/hello.sh"},
                            {"status": "M", "path": "/etc/hosts"},
                        ],
                        "added": 1,
                        "removed": 0,
                        "modified": 1,
                        "total": 2,
                        "reported": 2,
                        "summary": {
                            "added": 1,
                            "removed": 0,
                            "modified": 1,
                            "total": 2,
                            "reported": 2,
                        },
                        "limit": int(query.get("limit", ["10000"])[0]),
                        "truncated": False,
                        "excluded": [] if query.get("all") == ["1"] else ["/proc", "/sys"],
                    },
                )
                return

            if action == "checkout":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                body = self._read_json_body()
                commit_id = body.get("commit")
                if commit_id not in self.state.ckpts:
                    self._send_error(404, f"commit {commit_id} not found")
                    return
                auto_id = str(uuid.uuid4())
                space["head"] = commit_id
                self._send_json(200, {"head": commit_id, "auto_commit": auto_id})
                return

            if action == "jobs":
                if method != "POST":
                    self._send_error(405, "method not allowed")
                    return
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                job_id = str(uuid.uuid4())
                job = {
                    "id": job_id,
                    "project": "demo",
                    "space": space["id"],
                    "command": body["cmd"],
                    "state": "running",
                    "created_at": NOW_ISO,
                    "started_at": NOW_ISO,
                    "finished_at": None,
                    "exit_code": None,
                    "error": None,
                    "log_bytes": 12,
                    "log_truncated": False,
                }
                self.state.jobs[job_id] = job
                self._send_json(202, job)
                return

        # /v1/commits/{id} and /v1/commits/{id}/fork
        if len(rest) >= 2 and rest[0] == "commits":
            commit_id = rest[1]
            if commit_id not in self.state.ckpts:
                self._send_error(404, f"commit {commit_id} not found")
                return
            if len(rest) == 2 and method == "DELETE":
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                self.state.ckpts.pop(commit_id)
                resp: dict[str, Any] = {"removed": commit_id}
                if body.get("detach"):
                    resp["detached"] = ["child-1"]
                self._send_json(200, resp)
                return
            if len(rest) == 3 and rest[2] == "fork" and method == "POST":
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                fork_name = body["name"]
                space = {
                    "id": str(uuid.uuid4()),
                    "name": fork_name,
                    "project": "demo",
                    "image": "void",
                    "parent": commit_id,
                    "head": commit_id,
                    "vcpus": 2,
                    "mem_mib": 1024,
                    "disk_mib": 2048,
                    "network": None,
                    "expires_at": "2026-12-22T01:00:00Z" if body.get("ttl_seconds") else None,
                    "write_cap_mib": body.get("write_cap_mib", 0),
                    "stopped_reason": None,
                    "readiness": body.get("readiness"),
                    "created_at": NOW_ISO,
                }
                self.state.spaces[fork_name] = space
                self._send_json(201, space)
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/templates
        if rest == ["templates"]:
            if method == "GET":
                self._send_json(200, {"templates": list(self.state.templates.values())})
                return
            if method == "POST":
                body = self._read_json_body()
                tname = body["name"]
                ckpt = body["checkpoint"]
                if ckpt not in self.state.ckpts:
                    self._send_error(404, f"checkpoint {ckpt} not found")
                    return
                if tname in self.state.templates:
                    self._send_error(400, f"template already exists: {tname}")
                    return
                tpl = {
                    "project": "demo",
                    "name": tname,
                    "checkpoint": ckpt,
                    "created_at": NOW_ISO,
                }
                self.state.templates[tname] = tpl
                self._send_json(201, tpl)
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/templates/{name} and /v1/templates/{name}/fork
        if len(rest) >= 2 and rest[0] == "templates":
            tname = rest[1]
            if tname not in self.state.templates:
                self._send_error(404, f"template {tname} not found")
                return
            if len(rest) == 2 and method == "DELETE":
                tpl = self.state.templates.pop(tname)
                self._send_json(200, {"removed": tname, "checkpoint": tpl["checkpoint"]})
                return
            if len(rest) == 3 and rest[2] == "fork" and method == "POST":
                body = self._read_json_body()
                tpl = self.state.templates[tname]
                fork_name = body["name"]
                space = {
                    "id": str(uuid.uuid4()),
                    "name": fork_name,
                    "project": "demo",
                    "image": "void",
                    "parent": tpl["checkpoint"],
                    "head": tpl["checkpoint"],
                    "vcpus": 2,
                    "mem_mib": 1024,
                    "disk_mib": 2048,
                    "network": None,
                    "expires_at": "2026-12-22T01:00:00Z" if body.get("ttl_seconds") else None,
                    "write_cap_mib": 0,
                    "stopped_reason": None,
                    "readiness": None,
                    "created_at": NOW_ISO,
                }
                self.state.spaces[fork_name] = space
                self._send_json(201, space)
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/jobs, /v1/jobs/{id}, /v1/jobs/{id}/logs, /v1/jobs/{id}/cancel
        if rest == ["jobs"]:
            if method == "GET":
                self._send_json(
                    200, {"jobs": list(self.state.jobs.values()), "truncated": False}
                )
                return
            self._send_error(405, "method not allowed")
            return

        if len(rest) >= 2 and rest[0] == "jobs":
            job_id = rest[1]
            if job_id not in self.state.jobs:
                self._send_error(404, f"job {job_id} not found")
                return
            job = self.state.jobs[job_id]
            if len(rest) == 2 and method == "GET":
                self._send_json(200, job)
                return
            if len(rest) == 3 and rest[2] == "logs" and method == "GET":
                self._send_json(
                    200,
                    {
                        "id": job_id,
                        "data": "started\ndone\n",
                        "log_bytes": 13,
                        "log_truncated": False,
                        "terminal": job["state"] in ("exited", "canceled", "lost"),
                    },
                )
                return
            if len(rest) == 3 and rest[2] == "cancel" and method == "POST":
                job["state"] = "canceling"
                self._send_json(200, job)
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/images
        if rest == ["images"] and method == "GET":
            self._send_json(
                200,
                [
                    {"image": "void", "built": True},
                    {"image": "ubuntu", "built": True},
                    {"image": "arch", "built": False},
                    {"image": "rocky", "built": False},
                ],
            )
            return

        # /v1/usage
        if rest == ["usage"] and method == "GET":
            self.state.requests.append({"method": method, "path": self.path, "query": query})
            self._send_json(
                200,
                {
                    "project": "demo",
                    "spaces_created": 3,
                    "vm_seconds": 1800,
                    "disk_mib_hour": 10240,
                    "api_calls": 42,
                },
            )
            return

        # /v1/limits
        if rest == ["limits"] and method == "GET":
            self._send_json(200, self._limits_payload("demo"))
            return

        # /v1/projects/{project}/limits
        if len(rest) == 3 and rest[0] == "projects" and rest[2] == "limits":
            project = rest[1]
            if method == "GET":
                self._send_json(200, self._limits_payload(project))
                return
            if method == "PATCH":
                body = self._read_json_body()
                self.state.requests.append({"method": method, "path": path, "body": body})
                overrides = self.state.project_limits.setdefault(project, {})
                for key, val in body.items():
                    if val is None:
                        overrides.pop(key, None)
                    else:
                        overrides[key] = val
                self._send_json(200, self._limits_payload(project))
                return
            if method == "DELETE":
                self.state.project_limits.pop(project, None)
                self._send_json(200, {"project": project, "cleared": True})
                return
            self._send_error(405, "method not allowed")
            return

        # /v1/gc
        if rest == ["gc"] and method == "POST":
            body = self._read_json_body()
            self._send_json(
                200,
                {
                    "dry_run": body["dry_run"],
                    "reclaimed": 0 if body["dry_run"] else 2048,
                    "deleted": [{"id": "ckpt-old", "note": "auto", "exclusive": 2048}],
                },
            )
            return

        self._send_error(404, f"unknown route: {path}")

    def _limits_payload(self, project: str) -> dict[str, Any]:
        overrides = self.state.project_limits.get(project, {})
        return {
            "max_spaces": overrides.get("max_spaces", 5),
            "max_disk_mib": overrides.get("max_disk_mib", 10240),
            "max_vcpus": 16,
            "max_mem_mib": 32768,
            "max_running": overrides.get("max_running", 2),
            "api_per_min": overrides.get("api_per_min", 120),
            "used": {"spaces": len(self.state.spaces), "disk_mib": 2048, "running": 1},
        }

    def _write_chunk(self, payload: bytes) -> None:
        self.wfile.write(f"{len(payload):x}\r\n".encode("ascii") + payload + b"\r\n")
        self.wfile.flush()

    def _handle_exec(self, body: dict[str, Any]) -> None:
        mode = self.state.exec_mode
        if mode == "error_429":
            self._send_error(429, "quota: api rate limit exceeded")
            return

        self.send_response(200)
        self.send_header("Content-Type", "application/x-ndjson")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        if mode == "malformed":
            self._write_chunk(b'{"stream":"stdout","data":"ok\\n"}\n')
            self._write_chunk(b"{not-valid-json\n")
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            return

        if mode == "missing_exit":
            self._write_chunk(b'{"stream":"stdout","data":"partial"}\n')
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            return

        if mode == "bad_exit":
            self._write_chunk(b'{"exit":"not-an-int"}\n')
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
            return

        # Normal incremental chunked NDJSON streaming
        stdin_note = f" stdin={body['stdin']}" if "stdin" in body else ""
        sess_note = f" session={body['session']}" if "session" in body else ""
        line1 = json.dumps(
            {"stream": "stdout", "data": f"cmd={' '.join(body['cmd'])}{stdin_note}{sess_note}\n"}
        ).encode("utf-8") + b"\n"
        line2 = json.dumps({"stream": "stderr", "data": "warn: sample\n"}).encode("utf-8") + b"\n"
        line3 = json.dumps({"stream": "stdout", "data": "done\n"}).encode("utf-8") + b"\n"
        line4 = json.dumps({"exit": 0}).encode("utf-8") + b"\n"

        self._write_chunk(line1)
        time.sleep(0.01)
        self._write_chunk(line2)
        self._write_chunk(line3)
        self._write_chunk(line4)
        self.wfile.write(b"0\r\n\r\n")
        self.wfile.flush()

    def do_GET(self) -> None:
        self._handle("GET")

    def do_POST(self) -> None:
        self._handle("POST")

    def do_PATCH(self) -> None:
        self._handle("PATCH")

    def do_DELETE(self) -> None:
        self._handle("DELETE")


@pytest.fixture
def mock_shinu() -> Iterator[tuple[str, MockShinuState]]:
    state = MockShinuState()

    class BoundHandler(_MockShinuHandler):
        pass

    BoundHandler.state = state
    server = ThreadingHTTPServer(("127.0.0.1", 0), BoundHandler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{port}", state
    finally:
        server.shutdown()
        server.server_close()
