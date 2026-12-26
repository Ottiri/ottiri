// Optional self-hosted Relay template check (no credentials or deployment).
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, existsSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const failures = [];
const check = (ok, msg) => {
  if (!ok) failures.push(msg);
};

// JSONC: strip comments and trailing commas, outside strings.
function jsonc(text) {
  let out = "";
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') {
      let j = i + 1;
      while (text[j] !== '"') j += text[j] === "\\" ? 2 : 1;
      out += text.slice(i, j + 1);
      i = j;
    } else if (c === "/" && text[i + 1] === "/") {
      while (i < text.length && text[i] !== "\n") i++;
      out += "\n";
    } else if (c === "/" && text[i + 1] === "*") {
      i = text.indexOf("*/", i) + 1;
    } else out += c;
  }
  return JSON.parse(out.replace(/,(\s*[}\]])/g, "$1"));
}

// config.ts is TypeScript: bundle it with esbuild (a dependency of wrangler) and import that.
const cfgDir = mkdtempSync(join(tmpdir(), "relay-config-"));
execFileSync("npx", ["esbuild", "src/config.ts", "--bundle", "--format=esm", "--platform=node", `--outfile=${join(cfgDir, "config.mjs")}`, "--log-level=error"], { cwd: root });
const { parseConfig } = await import(pathToFileURL(join(cfgDir, "config.mjs")).href);
rmSync(cfgDir, { recursive: true, force: true });

async function validate(file, { build = true } = {}) {
  const fails = [];
  const ck = (ok, msg) => {
    if (!ok) fails.push(`${file}: ${msg}`);
  };
  const cfg = jsonc(readFileSync(join(root, file), "utf8"));
  // The Durable Objects: each binding, and a SQLite migration that creates its class.
  const migrations = cfg.migrations ?? [];
  for (const [name, cls] of [["RINGS", "Ring"], ["PAIRS", "PairSlot"], ["PAIR_LIMITS", "PairLimits"]]) {
    const bind = (cfg.durable_objects?.bindings ?? []).find((b) => b.name === name);
    ck(bind?.class_name === cls, `Durable Object binding ${name} -> ${cls} is missing`);
    ck(
      migrations.filter((m) => (m.new_sqlite_classes ?? []).includes(cls)).length === 1,
      `no single migration with ${cls} in new_sqlite_classes`,
    );
  }
  const tags = migrations.map((m) => m.tag);
  ck(tags[0] === "v1" && new Set(tags).size === tags.length, `migration tags must start at v1 and be unique, got ${tags}`);
  ck(
    migrations.every((m) => Object.keys(m).every((k) => k === "tag" || k === "new_sqlite_classes")),
    "migrations may only add SQLite classes (never delete, rename or transfer one)",
  );
  ck(existsSync(join(root, cfg.main ?? "")), `main ${cfg.main} does not exist`);
  ck(!("secrets" in cfg), "must not declare secrets");
  const vars = cfg.vars ?? {};
  for (const [k, v] of Object.entries(vars)) ck(typeof v === "string", `var ${k} must be a string`);
  // Self-hosting uses the Worker's own origin: RELAY_ORIGIN absent or empty.
  ck(!vars.RELAY_ORIGIN, "RELAY_ORIGIN must be absent or empty so the Worker uses its deployed origin");
  ck(
    Object.keys(vars).every((k) => k === "RELAY_ORIGIN" || k === "PUSH_GATEWAY_URL"),
    `the self-hosted template may only set RELAY_ORIGIN and PUSH_GATEWAY_URL, found ${Object.keys(vars)}`,
  );
  // Pushes are opt-in: the template names the variable but leaves it empty (no push cap).
  ck("PUSH_GATEWAY_URL" in vars && !vars.PUSH_GATEWAY_URL, "PUSH_GATEWAY_URL must be present and empty");
  try {
    await parseConfig(vars);
  } catch (e) {
    fails.push(`${file}: variables rejected by the Relay: ${e.message}`);
  }
  if (build) {
    const out = mkdtempSync(join(tmpdir(), "relay-deploy-"));
    try {
      execFileSync("npx", ["wrangler", "deploy", "--dry-run", "--outdir", out, "-c", file], {
        cwd: root,
        stdio: ["ignore", "pipe", "pipe"],
        env: { ...process.env, CLOUDFLARE_API_TOKEN: "", CLOUDFLARE_ACCOUNT_ID: "", WRANGLER_SEND_METRICS: "false" },
      });
      ck(existsSync(join(out, "index.js")), "dry run produced no index.js");
    } catch (e) {
      fails.push(`${file}: wrangler deploy --dry-run failed:\n${e.stderr || e.message}`);
    } finally {
      rmSync(out, { recursive: true, force: true });
    }
  }
  return fails;
}

failures.push(...(await validate("wrangler.jsonc")));

// Self-test: a template with an invalid RELAY_ORIGIN must fail.
{
  const bad = "wrangler.selftest.jsonc";
  const src = readFileSync(join(root, "wrangler.jsonc"), "utf8");
  writeFileSync(join(root, bad), src.replace('"RELAY_ORIGIN": ""', '"RELAY_ORIGIN": "not-a-url"'));
  try {
    const f = await validate(bad, { build: false });
    check(f.some((m) => m.includes("RELAY_ORIGIN")), "self-test: RELAY_ORIGIN not-a-url was not rejected");
  } finally {
    rmSync(join(root, bad), { force: true });
  }
}

// Self-test: a plain-http PUSH_GATEWAY_URL to a public host must fail.
{
  const bad = "wrangler.selftest.jsonc";
  const src = readFileSync(join(root, "wrangler.jsonc"), "utf8");
  writeFileSync(join(root, bad), src.replace('"PUSH_GATEWAY_URL": ""', '"PUSH_GATEWAY_URL": "http://push.example.com"'));
  try {
    const f = await validate(bad, { build: false });
    check(f.some((m) => m.includes("PUSH_GATEWAY_URL")), "self-test: PUSH_GATEWAY_URL http://push.example.com was not rejected");
  } finally {
    rmSync(join(root, bad), { force: true });
  }
}

if (failures.length) {
  console.error(failures.map((f) => `FAIL ${f}`).join("\n"));
  process.exit(1);
}
console.log("self-hosted template ok");
