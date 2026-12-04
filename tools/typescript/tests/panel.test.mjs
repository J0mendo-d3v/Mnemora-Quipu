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

/** One pending candidate exactly as `POST /review {action:list}` answers it. */
function candidate(id, kind, label) {
  return {
    id,
    kind,
    status: "pending",
    provenance: "engram",
    payload_json: JSON.stringify({ fact_id: 1000 + id, symbol: `symbol ${id}` }),
    proposed_a: null,
    proposed_b: null,
    reason: `why ${id}`,
    created_at: "2026-12-01T19:00:00.000Z",
    decided_at: null,
    decided_by: null,
    label,
  };
}

/**
 * A `/review` queue the tests work through: `list` serves the pending rows and
 * `accept` takes one out, so a reload sees the job shrink (the daemon's own
 * behaviour, crates/daemon/src/api.rs `review`).
 */
function queueDaemon(rows) {
  const pending = rows.map((row) => ({ ...row }));
  const calls = [];
  const fetchImpl = async (url, init = {}) => {
    const body = init.body ? JSON.parse(init.body) : null;
    calls.push({ url: String(url), method: String(init.method ?? "GET").toUpperCase(), body });
    if (!String(url).endsWith("/review")) return jsonResponse({ ok: true });
    if ((body?.action ?? "list") === "list") {
      const served = pending.map((row) => ({ ...row }));
      return jsonResponse({ reviewed: 0, candidates: served, rows: served });
    }
    const index = pending.findIndex((row) => row.id === body.candidate_id);
    if (index < 0) return jsonResponse({ error: `review candidate ${body.candidate_id} not found` }, 404);
    const [decided] = pending.splice(index, 1);
    return jsonResponse({ reviewed: 1, candidate: { ...decided, status: "approved" } });
  };
  return { fetchImpl, calls, pending };
}

/** Render until the panel's first load settled (it starts on "loading…"). */
async function settled(component, width = WIDE) {
  let lines = component.render(width);
  for (let attempt = 0; attempt < 100 && lines.some((line) => line.includes("loading…")); attempt += 1) {
    await sleep(2);
    lines = component.render(width);
  }
  return lines;
}

/** Keep rendering until one line satisfies `predicate` (async accept → reload). */
async function until(component, predicate, width = WIDE) {
  let lines = component.render(width);
  for (let attempt = 0; attempt < 200 && !predicate(lines.join("\n")); attempt += 1) {
    await sleep(2);
    lines = component.render(width);
  }
  return lines;
}

function openPanel(daemon) {
  const client = createDaemonClient({ timeoutMs: TIMEOUT_MS, fetchImpl: daemon.fetchImpl });
  return createPanel({ client })(createFakeTui(), createFakeTheme(), createFakeKeybindings(), () => {});
}

const TIMEOUT_MS = 40;
/** Wide enough that a rendered line is never truncated (detail JSON parses). */
const WIDE = 2000;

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

// L21-L23 (room-scale review queue UI): a queue of 20+ candidates is worked by
// kind, so the panel opens on one compact header per kind — the kind and how
// many wait under it — instead of one undifferentiated wall of rows. The header
// line and the per-candidate format are the existing ones.
test("(P3) a cold start renders one collapsed header per kind with its count", async () => {
  const rows = [];
  for (let id = 100; id < 120; id += 1) rows.push(candidate(id, "fact_revalidation", `symbol ${id}`));
  for (let id = 200; id < 203; id += 1) rows.push(candidate(id, "version_drift", `drift ${id}`));
  rows.push(candidate(300, "identity_merge", "rust · cargo"));
  const component = openPanel(queueDaemon(rows));

  const lines = await settled(component);
  const text = lines.join("\n");

  // PRESERVE: the panel's own header still counts the whole queue.
  assert.equal(lines[0], "Quipu review · 24 candidate(s)", text);
  assert.ok(lines.some((line) => line.includes("fact_revalidation · 20")), text);
  assert.ok(lines.some((line) => line.includes("version_drift · 3")), text);
  assert.ok(lines.some((line) => line.includes("identity_merge · 1")), text);
  assert.equal(
    lines.filter((line) => line.includes("fact_revalidation")).length,
    1,
    `one header per kind, no rows yet: ${text}`,
  );
  assert.ok(!text.includes("symbol 100"), `compact by default: ${text}`);
  assert.ok(!text.includes("#100"), `no candidate line leaks into the compact view: ${text}`);
});

// Expanding is the existing `e` reveal on the selected item: on a group header
// it opens that kind's rows, on a row it shows the row's full payload.
test("(P4) expanding a kind reveals only its candidates, and `e` on a row shows the full payload", async () => {
  const rows = [
    candidate(100, "fact_revalidation", "symbol 100"),
    candidate(101, "fact_revalidation", "symbol 101"),
    candidate(201, "version_drift", "drift 201"),
    candidate(202, "version_drift", "drift 202"),
  ];
  const component = openPanel(queueDaemon(rows));
  await settled(component);

  component.handleInput("\u001b[B"); // → the version_drift header
  component.handleInput("e"); // expand it
  let text = component.render(WIDE).join("\n");
  assert.ok(text.includes("#201 version_drift · drift 201"), text);
  assert.ok(text.includes("#202 version_drift · drift 202"), text);
  assert.ok(!text.includes("#100 fact_revalidation"), `the other kind stays collapsed: ${text}`);

  component.handleInput("\u001b[B"); // → the first version_drift row
  component.handleInput("e"); // full detail of that candidate
  text = component.render(WIDE).join("\n");
  const detail = text.split("\n").find((line) => line.startsWith("detail: "));
  assert.ok(detail, `the selected candidate's payload is rendered: ${text}`);
  assert.equal(JSON.parse(detail.slice("detail: ".length)).payload_json, rows[2].payload_json);

  component.handleInput("e"); // collapse the detail again
  component.handleInput("\u001b[A"); // → back to the version_drift header
  component.handleInput("e"); // collapse the group
  text = component.render(WIDE).join("\n");
  assert.ok(!text.includes("#201 version_drift"), `collapsed again: ${text}`);
  assert.ok(text.includes("version_drift · 2"), text);
});

// Accepting is the existing confirm on a selected row; the reload that follows
// is what makes the header count honest, so the group shrinks with the queue.
test("(P5) accepting a candidate moves it out of the queue and decrements its kind's count", async () => {
  const rows = [
    candidate(101, "fact_revalidation", "symbol 101"),
    candidate(102, "fact_revalidation", "symbol 102"),
    candidate(103, "fact_revalidation", "symbol 103"),
    candidate(301, "identity_merge", "rust · cargo"),
  ];
  const daemon = queueDaemon(rows);
  const component = openPanel(daemon);
  await settled(component);

  component.handleInput("e"); // expand fact_revalidation (index 0, collapsed)
  component.handleInput("\u001b[B"); // → the first fact_revalidation row
  component.handleInput("\r"); // accept it

  const lines = await until(component, (text) => text.includes("fact_revalidation · 2"));
  const text = lines.join("\n");
  assert.ok(text.includes("fact_revalidation · 2"), text);
  assert.ok(!text.includes("#101 fact_revalidation"), `the accepted candidate left the view: ${text}`);
  assert.deepEqual(daemon.pending.map((row) => row.id), [102, 103, 301]);
  const accept = daemon.calls.filter((call) => call.body?.action === "accept").at(-1);
  assert.deepEqual(accept.body, { action: "accept", candidate_id: 101 });
});

// PRESERVE: nothing waits, so the panel says exactly what it said before.
test("(P6) an empty queue keeps the existing empty-state sentence", async () => {
  const component = openPanel(queueDaemon([]));
  const lines = await settled(component);
  const text = lines.join("\n");
  assert.equal(lines[0], "Quipu review", text);
  assert.ok(lines.includes("no pending candidates"), text);
  assert.ok(!text.includes(" · 0"), `no empty group headers: ${text}`);
});
