"""Contract tests for the asynchronous AsyncShinuClient."""

from __future__ import annotations

from collections.abc import AsyncIterator

import pytest
from conftest import VALID_TOKEN, MockShinuState

from shinu import (
    AsyncShinuClient,
    ExecExitEvent,
    ExecStdoutEvent,
    NotFoundError,
    RateLimitError,
    ShinuStreamError,
)


async def test_async_end_to_end_workflow(mock_shinu: tuple[str, MockShinuState]) -> None:
    endpoint, state = mock_shinu
    payload = bytes(range(256)) * 64

    async with AsyncShinuClient(endpoint=endpoint, token=VALID_TOKEN) as client:
        space = await client.create_space("async-demo", image="ubuntu", ttl_seconds=600)
        assert space.name == "async-demo"

        async def chunks() -> AsyncIterator[bytes]:
            yield payload[:4096]
            yield payload[4096:]

        push_res = await client.push(
            "async-demo", "/tmp/data.bin", chunks(), content_length=len(payload)
        )
        assert push_res.bytes == len(payload)

        pulled = await client.pull("async-demo", "/tmp/data.bin")
        assert pulled == payload

        events = [
            ev
            async for ev in client.exec_stream(
                "async-demo", ["echo", "async"], stdin="in", session="s-async"
            )
        ]
        assert isinstance(events[0], ExecStdoutEvent)
        assert "session=s-async" in events[0].data
        assert events[-1] == ExecExitEvent(exit_code=0)

        exec_res = await client.exec("async-demo", ["id"])
        assert exec_res.exit_code == 0
        assert "id" in exec_res.stdout

        ckpt = await client.commit("async-demo", note="async-snap", hot=True)
        tpl = await client.create_template("async-tpl", ckpt.id)
        assert tpl.checkpoint == ckpt.id

        forked = await client.fork_template("async-tpl", "async-fork")
        assert forked.head == ckpt.id

        job = await client.submit_job("async-demo", ["sleep", "1"])
        logs = await client.get_job_logs(job.id)
        assert logs.data == "started\ndone\n"

        # Error mapping on async client
        with pytest.raises(NotFoundError):
            await client.pull("async-demo", "/tmp/missing")

        state.exec_mode = "malformed"
        with pytest.raises(ShinuStreamError):
            _ = [ev async for ev in client.exec_stream("async-demo", ["bad"])]

        state.exec_mode = "error_429"
        with pytest.raises(RateLimitError):
            await client.exec("async-demo", ["throttled"])
