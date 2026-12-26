// Prints a fresh owner code and its hash (npm run owner-code). Nothing is written to disk and nothing
// is sent anywhere. OWNER_CODE_HASH goes into the gateway's configuration. The code itself goes to the
// owner only, who keeps it: whoever enters it in a Desktop makes that Ring the owner Ring (ACCESS.md).
//
// Run: node --experimental-strip-types scripts/generate-owner-code.ts

import { codeHash, displayCode, randomCode } from "../core/access.ts";

const code = randomCode();
console.log(
  [
    "# For the owner only. Keep it: it is also the recovery after a lost Ring.",
    `OWNER_CODE=${displayCode(code)}`,
    "",
    "# Push Gateway secret or var (it does not reveal the code):",
    `OWNER_CODE_HASH=${codeHash(code)}`,
  ].join("\n"),
);
