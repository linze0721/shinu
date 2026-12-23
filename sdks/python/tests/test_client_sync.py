"""Contract tests for the synchronous ShinuClient."""

from __future__ import annotations

import io
from typing import Any

import httpx
import pytest
from conftest import VALID_TOKEN, MockShinuState

from shinu import (
    DEFAULT_ENDPOINT,
    MAX_UPLOAD_BYTES,
    AuthenticationError,
    BadRequestError,
    ExecExitEvent,
    ExecStderrEvent,
    ExecStdoutEvent,
    MethodNotAllowedError,
    NotFoundError,
    RateLimitError,
    ReadySpec,
    ServerError,
    ShinuClient,
    ShinuConfigError,
    ShinuStreamError,
)


def test_env_configuration_and_overrides(
    monkeypatch: pytest.MonkeyPatch, mock_shinu: tuple[str, MockShinuState]
) -> None:
    endpoint, _ = mock_shinu
    monkeypatch.setenv("SHINU_ENDPOINT", endpoint)
    monkeypatch.setenv("SHINU_TOKEN", VALID_TOKEN)

    with ShinuClient() as client:
        assert client.endpoint == endpoint
        images = client.list_images()
        assert [img.image for img in images] == ["void", "ubuntu", "arch", "rocky"]

    monkeypatch.delenv("SHINU_ENDPOINT", raising=False)
    with ShinuClient(token=VALID_TOKEN) as default_client:
        assert default_client.endpoint == DEFAULT_ENDPOINT


def test_https_endpoint_supported_and_invalid_config_rejected() -> None:
    def handler(request: httpx.Request) -> httpx.Response:
        assert request.url.scheme == "https"
        assert request.url.path == "/prefix/v1/images"
        assert request.headers["Authorization"] == f"Bearer {VALID_TOKEN}"
        return httpx.Response(200, json=[{"image": "void", "built": True}])

    transport = httpx.MockTransport(handler)
    with (
        httpx.Client(transport=transport) as raw_client,
        ShinuClient(
            endpoint="https://shinu.example.com/prefix/",
            token=VALID_TOKEN,
            http_client=raw_client,
        ) as client,
    ):
        images = client.list_images()
        assert len(images) == 1
        assert images[0].image == "void"

    with pytest.raises(ShinuConfigError):
        ShinuClient(endpoint="ftp://127.0.0.1:7878", token=VALID_TOKEN)

    with pytest.raises(ShinuConfigError):
        ShinuClient(endpoint="", token=VALID_TOKEN)

    with pytest.raises(ShinuConfigError):
        ShinuClient(endpoint="http://127.0.0.1:7878", token="")

    with pytest.raises(ShinuConfigError):
        ShinuClient(endpoint="http://127.0.0.1:7878", token="bad\ntoken")


def test_space_lifecycle_and_versioning(mock_shinu: tuple[str, MockShinuState]) -> None:
    endpoint, state = mock_shinu
    with ShinuClient(endpoint=endpoint, token=VALID_TOKEN) as client:
        space = client.create_space(
            "web",
            image="ubuntu",
            vcpus=4,
            mem_mib=2048,
            disk_mib=4096,
            network="backend",
            ttl_seconds=3600,
            readiness=ReadySpec(command=["/usr/bin/true"], timeout_seconds=30),
        )
        assert space.name == "web"
        assert space.image == "ubuntu"
        assert space.vcpus == 4
        assert space.expires_at is not None
        assert space.readiness == ReadySpec(command=["/usr/bin/true"], timeout_seconds=30)

        listing = client.list_spaces()
        assert len(listing.spaces) == 1
        assert listing.spaces[0].name == "web"

        resized = client.resize_space("web", vcpus=2, mem_mib=None)
        assert resized.vcpus == 2
        assert resized.mem_mib is None
        patch_req = state.requests[-1]
        assert patch_req["body"] == {"vcpus": 2, "mem_mib": None}

        leased = client.set_lease("web", None)
        assert leased.expires_at is None
        leased2 = client.set_lease("web", 7200)
        assert leased2.expires_at is not None

        started = client.start_space("web")
        assert started.booted is True

        stopped = client.stop_space("web")
        assert stopped.stopped == "web"
        assert stopped.was_running is True

        compacted = client.compact_space("web")
        assert compacted.trimmed_bytes == 524288

        ckpt = client.commit("web", note="initial", hot=True, snapshot="full")
        assert ckpt.note == "initial"
        assert ckpt.snapshot == "full"
        assert ckpt.consistency == "application"

        log = client.log("web")
        assert len(log) == 1
        assert log[0].id == ckpt.id

        reflog = client.reflog("web")
        assert len(reflog) == 1

        diff = client.diff("web", from_commit=ckpt.id, all=True, limit=50)
        assert diff.total == 2
        assert diff.entries[0].status == "+"
        assert diff.limit == 50

        checked = client.checkout("web", ckpt.id)
        assert checked.head == ckpt.id
        assert checked.auto_commit

        forked = client.fork(ckpt.id, "web-fork", ttl_seconds=600, write_cap_mib=512)
        assert forked.name == "web-fork"
        assert forked.parent == ckpt.id
        assert forked.write_cap_mib == 512

        deleted_ckpt = client.delete_commit(ckpt.id, detach=True)
        assert deleted_ckpt.removed == ckpt.id
        assert deleted_ckpt.detached == ["child-1"]

        deleted_space = client.delete_space("web-fork")
        assert deleted_space.removed == "web-fork"


def test_templates_jobs_usage_limits_and_gc(mock_shinu: tuple[str, MockShinuState]) -> None:
    endpoint, _ = mock_shinu
    with ShinuClient(endpoint=endpoint, token=VALID_TOKEN) as client:
        client.create_space("app")
        ckpt = client.commit("app", note="base")

        tpl = client.create_template("baseline", ckpt.id)
        assert tpl.name == "baseline"
        assert tpl.checkpoint == ckpt.id

        templates = client.list_templates()
        assert len(templates) == 1

        from_tpl = client.fork_template("baseline", "app-copy", ttl_seconds=900)
        assert from_tpl.head == ckpt.id

        rm_tpl = client.delete_template("baseline")
        assert rm_tpl.removed == "baseline"
        assert rm_tpl.checkpoint == ckpt.id

        job = client.submit_job("app", ["sh", "-c", "echo hi"], stdin="payload")
        assert job.state == "running"

        jobs = client.list_jobs()
        assert len(jobs.jobs) == 1
        assert jobs.truncated is False

        fetched = client.get_job(job.id)
        assert fetched.id == job.id

        logs = client.get_job_logs(job.id)
        assert logs.data == "started\ndone\n"
        assert logs.log_truncated is False

        canceled = client.cancel_job(job.id)
        assert canceled.state == "canceling"

        usage = client.usage(from_ts=100, to_ts=200)
        assert usage.project == "demo"
        assert usage.api_calls == 42

        lim = client.limits()
        assert lim.max_spaces == 5
        assert lim.used.disk_mib == 2048

        proj_lim = client.set_project_limits("demo", max_spaces=12, api_per_min=300)
        assert proj_lim.max_spaces == 12
        assert proj_lim.api_per_min == 300

        fetched_lim = client.get_project_limits("demo")
        assert fetched_lim.max_spaces == 12

        cleared = client.clear_project_limits("demo")
        assert cleared.cleared is True

        gc_res = client.gc(free_below=10_000_000, dry_run=True)
        assert gc_res.dry_run is True
        assert len(gc_res.deleted) == 1


def test_exec_streaming_stdin_session_and_malformed_ndjson(
    mock_shinu: tuple[str, MockShinuState],
) -> None:
    endpoint, state = mock_shinu
    with ShinuClient(endpoint=endpoint, token=VALID_TOKEN) as client:
        client.create_space("runner")

        events = list(
            client.exec_stream("runner", ["echo", "hi"], stdin="abc", session="s1")
        )
        assert isinstance(events[0], ExecStdoutEvent)
        assert "stdin=abc" in events[0].data
        assert "session=s1" in events[0].data
        assert isinstance(events[1], ExecStderrEvent)
        assert events[1].data == "warn: sample\n"
        assert isinstance(events[2], ExecStdoutEvent)
        assert events[2].data == "done\n"
        assert events[3] == ExecExitEvent(exit_code=0)

        collected = client.exec("runner", ["uname", "-a"])
        assert "uname -a" in collected.stdout
        assert collected.stderr == "warn: sample\n"
        assert collected.exit_code == 0

        state.exec_mode = "malformed"
        with pytest.raises(ShinuStreamError, match="malformed NDJSON"):
            list(client.exec_stream("runner", ["echo", "bad"]))

        state.exec_mode = "missing_exit"
        with pytest.raises(ShinuStreamError, match="terminal exit"):
            list(client.exec_stream("runner", ["echo", "eof"]))

        state.exec_mode = "bad_exit"
        with pytest.raises(ShinuStreamError, match="invalid exit code"):
            list(client.exec_stream("runner", ["echo", "bad-exit"]))

        state.exec_mode = "error_429"
        with pytest.raises(RateLimitError) as exc_info:
            list(client.exec_stream("runner", ["echo", "rate-limited"]))
        assert exc_info.value.status_code == 429
        assert "quota" in exc_info.value.message


def test_binary_push_and_pull_fidelity_and_errors(
    mock_shinu: tuple[str, MockShinuState],
) -> None:
    endpoint, _ = mock_shinu
    raw_binary = bytes(range(256)) * 1024  # 256 KiB containing NULs and non-UTF-8 bytes

    with ShinuClient(endpoint=endpoint, token=VALID_TOKEN) as client:
        client.create_space("files")

        res = client.push("files", "/tmp/blob.bin", raw_binary)
        assert res.path == "/tmp/blob.bin"
        assert res.bytes == len(raw_binary)

        pulled = client.pull("files", "/tmp/blob.bin")
        assert pulled == raw_binary

        streamed = b"".join(client.pull_stream("files", "/tmp/blob.bin", chunk_size=4096))
        assert streamed == raw_binary

        # Streaming upload from BinaryIO
        bio = io.BytesIO(raw_binary[:4096])
        res2 = client.push("files", "/tmp/stream.bin", bio)
        assert res2.bytes == 4096
        assert client.pull("files", "/tmp/stream.bin") == raw_binary[:4096]

        # Non-200 errors on push and pull
        with pytest.raises(BadRequestError) as push_err:
            client.push("files", "/etc/forbidden_dir", b"data")
        assert push_err.value.status_code == 400

        with pytest.raises(NotFoundError) as pull_err:
            client.pull("files", "/tmp/does-not-exist")
        assert pull_err.value.status_code == 404

        # Client-side validation for relative paths and >256 MiB uploads
        with pytest.raises(ShinuConfigError):
            client.push("files", "relative/path", b"data")

        with pytest.raises(ShinuConfigError):
            client.push("files", "/tmp/huge", iter([b"x"]), content_length=MAX_UPLOAD_BYTES + 1)


@pytest.mark.parametrize(
    ("status_code", "expected_exc"),
    [
        (400, BadRequestError),
        (401, AuthenticationError),
        (404, NotFoundError),
        (405, MethodNotAllowedError),
        (429, RateLimitError),
        (500, ServerError),
    ],
)
def test_error_status_hierarchy(
    mock_shinu: tuple[str, MockShinuState],
    status_code: int,
    expected_exc: type[Any],
) -> None:
    endpoint, state = mock_shinu
    state.force_status = status_code
    state.force_error_message = f"simulated {status_code}"

    with ShinuClient(endpoint=endpoint, token=VALID_TOKEN) as client:
        with pytest.raises(expected_exc) as exc_info:
            client.list_spaces()
        assert exc_info.value.status_code == status_code
        assert exc_info.value.message == f"simulated {status_code}"
