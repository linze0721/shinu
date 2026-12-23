import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const esmDir = join(process.cwd(), "dist", "esm");
const cjsDir = join(process.cwd(), "dist", "cjs");

mkdirSync(esmDir, { recursive: true });
mkdirSync(cjsDir, { recursive: true });

writeFileSync(join(esmDir, "package.json"), JSON.stringify({ type: "module" }, null, 2) + "\n");
writeFileSync(join(cjsDir, "package.json"), JSON.stringify({ type: "commonjs" }, null, 2) + "\n");
