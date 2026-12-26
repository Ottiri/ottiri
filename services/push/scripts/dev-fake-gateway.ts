// A Push Gateway for the emulator check, with every store and provider faked (no real Apple or Google
// call, no credentials): the test harness's memory target on a fixed port, on the real clock.
//
// A Play purchase token "fake-<push|hosted>-<minutes>-<rand>" (what the app's fake billing returns)
// becomes an active, unacknowledged subscription of that tier, expiring <minutes> after the gateway first
// sees it. The gateway acknowledges it like a real one, against the fake Play API.
//
// Run: node --experimental-transform-types scripts/dev-fake-gateway.ts --port 47830   (npm run dev:fake)
// It prints GATEWAY_URL and GATEWAY_KEY (the app's EXPO_PUBLIC_GATEWAY_KEYS, the harness's --hosted-keys).
// Never deploy it: its keys are generated per run and its stores accept anything matching the pattern.

import { fakePlayFallback } from "../test/fakes/server.ts";
import { HOSTED_PRODUCT, PUSH_PRODUCT, startHarness } from "../test/harness.ts";

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

const port = Number(arg("--port") ?? "47830");
if (!Number.isInteger(port) || port <= 0 || port > 65535) throw new Error("--port must be a TCP port");

const h = await startHarness({ target: "memory", port, env: { QUOTA_PER_REF_DAY: "1000", ATTEMPTS_PER_REF_DAY: "3000" } });
h.fakes.playFallback = fakePlayFallback({ push: PUSH_PRODUCT, hosted: HOSTED_PRODUCT });
// The memory store has no timer of its own: this is its acknowledgement scheduler.
const scheduler = setInterval(() => void h.tickAcks(Date.now(), Date.now).catch(() => {}), 5000);
const x = (JSON.parse(h.env.ENTITLEMENT_SIGNING_JWK!) as { x: string }).x;

console.log(`GATEWAY_URL=${h.url}`);
console.log(`GATEWAY_KEY=${x}`);
console.log(`products: ${PUSH_PRODUCT} (push), ${HOSTED_PRODUCT} (hosted); Play tokens fake-<push|hosted>-<minutes>-<rand>`);
console.log("ready; Ctrl+C stops it");

let stopping = false;
const stop = async () => {
  if (stopping) return;
  stopping = true;
  clearInterval(scheduler);
  await h.stop();
  process.exit(0);
};
process.on("SIGINT", () => void stop());
process.on("SIGTERM", () => void stop());
