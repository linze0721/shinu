"""Synchronous and asynchronous HTTP/HTTPS clients for the Shinu REST API."""

from __future__ import annotations

from collections.abc import AsyncIterator, Iterable, Iterator
from types import TracebackType
from typing import Any, BinaryIO

import httpx

from shinu._internal import (
    UNSET,
    _UnsetType,
    build_create_space_body,
    build_exec_body,
    build_fork_body,
    build_project_limits_body,
    build_resize_space_body,
    encode_segment,
    parse_images_response,
    parse_ndjson_event,
    prepare_upload_payload,
    resolve_endpoint,
    resolve_token,
    validate_guest_path,
)
from shinu.errors import ShinuConfigError, ShinuStreamError, error_for_status
from shinu.models import (
    CheckoutResult,
    Checkpoint,
    ClearLimitsResult,
    CompactSpaceResult,
    DeleteCommitResult,
    DeleteSpaceResult,
    DeleteTemplateResult,
    DiffResult,
    ExecEvent,
    ExecExitEvent,
    ExecResult,
    ExecStderrEvent,
    ExecStdoutEvent,
    GcResult,
    ImageInfo,
    Job,
    JobList,
    JobLogs,
    Limits,
    PushResult,
    ReadySpec,
    SnapshotMode,
    Space,
    SpaceList,
    StartSpaceResult,
    StopSpaceResult,
    Template,
    UsageSummary,
)

DEFAULT_TIMEOUT = httpx.Timeout(connect=10.0, read=600.0, write=60.0, pool=10.0)


def _diff_params(
    *,
    from_commit: str | None = None,
    to_commit: str | None = None,
    all: bool = False,
    limit: int | None = None,
) -> dict[str, str]:
    params: dict[str, str] = {}
    if from_commit is not None:
        params["from"] = from_commit
    if to_commit is not None:
        params["to"] = to_commit
    if all:
        params["all"] = "1"
    if limit is not None:
        params["limit"] = str(limit)
    return params


def _usage_params(*, from_ts: int | None = None, to_ts: int | None = None) -> dict[str, str]:
    params: dict[str, str] = {}
    if from_ts is not None:
        params["from"] = str(from_ts)
    if to_ts is not None:
        params["to"] = str(to_ts)
    return params


class ShinuClient:
    """Synchronous client for the Shinu HTTP/HTTPS REST API."""

    def __init__(
        self,
        *,
        endpoint: str | None = None,
        token: str | None = None,
        timeout: float | httpx.Timeout | None = DEFAULT_TIMEOUT,
        http_client: httpx.Client | None = None,
    ) -> None:
        self.endpoint = resolve_endpoint(endpoint)
        self._token = resolve_token(token)
        self._owns_client = http_client is None
        self._client = (
            http_client
            if http_client is not None
            else httpx.Client(
                base_url=self.endpoint,
                timeout=timeout,
                headers={"Authorization": f"Bearer {self._token}"},
            )
        )

    def __enter__(self) -> ShinuClient:
        return self

    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc_val: BaseException | None,
        exc_tb: TracebackType | None,
    ) -> None:
        self.close()

    def close(self) -> None:
        """Close the underlying HTTP connection pool if owned by this client."""
        if self._owns_client:
            self._client.close()

    def _headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        headers = {"Authorization": f"Bearer {self._token}"}
        if extra:
            headers.update(extra)
        return headers

    def _url(self, path: str) -> str:
        return f"{self.endpoint}{path}"

    def _request_json(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any] | None = None,
        params: dict[str, str] | None = None,
    ) -> Any:
        headers = self._headers(
            {"Content-Type": "application/json"} if json_body is not None else None
        )
        response = self._client.request(
            method,
            self._url(path),
            json=json_body,
            params=params,
            headers=headers,
        )
        if not (200 <= response.status_code < 300):
            raise error_for_status(response.status_code, response.content)
        return response.json()

    # ── Space Lifecycle ──────────────────────────────────────────────────

    def create_space(
        self,
        name: str,
        *,
        image: str | None = None,
        vcpus: int | None = None,
        mem_mib: int | None = None,
        disk_mib: int | None = None,
        network: str | None = None,
        ttl_seconds: int | None = None,
        readiness: ReadySpec | dict[str, Any] | None = None,
    ) -> Space:
        """Create a new space (POST /v1/spaces)."""
        body = build_create_space_body(
            name,
            image=image,
            vcpus=vcpus,
            mem_mib=mem_mib,
            disk_mib=disk_mib,
            network=network,
            ttl_seconds=ttl_seconds,
            readiness=readiness,
        )
        data = self._request_json("POST", "/v1/spaces", json_body=body)
        return Space.from_dict(data)

    def list_spaces(self) -> SpaceList:
        """List spaces and checkpoints in the authenticated project (GET /v1/spaces)."""
        data = self._request_json("GET", "/v1/spaces")
        return SpaceList.from_dict(data)

    def delete_space(self, name: str) -> DeleteSpaceResult:
        """Delete a space and its images (DELETE /v1/spaces/{name})."""
        data = self._request_json("DELETE", f"/v1/spaces/{encode_segment(name)}")
        return DeleteSpaceResult.from_dict(data)

    def resize_space(
        self,
        name: str,
        *,
        vcpus: int | _UnsetType | None = UNSET,
        mem_mib: int | _UnsetType | None = UNSET,
        disk_mib: int | _UnsetType | None = UNSET,
        readiness: ReadySpec | dict[str, Any] | _UnsetType | None = UNSET,
    ) -> Space:
        """Resize a stopped space (PATCH /v1/spaces/{name})."""
        body = build_resize_space_body(
            vcpus=vcpus,
            mem_mib=mem_mib,
            disk_mib=disk_mib,
            readiness=readiness,
        )
        data = self._request_json("PATCH", f"/v1/spaces/{encode_segment(name)}", json_body=body)
        return Space.from_dict(data)

    def set_lease(self, name: str, ttl_seconds: int | None) -> Space:
        """Set or clear a space lease (PATCH /v1/spaces/{name}/lease)."""
        data = self._request_json(
            "PATCH",
            f"/v1/spaces/{encode_segment(name)}/lease",
            json_body={"ttl_seconds": ttl_seconds},
        )
        return Space.from_dict(data)

    def start_space(self, name: str) -> StartSpaceResult:
        """Start a stopped space VM (POST /v1/spaces/{name}/start)."""
        data = self._request_json("POST", f"/v1/spaces/{encode_segment(name)}/start")
        return StartSpaceResult.from_dict(data)

    def stop_space(self, name: str) -> StopSpaceResult:
        """Stop a running space VM (POST /v1/spaces/{name}/stop)."""
        data = self._request_json("POST", f"/v1/spaces/{encode_segment(name)}/stop")
        return StopSpaceResult.from_dict(data)

    def compact_space(self, name: str) -> CompactSpaceResult:
        """Compact a stopped space image (POST /v1/spaces/{name}/compact)."""
        data = self._request_json("POST", f"/v1/spaces/{encode_segment(name)}/compact")
        return CompactSpaceResult.from_dict(data)

    # ── Command Execution & Binary File Transfer ─────────────────────────

    def exec_stream(
        self,
        space: str,
        cmd: list[str],
        *,
        stdin: str | None = None,
        session: str | None = None,
    ) -> Iterator[ExecEvent]:
        """Stream chunked NDJSON events from POST /v1/spaces/{name}/exec."""
        body = build_exec_body(cmd, stdin=stdin, session=session)
        headers = self._headers({"Content-Type": "application/json"})
        with self._client.stream(
            "POST",
            self._url(f"/v1/spaces/{encode_segment(space)}/exec"),
            json=body,
            headers=headers,
        ) as response:
            if not (200 <= response.status_code < 300):
                raise error_for_status(response.status_code, response.read())

            saw_exit = False
            for line in response.iter_lines():
                event = parse_ndjson_event(line)
                if event is None:
                    continue
                if isinstance(event, ExecExitEvent):
                    saw_exit = True
                yield event

            if not saw_exit:
                raise ShinuStreamError("exec stream ended without a terminal exit event")

    def exec(
        self,
        space: str,
        cmd: list[str],
        *,
        stdin: str | None = None,
        session: str | None = None,
    ) -> ExecResult:
        """Execute a command and collect complete stdout, stderr, and exit code."""
        stdout_parts: list[str] = []
        stderr_parts: list[str] = []
        exit_code: int | None = None

        for event in self.exec_stream(space, cmd, stdin=stdin, session=session):
            if isinstance(event, ExecStdoutEvent):
                stdout_parts.append(event.data)
            elif isinstance(event, ExecStderrEvent):
                stderr_parts.append(event.data)
            elif isinstance(event, ExecExitEvent):
                exit_code = event.exit_code

        if exit_code is None:
            raise ShinuStreamError("exec stream ended without a terminal exit event")

        return ExecResult(
            stdout="".join(stdout_parts),
            stderr="".join(stderr_parts),
            exit_code=exit_code,
        )

    def push(
        self,
        space: str,
        path: str,
        data: bytes | bytearray | memoryview | BinaryIO | Iterable[bytes],
        *,
        content_length: int | None = None,
    ) -> PushResult:
        """Stream raw binary bytes (up to 256 MiB) into a guest file."""
        validate_guest_path(path)
        payload, length = prepare_upload_payload(data, content_length)
        headers = self._headers(
            {
                "Content-Type": "application/octet-stream",
                "Content-Length": str(length),
            }
        )
        response = self._client.post(
            self._url(f"/v1/spaces/{encode_segment(space)}/push"),
            params={"path": path},
            content=payload,
            headers=headers,
        )
        if not (200 <= response.status_code < 300):
            raise error_for_status(response.status_code, response.content)
        return PushResult.from_dict(response.json())

    def pull_stream(
        self,
        space: str,
        path: str,
        *,
        chunk_size: int = 65536,
    ) -> Iterator[bytes]:
        """Stream raw binary bytes from a guest file (GET /v1/spaces/{name}/pull)."""
        validate_guest_path(path)
        with self._client.stream(
            "GET",
            self._url(f"/v1/spaces/{encode_segment(space)}/pull"),
            params={"path": path},
            headers=self._headers(),
        ) as response:
            if not (200 <= response.status_code < 300):
                raise error_for_status(response.status_code, response.read())
            yield from response.iter_bytes(chunk_size=chunk_size)

    def pull(self, space: str, path: str) -> bytes:
        """Download a raw binary file from a guest space."""
        return b"".join(self.pull_stream(space, path))

    # ── Git-like Versioning ──────────────────────────────────────────────

    def commit(
        self,
        space: str,
        *,
        note: str = "",
        hot: bool = False,
        snapshot: SnapshotMode = "none",
    ) -> Checkpoint:
        """Create an immutable checkpoint commit (POST /v1/spaces/{name}/commits)."""
        data = self._request_json(
            "POST",
            f"/v1/spaces/{encode_segment(space)}/commits",
            json_body={"note": note, "hot": hot, "snapshot": snapshot},
        )
        return Checkpoint.from_dict(data)

    def log(self, space: str) -> list[Checkpoint]:
        """Fetch commit history reachable from HEAD (GET /v1/spaces/{name}/log)."""
        data = self._request_json("GET", f"/v1/spaces/{encode_segment(space)}/log")
        return [Checkpoint.from_dict(item) for item in data.get("commits", [])]

    def reflog(self, space: str) -> list[Checkpoint]:
        """Fetch full reflog history (GET /v1/spaces/{name}/reflog)."""
        data = self._request_json("GET", f"/v1/spaces/{encode_segment(space)}/reflog")
        return [Checkpoint.from_dict(item) for item in data.get("entries", [])]

    def diff(
        self,
        space: str,
        *,
        from_commit: str | None = None,
        to_commit: str | None = None,
        all: bool = False,
        limit: int | None = None,
    ) -> DiffResult:
        """Compare filesystem trees (GET /v1/spaces/{name}/diff)."""
        data = self._request_json(
            "GET",
            f"/v1/spaces/{encode_segment(space)}/diff",
            params=_diff_params(
                from_commit=from_commit,
                to_commit=to_commit,
                all=all,
                limit=limit,
            ),
        )
        return DiffResult.from_dict(data)

    def checkout(self, space: str, commit: str) -> CheckoutResult:
        """Rewind a space to a commit (POST /v1/spaces/{name}/checkout)."""
        data = self._request_json(
            "POST",
            f"/v1/spaces/{encode_segment(space)}/checkout",
            json_body={"commit": commit},
        )
        return CheckoutResult.from_dict(data)

    def fork(
        self,
        commit_id: str,
        name: str,
        *,
        ttl_seconds: int | None = None,
        write_cap_mib: int | None = None,
        readiness: ReadySpec | dict[str, Any] | None = None,
    ) -> Space:
        """Fork a new space from an existing commit (POST /v1/commits/{id}/fork)."""
        body = build_fork_body(
            name,
            ttl_seconds=ttl_seconds,
            write_cap_mib=write_cap_mib,
            readiness=readiness,
        )
        data = self._request_json(
            "POST",
            f"/v1/commits/{encode_segment(commit_id)}/fork",
            json_body=body,
        )
        return Space.from_dict(data)

    def delete_commit(self, commit_id: str, *, detach: bool = False) -> DeleteCommitResult:
        """Delete an unreferenced commit (DELETE /v1/commits/{id})."""
        body = {"detach": True} if detach else None
        data = self._request_json(
            "DELETE",
            f"/v1/commits/{encode_segment(commit_id)}",
            json_body=body,
        )
        return DeleteCommitResult.from_dict(data)

    # ── Templates ────────────────────────────────────────────────────────

    def list_templates(self) -> list[Template]:
        """List project-scoped checkpoint templates (GET /v1/templates)."""
        data = self._request_json("GET", "/v1/templates")
        return [Template.from_dict(item) for item in data.get("templates", [])]

    def create_template(self, name: str, checkpoint: str) -> Template:
        """Create an immutable checkpoint template (POST /v1/templates)."""
        data = self._request_json(
            "POST",
            "/v1/templates",
            json_body={"name": name, "checkpoint": checkpoint},
        )
        return Template.from_dict(data)

    def delete_template(self, name: str) -> DeleteTemplateResult:
        """Delete a template reference (DELETE /v1/templates/{name})."""
        data = self._request_json("DELETE", f"/v1/templates/{encode_segment(name)}")
        return DeleteTemplateResult.from_dict(data)

    def fork_template(
        self,
        template: str,
        name: str,
        *,
        ttl_seconds: int | None = None,
    ) -> Space:
        """Fork a space from a checkpoint template (POST /v1/templates/{name}/fork)."""
        body: dict[str, Any] = {"name": name}
        if ttl_seconds is not None:
            body["ttl_seconds"] = ttl_seconds
        data = self._request_json(
            "POST",
            f"/v1/templates/{encode_segment(template)}/fork",
            json_body=body,
        )
        return Space.from_dict(data)

    # ── Detached Jobs ────────────────────────────────────────────────────

    def submit_job(
        self,
        space: str,
        cmd: list[str],
        *,
        stdin: str | None = None,
    ) -> Job:
        """Submit a detached job (POST /v1/spaces/{name}/jobs)."""
        if not cmd:
            raise ShinuConfigError("cmd must not be empty")
        body: dict[str, Any] = {"cmd": list(cmd)}
        if stdin is not None:
            body["stdin"] = stdin
        data = self._request_json(
            "POST",
            f"/v1/spaces/{encode_segment(space)}/jobs",
            json_body=body,
        )
        return Job.from_dict(data)

    def list_jobs(self) -> JobList:
        """List detached jobs in the authenticated project (GET /v1/jobs)."""
        data = self._request_json("GET", "/v1/jobs")
        return JobList.from_dict(data)

    def get_job(self, job_id: str) -> Job:
        """Retrieve a detached job by ID (GET /v1/jobs/{id})."""
        data = self._request_json("GET", f"/v1/jobs/{encode_segment(job_id)}")
        return Job.from_dict(data)

    def get_job_logs(self, job_id: str) -> JobLogs:
        """Retrieve terminal-rendered logs for a detached job (GET /v1/jobs/{id}/logs)."""
        data = self._request_json("GET", f"/v1/jobs/{encode_segment(job_id)}/logs")
        return JobLogs.from_dict(data)

    def cancel_job(self, job_id: str) -> Job:
        """Request cancellation of a detached job (POST /v1/jobs/{id}/cancel)."""
        data = self._request_json("POST", f"/v1/jobs/{encode_segment(job_id)}/cancel")
        return Job.from_dict(data)

    # ── Images, Usage, Limits & GC ───────────────────────────────────────

    def list_images(self) -> list[ImageInfo]:
        """List available guest base images (GET /v1/images)."""
        data = self._request_json("GET", "/v1/images")
        return parse_images_response(data)

    def usage(
        self,
        *,
        from_ts: int | None = None,
        to_ts: int | None = None,
    ) -> UsageSummary:
        """Query project usage summary metrics (GET /v1/usage)."""
        data = self._request_json(
            "GET",
            "/v1/usage",
            params=_usage_params(from_ts=from_ts, to_ts=to_ts),
        )
        return UsageSummary.from_dict(data)

    def limits(self) -> Limits:
        """Query quota limits and current usage for the authenticated project (GET /v1/limits)."""
        data = self._request_json("GET", "/v1/limits")
        return Limits.from_dict(data)

    def get_project_limits(self, project: str) -> Limits:
        """Query quota limits for a specific project (GET /v1/projects/{project}/limits)."""
        data = self._request_json("GET", f"/v1/projects/{encode_segment(project)}/limits")
        return Limits.from_dict(data)

    def set_project_limits(
        self,
        project: str,
        *,
        max_spaces: int | _UnsetType | None = UNSET,
        max_disk_mib: int | _UnsetType | None = UNSET,
        max_running: int | _UnsetType | None = UNSET,
        api_per_min: int | _UnsetType | None = UNSET,
    ) -> Limits:
        """Set per-project quota overrides (PATCH /v1/projects/{project}/limits, admin token)."""
        body = build_project_limits_body(
            max_spaces=max_spaces,
            max_disk_mib=max_disk_mib,
            max_running=max_running,
            api_per_min=api_per_min,
        )
        data = self._request_json(
            "PATCH",
            f"/v1/projects/{encode_segment(project)}/limits",
            json_body=body,
        )
        return Limits.from_dict(data)

    def clear_project_limits(self, project: str) -> ClearLimitsResult:
        """Clear per-project quota overrides (DELETE /v1/projects/{project}/limits)."""
        data = self._request_json("DELETE", f"/v1/projects/{encode_segment(project)}/limits")
        return ClearLimitsResult.from_dict(data)

    def gc(self, *, free_below: int, dry_run: bool = False) -> GcResult:
        """Run garbage collection on unreferenced checkpoints (POST /v1/gc)."""
        data = self._request_json(
            "POST",
            "/v1/gc",
            json_body={"free_below": free_below, "dry_run": dry_run},
        )
        return GcResult.from_dict(data)


class AsyncShinuClient:
    """Asynchronous client for the Shinu HTTP/HTTPS REST API."""

    def __init__(
        self,
        *,
        endpoint: str | None = None,
        token: str | None = None,
        timeout: float | httpx.Timeout | None = DEFAULT_TIMEOUT,
        http_client: httpx.AsyncClient | None = None,
    ) -> None:
        self.endpoint = resolve_endpoint(endpoint)
        self._token = resolve_token(token)
        self._owns_client = http_client is None
        self._client = (
            http_client
            if http_client is not None
            else httpx.AsyncClient(
                base_url=self.endpoint,
                timeout=timeout,
                headers={"Authorization": f"Bearer {self._token}"},
            )
        )

    async def __aenter__(self) -> AsyncShinuClient:
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc_val: BaseException | None,
        exc_tb: TracebackType | None,
    ) -> None:
        await self.aclose()

    async def aclose(self) -> None:
        """Close the underlying async HTTP connection pool if owned by this client."""
        if self._owns_client:
            await self._client.aclose()

    def _headers(self, extra: dict[str, str] | None = None) -> dict[str, str]:
        headers = {"Authorization": f"Bearer {self._token}"}
        if extra:
            headers.update(extra)
        return headers

    def _url(self, path: str) -> str:
        return f"{self.endpoint}{path}"

    async def _request_json(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any] | None = None,
        params: dict[str, str] | None = None,
    ) -> Any:
        headers = self._headers(
            {"Content-Type": "application/json"} if json_body is not None else None
        )
        response = await self._client.request(
            method,
            self._url(path),
            json=json_body,
            params=params,
            headers=headers,
        )
        if not (200 <= response.status_code < 300):
            raise error_for_status(response.status_code, response.content)
        return response.json()

    # ── Space Lifecycle ──────────────────────────────────────────────────

    async def create_space(
        self,
        name: str,
        *,
        image: str | None = None,
        vcpus: int | None = None,
        mem_mib: int | None = None,
        disk_mib: int | None = None,
        network: str | None = None,
        ttl_seconds: int | None = None,
        readiness: ReadySpec | dict[str, Any] | None = None,
    ) -> Space:
        """Create a new space (POST /v1/spaces)."""
        body = build_create_space_body(
            name,
            image=image,
            vcpus=vcpus,
            mem_mib=mem_mib,
            disk_mib=disk_mib,
            network=network,
            ttl_seconds=ttl_seconds,
            readiness=readiness,
        )
        data = await self._request_json("POST", "/v1/spaces", json_body=body)
        return Space.from_dict(data)

    async def list_spaces(self) -> SpaceList:
        """List spaces and checkpoints in the authenticated project (GET /v1/spaces)."""
        data = await self._request_json("GET", "/v1/spaces")
        return SpaceList.from_dict(data)

    async def delete_space(self, name: str) -> DeleteSpaceResult:
        """Delete a space and its images (DELETE /v1/spaces/{name})."""
        data = await self._request_json("DELETE", f"/v1/spaces/{encode_segment(name)}")
        return DeleteSpaceResult.from_dict(data)

    async def resize_space(
        self,
        name: str,
        *,
        vcpus: int | _UnsetType | None = UNSET,
        mem_mib: int | _UnsetType | None = UNSET,
        disk_mib: int | _UnsetType | None = UNSET,
        readiness: ReadySpec | dict[str, Any] | _UnsetType | None = UNSET,
    ) -> Space:
        """Resize a stopped space (PATCH /v1/spaces/{name})."""
        body = build_resize_space_body(
            vcpus=vcpus,
            mem_mib=mem_mib,
            disk_mib=disk_mib,
            readiness=readiness,
        )
        data = await self._request_json(
            "PATCH", f"/v1/spaces/{encode_segment(name)}", json_body=body
        )
        return Space.from_dict(data)

    async def set_lease(self, name: str, ttl_seconds: int | None) -> Space:
        """Set or clear a space lease (PATCH /v1/spaces/{name}/lease)."""
        data = await self._request_json(
            "PATCH",
            f"/v1/spaces/{encode_segment(name)}/lease",
            json_body={"ttl_seconds": ttl_seconds},
        )
        return Space.from_dict(data)

    async def start_space(self, name: str) -> StartSpaceResult:
        """Start a stopped space VM (POST /v1/spaces/{name}/start)."""
        data = await self._request_json("POST", f"/v1/spaces/{encode_segment(name)}/start")
        return StartSpaceResult.from_dict(data)

    async def stop_space(self, name: str) -> StopSpaceResult:
        """Stop a running space VM (POST /v1/spaces/{name}/stop)."""
        data = await self._request_json("POST", f"/v1/spaces/{encode_segment(name)}/stop")
        return StopSpaceResult.from_dict(data)

    async def compact_space(self, name: str) -> CompactSpaceResult:
        """Compact a stopped space image (POST /v1/spaces/{name}/compact)."""
        data = await self._request_json("POST", f"/v1/spaces/{encode_segment(name)}/compact")
        return CompactSpaceResult.from_dict(data)

    # ── Command Execution & Binary File Transfer ─────────────────────────

    async def exec_stream(
        self,
        space: str,
        cmd: list[str],
        *,
        stdin: str | None = None,
        session: str | None = None,
    ) -> AsyncIterator[ExecEvent]:
        """Stream chunked NDJSON events from POST /v1/spaces/{name}/exec."""
        body = build_exec_body(cmd, stdin=stdin, session=session)
        headers = self._headers({"Content-Type": "application/json"})
        async with self._client.stream(
            "POST",
            self._url(f"/v1/spaces/{encode_segment(space)}/exec"),
            json=body,
            headers=headers,
        ) as response:
            if not (200 <= response.status_code < 300):
                raise error_for_status(response.status_code, await response.aread())

            saw_exit = False
            async for line in response.aiter_lines():
                event = parse_ndjson_event(line)
                if event is None:
                    continue
                if isinstance(event, ExecExitEvent):
                    saw_exit = True
                yield event

            if not saw_exit:
                raise ShinuStreamError("exec stream ended without a terminal exit event")

    async def exec(
        self,
        space: str,
        cmd: list[str],
        *,
        stdin: str | None = None,
        session: str | None = None,
    ) -> ExecResult:
        """Execute a command and collect complete stdout, stderr, and exit code."""
        stdout_parts: list[str] = []
        stderr_parts: list[str] = []
        exit_code: int | None = None

        async for event in self.exec_stream(space, cmd, stdin=stdin, session=session):
            if isinstance(event, ExecStdoutEvent):
                stdout_parts.append(event.data)
            elif isinstance(event, ExecStderrEvent):
                stderr_parts.append(event.data)
            elif isinstance(event, ExecExitEvent):
                exit_code = event.exit_code

        if exit_code is None:
            raise ShinuStreamError("exec stream ended without a terminal exit event")

        return ExecResult(
            stdout="".join(stdout_parts),
            stderr="".join(stderr_parts),
            exit_code=exit_code,
        )

    async def push(
        self,
        space: str,
        path: str,
        data: bytes | bytearray | memoryview | BinaryIO | Iterable[bytes] | AsyncIterator[bytes],
        *,
        content_length: int | None = None,
    ) -> PushResult:
        """Stream raw binary bytes (up to 256 MiB) into a guest file."""
        validate_guest_path(path)
        content: bytes | AsyncIterator[bytes]
        length: int
        if isinstance(data, AsyncIterator):
            if content_length is not None:
                from shinu._internal import _validate_upload_length

                _validate_upload_length(content_length)
                content = data
                length = content_length
            else:
                from shinu._internal import _validate_upload_length

                chunks: list[bytes] = []
                total = 0
                async for chunk in data:
                    total += len(chunk)
                    _validate_upload_length(total)
                    chunks.append(chunk)
                content = b"".join(chunks)
                length = total
        else:
            payload, length = prepare_upload_payload(data, content_length)
            content = payload if isinstance(payload, bytes) else _async_wrap_iterable(payload)

        headers = self._headers(
            {
                "Content-Type": "application/octet-stream",
                "Content-Length": str(length),
            }
        )
        response = await self._client.post(
            self._url(f"/v1/spaces/{encode_segment(space)}/push"),
            params={"path": path},
            content=content,
            headers=headers,
        )
        if not (200 <= response.status_code < 300):
            raise error_for_status(response.status_code, response.content)
        return PushResult.from_dict(response.json())

    async def pull_stream(
        self,
        space: str,
        path: str,
        *,
        chunk_size: int = 65536,
    ) -> AsyncIterator[bytes]:
        """Stream raw binary bytes from a guest file (GET /v1/spaces/{name}/pull)."""
        validate_guest_path(path)
        async with self._client.stream(
            "GET",
            self._url(f"/v1/spaces/{encode_segment(space)}/pull"),
            params={"path": path},
            headers=self._headers(),
        ) as response:
            if not (200 <= response.status_code < 300):
                raise error_for_status(response.status_code, await response.aread())
            async for chunk in response.aiter_bytes(chunk_size=chunk_size):
                yield chunk

    async def pull(self, space: str, path: str) -> bytes:
        """Download a raw binary file from a guest space."""
        chunks: list[bytes] = []
        async for chunk in self.pull_stream(space, path):
            chunks.append(chunk)
        return b"".join(chunks)

    # ── Git-like Versioning ──────────────────────────────────────────────

    async def commit(
        self,
        space: str,
        *,
        note: str = "",
        hot: bool = False,
        snapshot: SnapshotMode = "none",
    ) -> Checkpoint:
        """Create an immutable checkpoint commit (POST /v1/spaces/{name}/commits)."""
        data = await self._request_json(
            "POST",
            f"/v1/spaces/{encode_segment(space)}/commits",
            json_body={"note": note, "hot": hot, "snapshot": snapshot},
        )
        return Checkpoint.from_dict(data)

    async def log(self, space: str) -> list[Checkpoint]:
        """Fetch commit history reachable from HEAD (GET /v1/spaces/{name}/log)."""
        data = await self._request_json("GET", f"/v1/spaces/{encode_segment(space)}/log")
        return [Checkpoint.from_dict(item) for item in data.get("commits", [])]

    async def reflog(self, space: str) -> list[Checkpoint]:
        """Fetch full reflog history (GET /v1/spaces/{name}/reflog)."""
        data = await self._request_json("GET", f"/v1/spaces/{encode_segment(space)}/reflog")
        return [Checkpoint.from_dict(item) for item in data.get("entries", [])]

    async def diff(
        self,
        space: str,
        *,
        from_commit: str | None = None,
        to_commit: str | None = None,
        all: bool = False,
        limit: int | None = None,
    ) -> DiffResult:
        """Compare filesystem trees (GET /v1/spaces/{name}/diff)."""
        data = await self._request_json(
            "GET",
            f"/v1/spaces/{encode_segment(space)}/diff",
            params=_diff_params(
                from_commit=from_commit,
                to_commit=to_commit,
                all=all,
                limit=limit,
            ),
        )
        return DiffResult.from_dict(data)

    async def checkout(self, space: str, commit: str) -> CheckoutResult:
        """Rewind a space to a commit (POST /v1/spaces/{name}/checkout)."""
        data = await self._request_json(
            "POST",
            f"/v1/spaces/{encode_segment(space)}/checkout",
            json_body={"commit": commit},
        )
        return CheckoutResult.from_dict(data)

    async def fork(
        self,
        commit_id: str,
        name: str,
        *,
        ttl_seconds: int | None = None,
        write_cap_mib: int | None = None,
        readiness: ReadySpec | dict[str, Any] | None = None,
    ) -> Space:
        """Fork a new space from an existing commit (POST /v1/commits/{id}/fork)."""
        body = build_fork_body(
            name,
            ttl_seconds=ttl_seconds,
            write_cap_mib=write_cap_mib,
            readiness=readiness,
        )
        data = await self._request_json(
            "POST",
            f"/v1/commits/{encode_segment(commit_id)}/fork",
            json_body=body,
        )
        return Space.from_dict(data)

    async def delete_commit(
        self, commit_id: str, *, detach: bool = False
    ) -> DeleteCommitResult:
        """Delete an unreferenced commit (DELETE /v1/commits/{id})."""
        body = {"detach": True} if detach else None
        data = await self._request_json(
            "DELETE",
            f"/v1/commits/{encode_segment(commit_id)}",
            json_body=body,
        )
        return DeleteCommitResult.from_dict(data)

    # ── Templates ────────────────────────────────────────────────────────

    async def list_templates(self) -> list[Template]:
        """List project-scoped checkpoint templates (GET /v1/templates)."""
        data = await self._request_json("GET", "/v1/templates")
        return [Template.from_dict(item) for item in data.get("templates", [])]

    async def create_template(self, name: str, checkpoint: str) -> Template:
        """Create an immutable checkpoint template (POST /v1/templates)."""
        data = await self._request_json(
            "POST",
            "/v1/templates",
            json_body={"name": name, "checkpoint": checkpoint},
        )
        return Template.from_dict(data)

    async def delete_template(self, name: str) -> DeleteTemplateResult:
        """Delete a template reference (DELETE /v1/templates/{name})."""
        data = await self._request_json("DELETE", f"/v1/templates/{encode_segment(name)}")
        return DeleteTemplateResult.from_dict(data)

    async def fork_template(
        self,
        template: str,
        name: str,
        *,
        ttl_seconds: int | None = None,
    ) -> Space:
        """Fork a space from a checkpoint template (POST /v1/templates/{name}/fork)."""
        body: dict[str, Any] = {"name": name}
        if ttl_seconds is not None:
            body["ttl_seconds"] = ttl_seconds
        data = await self._request_json(
            "POST",
            f"/v1/templates/{encode_segment(template)}/fork",
            json_body=body,
        )
        return Space.from_dict(data)

    # ── Detached Jobs ────────────────────────────────────────────────────

    async def submit_job(
        self,
        space: str,
        cmd: list[str],
        *,
        stdin: str | None = None,
    ) -> Job:
        """Submit a detached job (POST /v1/spaces/{name}/jobs)."""
        if not cmd:
            raise ShinuConfigError("cmd must not be empty")
        body: dict[str, Any] = {"cmd": list(cmd)}
        if stdin is not None:
            body["stdin"] = stdin
        data = await self._request_json(
            "POST",
            f"/v1/spaces/{encode_segment(space)}/jobs",
            json_body=body,
        )
        return Job.from_dict(data)

    async def list_jobs(self) -> JobList:
        """List detached jobs in the authenticated project (GET /v1/jobs)."""
        data = await self._request_json("GET", "/v1/jobs")
        return JobList.from_dict(data)

    async def get_job(self, job_id: str) -> Job:
        """Retrieve a detached job by ID (GET /v1/jobs/{id})."""
        data = await self._request_json("GET", f"/v1/jobs/{encode_segment(job_id)}")
        return Job.from_dict(data)

    async def get_job_logs(self, job_id: str) -> JobLogs:
        """Retrieve terminal-rendered logs for a detached job (GET /v1/jobs/{id}/logs)."""
        data = await self._request_json("GET", f"/v1/jobs/{encode_segment(job_id)}/logs")
        return JobLogs.from_dict(data)

    async def cancel_job(self, job_id: str) -> Job:
        """Request cancellation of a detached job (POST /v1/jobs/{id}/cancel)."""
        data = await self._request_json("POST", f"/v1/jobs/{encode_segment(job_id)}/cancel")
        return Job.from_dict(data)

    # ── Images, Usage, Limits & GC ───────────────────────────────────────

    async def list_images(self) -> list[ImageInfo]:
        """List available guest base images (GET /v1/images)."""
        data = await self._request_json("GET", "/v1/images")
        return parse_images_response(data)

    async def usage(
        self,
        *,
        from_ts: int | None = None,
        to_ts: int | None = None,
    ) -> UsageSummary:
        """Query project usage summary metrics (GET /v1/usage)."""
        data = await self._request_json(
            "GET",
            "/v1/usage",
            params=_usage_params(from_ts=from_ts, to_ts=to_ts),
        )
        return UsageSummary.from_dict(data)

    async def limits(self) -> Limits:
        """Query quota limits and current usage for the authenticated project (GET /v1/limits)."""
        data = await self._request_json("GET", "/v1/limits")
        return Limits.from_dict(data)

    async def get_project_limits(self, project: str) -> Limits:
        """Query quota limits for a specific project (GET /v1/projects/{project}/limits)."""
        data = await self._request_json("GET", f"/v1/projects/{encode_segment(project)}/limits")
        return Limits.from_dict(data)

    async def set_project_limits(
        self,
        project: str,
        *,
        max_spaces: int | _UnsetType | None = UNSET,
        max_disk_mib: int | _UnsetType | None = UNSET,
        max_running: int | _UnsetType | None = UNSET,
        api_per_min: int | _UnsetType | None = UNSET,
    ) -> Limits:
        """Set per-project quota overrides (PATCH /v1/projects/{project}/limits, admin token)."""
        body = build_project_limits_body(
            max_spaces=max_spaces,
            max_disk_mib=max_disk_mib,
            max_running=max_running,
            api_per_min=api_per_min,
        )
        data = await self._request_json(
            "PATCH",
            f"/v1/projects/{encode_segment(project)}/limits",
            json_body=body,
        )
        return Limits.from_dict(data)

    async def clear_project_limits(self, project: str) -> ClearLimitsResult:
        """Clear per-project quota overrides (DELETE /v1/projects/{project}/limits)."""
        data = await self._request_json("DELETE", f"/v1/projects/{encode_segment(project)}/limits")
        return ClearLimitsResult.from_dict(data)

    async def gc(self, *, free_below: int, dry_run: bool = False) -> GcResult:
        """Run garbage collection on unreferenced checkpoints (POST /v1/gc)."""
        data = await self._request_json(
            "POST",
            "/v1/gc",
            json_body={"free_below": free_below, "dry_run": dry_run},
        )
        return GcResult.from_dict(data)


async def _async_wrap_iterable(iterable: Iterable[bytes]) -> AsyncIterator[bytes]:
    for chunk in iterable:
        yield chunk
