# Shinu TypeScript SDK

Official zero-dependency TypeScript SDK for [Shinu](https://github.com/linze0721/shinu) Firecracker microVM sandboxes (Node.js 18+).

## Installation

```sh
npm install ./sdks/typescript
```

## Quickstart

Set `SHINU_ENDPOINT` (defaults to `http://127.0.0.1:7878`; supports both `http://` and `https://`) and `SHINU_TOKEN`, or pass them directly to `new ShinuClient({ endpoint, token })`:

```ts
import { ShinuClient } from "@shinu/sdk";

const client = new ShinuClient();
await client.createSpace("demo", { image: "ubuntu", ttl_seconds: 1800 });
await client.push("demo", "/tmp/hello.sh", new TextEncoder().encode("#!/bin/sh\necho hello\n"));

for await (const event of client.execStream("demo", ["sh", "/tmp/hello.sh"])) {
  if (event.type === "stdout") process.stdout.write(event.data);
}

const ckpt = await client.commit("demo", { note: "after script", hot: true });
console.log("Checkpoint:", ckpt.id);
```

## Development

```sh
cd sdks/typescript
npm install
npm run typecheck
npm run build
npm test
```
