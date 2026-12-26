// Copy the local ottiri-protocol testdata/ring/ into test/vectors/ring/.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, readdirSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const relay = join(dirname(fileURLToPath(import.meta.url)), "..");
const meta = JSON.parse(
  execFileSync("cargo", ["metadata", "--format-version", "1", "--manifest-path", join(relay, "contract/Cargo.toml")], {
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  }),
);
const pkg = meta.packages.find((p) => p.name === "ottiri-protocol");
if (!pkg) throw new Error("ottiri-protocol is not a dependency of contract/");
const from = join(dirname(pkg.manifest_path), "testdata/ring");
const to = join(relay, "test/vectors/ring");
rmSync(to, { recursive: true, force: true });
mkdirSync(to, { recursive: true });
for (const f of readdirSync(from)) copyFileSync(join(from, f), join(to, f));
console.log(`copied ${readdirSync(to).length} files from ${from}`);
