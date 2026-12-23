"""Typed data models for the Shinu REST API."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Literal

ImageName = Literal["void", "ubuntu", "arch", "rocky"]
SnapshotMode = Literal["none", "full", "diff"]
JobState = Literal["starting", "running", "canceling", "exited", "canceled", "lost"]
DiffStatus = Literal["+", "-", "M"]


@dataclass(frozen=True)
class ReadySpec:
    """Application readiness admission command policy."""

    command: list[str]
    timeout_seconds: int

    def to_dict(self) -> dict[str, Any]:
        return {
            "command": list(self.command),
            "timeout_seconds": self.timeout_seconds,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ReadySpec:
        return cls(
            command=[str(arg) for arg in data["command"]],
            timeout_seconds=int(data["timeout_seconds"]),
        )


def _optional_ready_spec(raw: Any) -> ReadySpec | None:
    if raw is None:
        return None
    if isinstance(raw, dict):
        return ReadySpec.from_dict(raw)
    return None


@dataclass(frozen=True)
class Space:
    """A Shinu microVM space."""

    id: str
    name: str
    project: str
    image: str
    parent: str | None
    head: str | None
    vcpus: int | None
    mem_mib: int | None
    disk_mib: int | None
    network: str | None
    expires_at: str | None
    write_cap_mib: int
    stopped_reason: str | None
    readiness: ReadySpec | None
    created_at: str
    exclusive: int | None = None
    running: bool | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> Space:
        return cls(
            id=str(data["id"]),
            name=str(data["name"]),
            project=str(data.get("project", "default")),
            image=str(data.get("image", "void")),
            parent=data.get("parent"),
            head=data.get("head"),
            vcpus=data.get("vcpus"),
            mem_mib=data.get("mem_mib"),
            disk_mib=data.get("disk_mib"),
            network=data.get("network"),
            expires_at=data.get("expires_at"),
            write_cap_mib=int(data.get("write_cap_mib", 0)),
            stopped_reason=data.get("stopped_reason"),
            readiness=_optional_ready_spec(data.get("readiness")),
            created_at=str(data["created_at"]),
            exclusive=data.get("exclusive"),
            running=data.get("running"),
        )


@dataclass(frozen=True)
class Checkpoint:
    """An immutable commit checkpoint."""

    id: str
    space: str
    project: str
    parent: str | None
    auto: bool
    full: bool
    base: str | None
    vcpus: int | None
    mem_mib: int | None
    disk_mib: int | None
    snapshot_version: str | None
    readiness: ReadySpec | None
    note: str
    created_at: str
    snapshot: str = "none"
    exclusive: int | None = None
    consistency: str | None = None
    pause_ms: int | None = None
    freeze_ms: int | None = None
    thaw_ms: int | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> Checkpoint:
        return cls(
            id=str(data["id"]),
            space=str(data["space"]),
            project=str(data.get("project", "default")),
            parent=data.get("parent"),
            auto=bool(data.get("auto", False)),
            full=bool(data.get("full", False)),
            base=data.get("base"),
            vcpus=data.get("vcpus"),
            mem_mib=data.get("mem_mib"),
            disk_mib=data.get("disk_mib"),
            snapshot_version=data.get("snapshot_version"),
            readiness=_optional_ready_spec(data.get("readiness")),
            note=str(data.get("note", "")),
            created_at=str(data["created_at"]),
            snapshot=str(data.get("snapshot", "none")),
            exclusive=data.get("exclusive"),
            consistency=data.get("consistency"),
            pause_ms=data.get("pause_ms"),
            freeze_ms=data.get("freeze_ms"),
            thaw_ms=data.get("thaw_ms"),
        )


@dataclass(frozen=True)
class SpaceList:
    """Response from GET /v1/spaces."""

    spaces: list[Space]
    ckpts: list[Checkpoint]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> SpaceList:
        return cls(
            spaces=[Space.from_dict(item) for item in data.get("spaces", [])],
            ckpts=[Checkpoint.from_dict(item) for item in data.get("ckpts", [])],
        )


@dataclass(frozen=True)
class DeleteSpaceResult:
    """Response from DELETE /v1/spaces/{name}."""

    removed: str
    id: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DeleteSpaceResult:
        raw_id = data.get("id")
        return cls(
            removed=str(data["removed"]),
            id=str(raw_id) if raw_id is not None else None,
        )


@dataclass(frozen=True)
class StartSpaceResult:
    """Response from POST /v1/spaces/{name}/start."""

    booted: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> StartSpaceResult:
        return cls(booted=bool(data["booted"]))


@dataclass(frozen=True)
class StopSpaceResult:
    """Response from POST /v1/spaces/{name}/stop."""

    stopped: str
    was_running: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> StopSpaceResult:
        return cls(
            stopped=str(data["stopped"]),
            was_running=bool(data["was_running"]),
        )


@dataclass(frozen=True)
class CompactSpaceResult:
    """Response from POST /v1/spaces/{name}/compact."""

    space: str
    id: str
    physical_before_bytes: int
    physical_after_bytes: int
    trimmed_bytes: int
    elapsed_ms: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> CompactSpaceResult:
        return cls(
            space=str(data["space"]),
            id=str(data["id"]),
            physical_before_bytes=int(data["physical_before_bytes"]),
            physical_after_bytes=int(data["physical_after_bytes"]),
            trimmed_bytes=int(data["trimmed_bytes"]),
            elapsed_ms=int(data["elapsed_ms"]),
        )


@dataclass(frozen=True)
class CheckoutResult:
    """Response from POST /v1/spaces/{name}/checkout."""

    head: str
    auto_commit: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> CheckoutResult:
        return cls(
            head=str(data["head"]),
            auto_commit=str(data["auto_commit"]),
        )


@dataclass(frozen=True)
class DeleteCommitResult:
    """Response from DELETE /v1/commits/{id}."""

    removed: str
    detached: list[str] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DeleteCommitResult:
        raw_detached = data.get("detached")
        return cls(
            removed=str(data["removed"]),
            detached=[str(item) for item in raw_detached] if raw_detached is not None else None,
        )


@dataclass(frozen=True)
class DiffEntry:
    """A single file entry in a filesystem diff."""

    status: str
    path: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DiffEntry:
        return cls(status=str(data["status"]), path=str(data["path"]))


@dataclass(frozen=True)
class DiffSummary:
    """Aggregated counts in a filesystem diff."""

    added: int
    removed: int
    modified: int
    total: int
    reported: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DiffSummary:
        return cls(
            added=int(data.get("added", 0)),
            removed=int(data.get("removed", 0)),
            modified=int(data.get("modified", 0)),
            total=int(data.get("total", 0)),
            reported=int(data.get("reported", 0)),
        )


@dataclass(frozen=True)
class DiffResult:
    """Response from GET /v1/spaces/{name}/diff."""

    entries: list[DiffEntry]
    comparison: str = "size_or_mtime"
    added: int = 0
    removed: int = 0
    modified: int = 0
    total: int = 0
    reported: int = 0
    summary: DiffSummary | None = None
    limit: int = 0
    truncated: bool = False
    excluded: list[str] | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DiffResult:
        entries = [DiffEntry.from_dict(item) for item in data.get("entries", [])]
        raw_summary = data.get("summary")
        summary = DiffSummary.from_dict(raw_summary) if isinstance(raw_summary, dict) else None
        raw_excluded = data.get("excluded")
        excluded = [str(item) for item in raw_excluded] if isinstance(raw_excluded, list) else None
        return cls(
            entries=entries,
            comparison=str(data.get("comparison", "size_or_mtime")),
            added=int(data.get("added", 0)),
            removed=int(data.get("removed", 0)),
            modified=int(data.get("modified", 0)),
            total=int(data.get("total", len(entries))),
            reported=int(data.get("reported", len(entries))),
            summary=summary,
            limit=int(data.get("limit", 0)),
            truncated=bool(data.get("truncated", False)),
            excluded=excluded,
        )


@dataclass(frozen=True)
class Template:
    """An immutable project-scoped checkpoint template."""

    name: str
    checkpoint: str
    created_at: str
    project: str | None = None

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> Template:
        raw_project = data.get("project")
        return cls(
            name=str(data["name"]),
            checkpoint=str(data["checkpoint"]),
            created_at=str(data["created_at"]),
            project=str(raw_project) if raw_project is not None else None,
        )


@dataclass(frozen=True)
class DeleteTemplateResult:
    """Response from DELETE /v1/templates/{name}."""

    removed: str
    checkpoint: str

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> DeleteTemplateResult:
        return cls(
            removed=str(data["removed"]),
            checkpoint=str(data["checkpoint"]),
        )


@dataclass(frozen=True)
class Job:
    """A detached job record."""

    id: str
    project: str
    space: str
    command: list[str]
    state: str
    created_at: str
    started_at: str | None
    finished_at: str | None
    exit_code: int | None
    error: str | None
    log_bytes: int
    log_truncated: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> Job:
        return cls(
            id=str(data["id"]),
            project=str(data["project"]),
            space=str(data["space"]),
            command=[str(arg) for arg in data.get("command", [])],
            state=str(data["state"]),
            created_at=str(data["created_at"]),
            started_at=data.get("started_at"),
            finished_at=data.get("finished_at"),
            exit_code=data.get("exit_code"),
            error=data.get("error"),
            log_bytes=int(data.get("log_bytes", 0)),
            log_truncated=bool(data.get("log_truncated", False)),
        )


@dataclass(frozen=True)
class JobList:
    """Response from GET /v1/jobs."""

    jobs: list[Job]
    truncated: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> JobList:
        return cls(
            jobs=[Job.from_dict(item) for item in data.get("jobs", [])],
            truncated=bool(data.get("truncated", False)),
        )


@dataclass(frozen=True)
class JobLogs:
    """Response from GET /v1/jobs/{id}/logs."""

    id: str
    data: str
    log_bytes: int
    log_truncated: bool
    terminal: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> JobLogs:
        return cls(
            id=str(data["id"]),
            data=str(data.get("data", "")),
            log_bytes=int(data.get("log_bytes", 0)),
            log_truncated=bool(data.get("log_truncated", False)),
            terminal=bool(data.get("terminal", False)),
        )


@dataclass(frozen=True)
class PushResult:
    """Response from POST /v1/spaces/{name}/push."""

    path: str
    bytes: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> PushResult:
        return cls(
            path=str(data["path"]),
            bytes=int(data["bytes"]),
        )


@dataclass(frozen=True)
class ImageInfo:
    """An available guest base image."""

    image: str
    built: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ImageInfo:
        return cls(
            image=str(data["image"]),
            built=bool(data.get("built", False)),
        )


@dataclass(frozen=True)
class UsageSummary:
    """Aggregated resource usage metrics for a project."""

    project: str
    spaces_created: int
    vm_seconds: int
    disk_mib_hour: int
    api_calls: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> UsageSummary:
        return cls(
            project=str(data["project"]),
            spaces_created=int(data.get("spaces_created", 0)),
            vm_seconds=int(data.get("vm_seconds", 0)),
            disk_mib_hour=int(data.get("disk_mib_hour", 0)),
            api_calls=int(data.get("api_calls", 0)),
        )


@dataclass(frozen=True)
class LimitsUsed:
    """Current resource usage reported by GET /v1/limits."""

    spaces: int
    disk_mib: int
    running: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> LimitsUsed:
        return cls(
            spaces=int(data.get("spaces", 0)),
            disk_mib=int(data.get("disk_mib", 0)),
            running=int(data.get("running", 0)),
        )


@dataclass(frozen=True)
class Limits:
    """Project quota limits and current resource usage."""

    max_spaces: int
    max_disk_mib: int
    max_vcpus: int
    max_mem_mib: int
    max_running: int
    api_per_min: int
    used: LimitsUsed

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> Limits:
        return cls(
            max_spaces=int(data["max_spaces"]),
            max_disk_mib=int(data["max_disk_mib"]),
            max_vcpus=int(data.get("max_vcpus", 0)),
            max_mem_mib=int(data.get("max_mem_mib", 0)),
            max_running=int(data["max_running"]),
            api_per_min=int(data["api_per_min"]),
            used=LimitsUsed.from_dict(data.get("used", {})),
        )


@dataclass(frozen=True)
class ClearLimitsResult:
    """Response from DELETE /v1/projects/{project}/limits."""

    project: str
    cleared: bool

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> ClearLimitsResult:
        return cls(
            project=str(data["project"]),
            cleared=bool(data.get("cleared", True)),
        )


@dataclass(frozen=True)
class GcDeletedItem:
    """A single checkpoint reclaimed or eligible for reclamation by GC."""

    id: str
    note: str
    exclusive: int

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> GcDeletedItem:
        return cls(
            id=str(data["id"]),
            note=str(data.get("note", "")),
            exclusive=int(data.get("exclusive", 0)),
        )


@dataclass(frozen=True)
class GcResult:
    """Response from POST /v1/gc."""

    dry_run: bool
    reclaimed: int
    deleted: list[GcDeletedItem]

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> GcResult:
        return cls(
            dry_run=bool(data["dry_run"]),
            reclaimed=int(data["reclaimed"]),
            deleted=[GcDeletedItem.from_dict(item) for item in data.get("deleted", [])],
        )


@dataclass(frozen=True)
class ExecStdoutEvent:
    """A stdout chunk emitted by POST /v1/spaces/{name}/exec."""

    data: str
    stream: Literal["stdout"] = "stdout"


@dataclass(frozen=True)
class ExecStderrEvent:
    """A stderr chunk emitted by POST /v1/spaces/{name}/exec."""

    data: str
    stream: Literal["stderr"] = "stderr"


@dataclass(frozen=True)
class ExecExitEvent:
    """Terminal exit status event emitted at the end of an exec stream."""

    exit_code: int


ExecEvent = ExecStdoutEvent | ExecStderrEvent | ExecExitEvent


@dataclass(frozen=True)
class ExecResult:
    """Collected output and exit code from a synchronous exec call."""

    stdout: str
    stderr: str
    exit_code: int
