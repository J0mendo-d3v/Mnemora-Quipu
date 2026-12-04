// Panel failure wording (post-v1 dogfood polish): a `/quipu` data fetch that
// runs out of its client budget is NOT a missing daemon. The daemon client
// reports it as `{ ok: false, offline: false, timeout: true }`, so the panel
// must show the timeout sentence — never the offline banner — and the tracked
// health must stay exactly where it was (daemon.js timeout contract).

import test from "node:test";
import assert from "node:assert/strict";

import { HEALTH, createDaemonClient } from "../src/daemon.js";
import { createPanel } from "../src/panel.js";
import { createFakeKeybindings, createFakeTheme, createFakeTui, jsonResponse, sleep } from "./host.mjs";

const TIMEOUT_MS = 40;

/** A daemon that never answers: only the client's own budget ends the call. */
function hangingFetch() {
  return (_url, init = {}) =>
    new Promise((_resolve, reject) => {
      const signal = init.signal;
      if (!signal) return; // the client always passes one; keep the promise pending otherwise
      if (signal.aborted) {
        reject(signal.reason);
        return;
      }
      signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    });
}

test("(P1) a timed-out panel fetch shows the timeout sentence, not the offline one, and health stays untouched", async () => {
  const client = createDaemonClient({ timeoutMs: TIMEOUT_MS, fetchImpl: hangingFetch() });
  assert.equal(client.health().state, HEALTH.unknown, "no probe has resolved yet");

  const component = createPanel({ client })(createFakeTui(), createFakeTheme(), createFakeKeybindings(), () => {});

  // The exact wording the daemon client commits to (src/daemon.js).
  const expected = `timeout after ${TIMEOUT_MS}ms — daemon may still be working; check /quipu doctor or quipu_brief`;
  let lines = component.render(200);
  for (let attempt = 0; attempt < 100 && !lines.includes(expected); attempt += 1) {
    await sleep(2);
    lines = component.render(200);
  }

  const text = lines.join("\n");
  assert.ok(lines.includes(expected), `the timeout sentence is rendered verbatim: ${text}`);
  assert.ok(!lines.some((line) => line.trimStart().startsWith("offline")), `no offline banner: ${text}`);
  assert.ok(!text.includes("loading…"), `the load finished: ${text}`);
  assert.equal(client.health().state, HEALTH.unknown, "a timeout proves nothing about the daemon");
});

// A non-2xx answer is the daemon talking: the body message is the failure, so
// the banner must not claim the daemon is offline.
test("(P2) a non-2xx panel answer shows the daemon's message, never the offline banner", async () => {
  const client = createDaemonClient({
    timeoutMs: TIMEOUT_MS,
    fetchImpl: () => jsonResponse({ error: "review queue is locked" }, 400),
  });

  const component = createPanel({ client })(createFakeTui(), createFakeTheme(), createFakeKeybindings(), () => {});

  const expected = "review queue is locked (HTTP 400 /review)";
  let lines = component.render(200);
  for (let attempt = 0; attempt < 100 && !lines.includes(expected); attempt += 1) {
    await sleep(2);
    lines = component.render(200);
  }

  const text = lines.join("\n");
  assert.ok(lines.includes(expected), `the daemon's own message is rendered bare: ${text}`);
  assert.ok(!lines.some((line) => line.trimStart().startsWith("offline")), `no offline banner: ${text}`);
  assert.ok(!text.includes("loading…"), `the load finished: ${text}`);
});
