"""Internal helpers shared by synchronous and asynchronous Shinu clients."""

from __future__ import annotations

import json
import os
from collections.abc import Iterable
from typing import Any, BinaryIO, Final
from urllib.parse import quote, urlsplit

from shinu.errors import ShinuConfigError, ShinuStreamError
from shinu.models import (
    ExecEvent,
    ExecExitEvent,
    ExecStderrEvent,
    ExecStdoutEvent,
    ImageInfo,
    ReadySpec,
)

DEFAULT_ENDPOINT: Final[str] = "http://127.0.0.1:7878"
MAX_UPLOAD_BYTES: Final[int] = 256 * 1024 * 1024  # 256 MiB


class _UnsetType:
    """Sentinel distinguishing an omitted PATCH parameter from explicit None."""

    def __repr__(self) -> str:
        return "UNSET"


UNSET: Final[_UnsetType] = _UnsetType()


def resolve_endpoint(endpoint: str | None) -> str:
    """Resolve and validate the Shinu endpoint URL (supports http:// and https://)."""
    raw = endpoint if endpoint is not None else os.environ.get("SHINU_ENDPOINT", "")
    raw = raw.strip()
    if not raw:
        if endpoint is not None:
            raise ShinuConfigError("endpoint must not be empty")
        raw = DEFAULT_ENDPOINT

    if any(ord(ch) < 32 or ch.isspace() for ch in raw):
        raise ShinuConfigError("endpoint must not contain whitespace or control characters")

    parsed = urlsplit(raw)
    if parsed.scheme not in ("http", "https"):
        raise ShinuConfigError("endpoint must use the http:// or https:// scheme")
    if not parsed.netloc or not parsed.hostname:
        raise ShinuConfigError("endpoint must contain a valid host")
    if parsed.query or parsed.fragment:
        raise ShinuConfigError("endpoint must not contain query parameters or fragments")

    return raw.rstrip("/")


def resolve_token(token: str | None) -> str:
    """Resolve and validate the Shinu bearer token."""
    raw = token if token is not None else os.environ.get("SHINU_TOKEN", "")
    if not raw:
        raise ShinuConfigError(
            "missing bearer token; set SHINU_TOKEN or pass token explicitly"
        )
    if "\r" in raw or "\n" in raw:
        raise ShinuConfigError("token must not contain carriage returns or newlines")
    return raw


def encode_segment(value: str) -> str:
    """Percent-encode a single URL path segment per RFC 3986."""
    return quote(value, safe="")


def validate_guest_path(path: str) -> None:
    """Ensure a guest filesystem path is absolute."""
    if not path.startswith("/"):
        raise ShinuConfigError(f"guest path must be absolute: {path!r}")


def parse_ndjson_event(line: str) -> ExecEvent | None:
    """Parse a single NDJSON line from POST /v1/spaces/{name}/exec."""
    stripped = line.strip()
    if not stripped:
        return None
    try:
        payload: Any = json.loads(stripped)
    except ValueError as exc:
        raise ShinuStreamError(f"malformed NDJSON line from exec stream: {exc}") from exc

    if not isinstance(payload, dict):
        raise ShinuStreamError("expected JSON object in exec NDJSON stream")

    if "exit" in payload:
        exit_val = payload["exit"]
        if isinstance(exit_val, bool) or not isinstance(exit_val, int):
            raise ShinuStreamError(f"invalid exit code in exec stream: {exit_val!r}")
        return ExecExitEvent(exit_code=exit_val)

    stream = payload.get("stream")
    data = payload.get("data")
    if stream == "stdout" and isinstance(data, str):
        return ExecStdoutEvent(data=data)
    if stream == "stderr" and isinstance(data, str):
        return ExecStderrEvent(data=data)

    raise ShinuStreamError(f"unrecognized event in exec NDJSON stream: {payload!r}")


def parse_images_response(payload: Any) -> list[ImageInfo]:
    """Parse GET /v1/images response (array from shinud or wrapped object)."""
    if isinstance(payload, list):
        return [ImageInfo.from_dict(item) for item in payload]
    if isinstance(payload, dict) and isinstance(payload.get("images"), list):
        return [ImageInfo.from_dict(item) for item in payload["images"]]
    raise ShinuStreamError(f"unexpected images response shape: {type(payload).__name__}")


def prepare_upload_payload(
    data: bytes | bytearray | memoryview | BinaryIO | Iterable[bytes],
    content_length: int | None,
) -> tuple[bytes | Iterable[bytes], int]:
    """Prepare a raw binary upload payload and validate Content-Length <= 256 MiB."""
    if isinstance(data, (bytes, bytearray, memoryview)):
        raw = bytes(data)
        length = len(raw)
        if content_length is not None and content_length != length:
            raise ShinuConfigError(
                f"content_length ({content_length}) does not match data length ({length})"
            )
        _validate_upload_length(length)
        return raw, length

    if hasattr(data, "read"):
        stream_obj: Any = data
        inferred_length = content_length
        if inferred_length is None:
            inferred_length = _infer_stream_length(stream_obj)
        if inferred_length is not None:
            _validate_upload_length(inferred_length)
            return _iter_binary_io(stream_obj), inferred_length
        collected = stream_obj.read()
        if not isinstance(collected, (bytes, bytearray, memoryview)):
            raise ShinuConfigError("push stream must yield bytes")
        raw = bytes(collected)
        _validate_upload_length(len(raw))
        return raw, len(raw)

    if content_length is not None:
        _validate_upload_length(content_length)
        return data, content_length

    chunks: list[bytes] = []
    total = 0
    for chunk in data:
        total += len(chunk)
        _validate_upload_length(total)
        chunks.append(chunk)
    return b"".join(chunks), total


def _infer_stream_length(stream: Any) -> int | None:
    try:
        pos = stream.tell()
        stream.seek(0, os.SEEK_END)
        end = stream.tell()
        stream.seek(pos, os.SEEK_SET)
        return int(end - pos)
    except (AttributeError, OSError, ValueError):
        return None


def _iter_binary_io(stream: Any, chunk_size: int = 65536) -> Iterable[bytes]:
    while True:
        chunk = stream.read(chunk_size)
        if not chunk:
            break
        yield bytes(chunk)


def _validate_upload_length(length: int) -> None:
    if length < 0:
        raise ShinuConfigError("upload content_length must be non-negative")
    if length > MAX_UPLOAD_BYTES:
        raise ShinuConfigError(
            f"upload payload ({length} bytes) exceeds maximum of {MAX_UPLOAD_BYTES} bytes (256 MiB)"
        )


def serialize_readiness(readiness: ReadySpec | dict[str, Any] | None) -> dict[str, Any] | None:
    if readiness is None:
        return None
    if isinstance(readiness, ReadySpec):
        return readiness.to_dict()
    return dict(readiness)


def build_create_space_body(
    name: str,
    *,
    image: str | None = None,
    vcpus: int | None = None,
    mem_mib: int | None = None,
    disk_mib: int | None = None,
    network: str | None = None,
    ttl_seconds: int | None = None,
    readiness: ReadySpec | dict[str, Any] | None = None,
) -> dict[str, Any]:
    body: dict[str, Any] = {"name": name}
    if image is not None:
        body["image"] = image
    if vcpus is not None:
        body["vcpus"] = vcpus
    if mem_mib is not None:
        body["mem_mib"] = mem_mib
    if disk_mib is not None:
        body["disk_mib"] = disk_mib
    if network is not None:
        body["network"] = network
    if ttl_seconds is not None:
        body["ttl_seconds"] = ttl_seconds
    serialized_readiness = serialize_readiness(readiness)
    if serialized_readiness is not None:
        body["readiness"] = serialized_readiness
    return body


def build_resize_space_body(
    *,
    vcpus: int | _UnsetType | None = UNSET,
    mem_mib: int | _UnsetType | None = UNSET,
    disk_mib: int | _UnsetType | None = UNSET,
    readiness: ReadySpec | dict[str, Any] | _UnsetType | None = UNSET,
) -> dict[str, Any]:
    body: dict[str, Any] = {}
    if not isinstance(vcpus, _UnsetType):
        body["vcpus"] = vcpus
    if not isinstance(mem_mib, _UnsetType):
        body["mem_mib"] = mem_mib
    if not isinstance(disk_mib, _UnsetType):
        body["disk_mib"] = disk_mib
    if not isinstance(readiness, _UnsetType):
        body["readiness"] = serialize_readiness(readiness)
    return body


def build_exec_body(
    cmd: list[str],
    *,
    stdin: str | None = None,
    session: str | None = None,
) -> dict[str, Any]:
    if not cmd:
        raise ShinuConfigError("cmd must not be empty")
    body: dict[str, Any] = {"cmd": list(cmd)}
    if stdin is not None:
        body["stdin"] = stdin
    if session is not None:
        body["session"] = session
    return body


def build_fork_body(
    name: str,
    *,
    ttl_seconds: int | None = None,
    write_cap_mib: int | None = None,
    readiness: ReadySpec | dict[str, Any] | None = None,
) -> dict[str, Any]:
    body: dict[str, Any] = {"name": name}
    if ttl_seconds is not None:
        body["ttl_seconds"] = ttl_seconds
    if write_cap_mib is not None:
        body["write_cap_mib"] = write_cap_mib
    serialized_readiness = serialize_readiness(readiness)
    if serialized_readiness is not None:
        body["readiness"] = serialized_readiness
    return body


def build_project_limits_body(
    *,
    max_spaces: int | _UnsetType | None = UNSET,
    max_disk_mib: int | _UnsetType | None = UNSET,
    max_running: int | _UnsetType | None = UNSET,
    api_per_min: int | _UnsetType | None = UNSET,
) -> dict[str, Any]:
    body: dict[str, Any] = {}
    if not isinstance(max_spaces, _UnsetType):
        body["max_spaces"] = max_spaces
    if not isinstance(max_disk_mib, _UnsetType):
        body["max_disk_mib"] = max_disk_mib
    if not isinstance(max_running, _UnsetType):
        body["max_running"] = max_running
    if not isinstance(api_per_min, _UnsetType):
        body["api_per_min"] = api_per_min
    return body
