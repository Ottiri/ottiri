import { expect, test } from "vitest";
import { candidateFits, storageFits } from "../../src/proposal.ts";
import { consentWindow, MAX_CLOCK_SKEW_SECS } from "../../src/membership.ts";
import { MAX_CANDIDATE_BYTES, MAX_STAGE_BYTES, MAX_STAGE_CHUNKS } from "../../src/wire.ts";
test("proposal candidate reserves legal 64KiB completed token and permits final version4096 at exactly16MiB", () => {
    expect(candidateFits(MAX_CANDIDATE_BYTES - 65536, 65536, 4095)).toBe(true);
    expect(candidateFits(MAX_CANDIDATE_BYTES - 65536 + 1, 65536, 4095)).toBe(false);
    expect(candidateFits(0, 65537, 1)).toBe(false);
    expect(candidateFits(0, 65536, 4096)).toBe(false);
});
test("proposal additional physical storage, chunks and64 grant ceiling admit exact boundary not one-over", () => {
    const limits = { stored: MAX_STAGE_BYTES, chunks: MAX_STAGE_CHUNKS };
    expect(storageFits([], MAX_STAGE_BYTES, limits)).toBe(true);
    expect(storageFits([], MAX_STAGE_BYTES + 1, limits)).toBe(false);
    expect(storageFits([{ stored: 1 }], MAX_STAGE_BYTES - 1, limits)).toBe(true);
    expect(storageFits([{ stored: 1 }], MAX_STAGE_BYTES, limits)).toBe(false);
    expect(storageFits(Array.from({ length: 63 }, () => ({ stored: 1 })), 1, limits)).toBe(true);
    expect(storageFits(Array.from({ length: 64 }, () => ({ stored: 1 })), 1, limits)).toBe(false);
    expect(storageFits([], 1, { stored: MAX_STAGE_BYTES, chunks: 1 })).toBe(false);
    expect(storageFits([], 1, { stored: MAX_STAGE_BYTES, chunks: 2 })).toBe(true);
});
test("consent window allows the protocol's 300 s clock skew either way, as Rust membership::consent_window", () => {
    expect(MAX_CLOCK_SKEW_SECS).toBe(300);
    const issued = 10_000;
    expect(consentWindow(issued, issued + 600)).toBe(true);
    expect(consentWindow(issued, issued + 1)).toBe(true);
    expect(consentWindow(issued, issued + 630)).toBe(true); // joiner 30 s ahead
    expect(consentWindow(issued, issued - 30)).toBe(true); // approver 30 s ahead near the expiry
    expect(consentWindow(issued, issued + 900)).toBe(true);
    expect(consentWindow(issued, issued + 901)).toBe(false);
    expect(consentWindow(issued, issued - 300)).toBe(true);
    expect(consentWindow(issued, issued - 301)).toBe(false);
});
