# Shinu Python SDK

Official synchronous and asynchronous Python SDK for [Shinu](https://github.com/linze0721/shinu) Firecracker microVM sandboxes.

## Installation

```sh
pip install ./sdks/python
```

## Quickstart

Set `SHINU_ENDPOINT` (defaults to `http://127.0.0.1:7878`; supports both `http://` and `https://`) and `SHINU_TOKEN`, or pass them directly to the client constructor:

```python
from shinu import ExecStdoutEvent, ShinuClient

with ShinuClient() as client:
    client.create_space("demo", image="ubuntu", ttl_seconds=1800)
    client.push("demo", "/tmp/hello.sh", b"#!/bin/sh\necho hello from shinu\n")
    for event in client.exec_stream("demo", ["sh", "/tmp/hello.sh"]):
        if isinstance(event, ExecStdoutEvent):
            print(event.data, end="")
    ckpt = client.commit("demo", note="after script", hot=True)
    print(f"Checkpoint: {ckpt.id}")
```

### Async Usage

```python
import asyncio
from shinu import AsyncShinuClient

async def main() -> None:
    async with AsyncShinuClient() as client:
        result = await client.exec("demo", ["uname", "-a"])
        print(result.stdout, result.exit_code)

asyncio.run(main())
```

## Development

```sh
cd sdks/python
pip install -e ".[dev]"
ruff check src tests
mypy src
pytest
python -m build --wheel
```
