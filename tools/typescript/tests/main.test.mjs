// F5 extension surface (T9): tools, chrome, summary widget, panel, lifecycle.
// Drives the real entry point through tests/host.mjs — no pi SDK needed.

import test from "node:test";
import assert from "node:assert/strict";

import activate from "../src/main.js";
import { buildTools } from "../src/tools.js";
import { WIDGET_ID, STATUS_ID } from "../src/widget.js";
import {
  SUMMARY_FIXTURE,
  EMPTY_SUMMARY_FIXTURE,
  REVIEW_FIXTURE,
  STATUS_FIXTURE,
  UNHEALTHY_STATUS_FIXTURE,
  DOCTOR_FIXTURE,
  doctorFixture,
  jsonResponse,
  installFetch,
  offlineFetch,
  createFakeHost,
  createFakeTheme,
  createFakeTui,
  createFakeKeybindings,
  key,
  sleep,
} from "./host.mjs";

const TOOL_NAMES = [
  "quipu_brief",
  "quipu_capture",
  "quipu_link",
  "quipu_search",
  "quipu_graph_query",
  "quipu_trace",
  "quipu_review",
  "quipu_code_map",
  "quipu_sync",
  "quipu_status",
  "quipu_lifecycle",
];

// D24: coalesced refreshes, window >= 250ms. Tests wait one window + slack.
const DEBOUNCE_MS = 250;
const WAIT_MS = DEBOUNCE_MS + 150;

function routes(url, init) {
  if (url.endsWith("/summary")) return jsonResponse(SUMMARY_FIXTURE);
  if (url.endsWith("/status")) return jsonResponse(STATUS_FIXTURE);
  if (url.endsWith("/doctor")) return jsonResponse(DOCTOR_FIXTURE);
  if (url.endsWith("/review")) return jsonResponse(REVIEW_FIXTURE);
  return jsonResponse({ ok: true, url, method: init?.method ?? "GET" });
}

/** Daemon state a test can flip between refreshes (`status`, `doctor`, `summary`). */
function stateful(state) {
  return (url, init) => {
    if (url.endsWith("/summary")) return jsonResponse(state.summary ?? SUMMARY_FIXTURE);
    if (url.endsWith("/status")) return jsonResponse(state.status ?? STATUS_FIXTURE);
    if (url.endsWith("/doctor")) return jsonResponse(state.doctor ?? DOCTOR_FIXTURE);
    if (url.endsWith("/review")) return jsonResponse(REVIEW_FIXTURE);
    if (url.endsWith("/capture")) return jsonResponse({ fact_id: 11, created: true });
    return jsonResponse({ ok: true, url, method: init?.method ?? "GET" });
  };
}

function boot(t, handler = routes) {
  const host = createFakeHost();
  const calls = installFetch(t, handler);
  activate(host.pi);
  return { host, calls };
}

test("(1) registers the eleven quipu tools with compact JSON schemas and a byte budget", () => {
  const { host } = boot();
  assert.deepEqual([...host.tools.keys()], TOOL_NAMES);

  const budgeted = [
    "quipu_brief",
    "quipu_search",
    "quipu_graph_query",
    "quipu_trace",
    "quipu_review",
    "quipu_code_map",
    "quipu_status",
  ];

  for (const name of TOOL_NAMES) {
    const definition = host.tools.get(name);
    assert.equal(typeof definition.execute, "function", `${name} execute`);
    assert.equal(typeof definition.description, "string", `${name} description`);
    assert.ok(definition.description.length > 0, `${name} description is not empty`);
    assert.equal(definition.parameters.type, "object", `${name} parameters`);
    assert.equal(definition.parameters.additionalProperties, false, `${name} closed schema`);
    const maxBytes = definition.parameters.properties.max_bytes;
    if (budgeted.includes(name)) {
      assert.equal(maxBytes?.default, 8192, `${name} budget hint`);
    } else {
      assert.equal(maxBytes, undefined, `${name} has no budget hint`);
    }
  }
});

test("(2) session_start on a healthy daemon hides the widget and shows the online chip", async (t) => {
  const { host, calls } = boot(t);
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  assert.ok(calls.some((call) => call.url.endsWith("/summary")), "summary fetched");

  // Nothing is wrong, so nothing stays on screen: hiding is itself a render,
  // and an unchanged snapshot must not repeat it (D24).
  const renders = host.widgetCalls.filter((call) => call.id === WIDGET_ID);
  assert.equal(renders.length, 1, "one visibility decision");
  assert.equal(renders[0].content, undefined, "a healthy daemon hides the widget");
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · online");
});

test("(3) chrome call line is 🧠 + the first argument trimmed to 32 characters", () => {
  const { host } = boot();
  const theme = createFakeTheme();
  const definition = host.tools.get("quipu_capture");

  const long = definition
    .renderCall({ text: "x".repeat(80) }, theme, {})
    .render(200)[0];
  assert.ok(long.startsWith("🧠 capture "), long);
  const arg = long.slice("🧠 capture ".length);
  assert.equal([...arg].length, 32, arg);
  assert.ok(arg.endsWith("…"), arg);

  const short = definition
    .renderCall({ text: "use fts5" }, theme, {})
    .render(200)[0];
  assert.equal(short, "🧠 capture use fts5");
});

test("(4) chrome result line is ↳ ✓ + counts when the payload has them, plain otherwise", () => {
  const { host } = boot();
  const theme = createFakeTheme();
  const definition = host.tools.get("quipu_capture");
  const render = (details) =>
    definition
      .renderResult({ content: [{ type: "text", text: "{}" }], details }, { expanded: false, isPartial: false }, theme, {})
      .render(200)[0];

  assert.equal(
    render({
      ok: true,
      data: {
        fact_id: 42,
        counts_written: { facts: 1, nodes: 2 },
        dedup_outcome: "created",
        bridge_edges: 1,
      },
    }),
    "↳ ✓ saved #42 · 3 written · dedup:created · 1 bridge",
  );

  assert.equal(render({ ok: true, data: { fact_id: 7 } }), "↳ ✓ saved #7");

  assert.equal(
    render({ ok: true, data: { rows: [{ id: 1 }, { id: 2 }, { id: 3 }], truncated: true } }),
    "↳ ✓ 3 hits · truncated",
  );
});

test("(5) refreshes inside the 250ms window coalesce into one /summary fetch", async (t) => {
  const { host, calls } = boot(t);
  await host.emit("session_start", { reason: "startup" });

  const sync = host.tools.get("quipu_sync");
  const first = sync.execute("call-1", {}, undefined, undefined, host.ctx);
  await sleep(10);
  const second = sync.execute("call-2", {}, undefined, undefined, host.ctx);
  await Promise.all([first, second]);
  await sleep(WAIT_MS);

  const summaryCalls = calls.filter((call) => call.url.endsWith("/summary"));
  assert.equal(summaryCalls.length, 1);
});

test("(6) an identical summary hash skips the second widget render", async (t) => {
  const { host } = boot(t);
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  const renders = () => host.widgetCalls.filter((call) => call.id === WIDGET_ID).length;
  assert.equal(renders(), 1, "first snapshot rendered");

  await host.tools.get("quipu_sync").execute("call-3", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  assert.equal(renders(), 1, "same totals never re-render");
});

test("(7) session_shutdown clears the widget and marks the status offline", async (t) => {
  const state = { status: UNHEALTHY_STATUS_FIXTURE, summary: SUMMARY_FIXTURE };
  const { host } = boot(t, stateful(state));
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.ok(host.widgetLines(WIDGET_ID), "the degraded daemon shows the widget before shutdown");

  await host.emit("session_shutdown", { reason: "quit" });

  const lastWidget = host.widgetCalls.at(-1);
  assert.equal(lastWidget.id, WIDGET_ID);
  assert.equal(lastWidget.content, undefined);
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · offline");
});

test("(8) offline daemon: chrome banner, offline status and a tool call that never throws", async (t) => {
  const { host } = boot(t, offlineFetch);

  const result = await host.tools
    .get("quipu_capture")
    .execute("call-9", { text: "note" }, undefined, undefined, host.ctx);

  assert.equal(result.content[0].type, "text");
  assert.match(result.content[0].text, /offline/i);

  const line = host.tools
    .get("quipu_capture")
    .renderResult(result, { expanded: false, isPartial: false }, createFakeTheme(), {})
    .render(200)[0];
  assert.ok(line.startsWith("↳"), line);
  assert.match(line, /offline/i);

  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · offline");
  const offlineLines = host.widgetLines(WIDGET_ID);
  assert.ok(Array.isArray(offlineLines) && offlineLines.length > 0, "offline widget rendered");
  assert.equal(offlineLines[0], "Mnemora Quipu");
  const offlineText = offlineLines.join("\n");
  assert.match(offlineText, /offline since \d{2}:\d{2}/);
  assert.doesNotMatch(offlineText, /degraded/);
});

test("(9) /quipu opens the review panel through ui.custom and ctrl+q is registered", async (t) => {
  const { host } = boot(t);
  assert.deepEqual([...host.shortcuts.keys()], ["ctrl+q"]);

  const command = host.commands.get("quipu");
  assert.equal(typeof command.handler, "function");
  await command.handler("", host.ctx);
  assert.equal(host.ui.customCalls.length, 1);

  let closed = "unset";
  const component = host.ui.customCalls[0](
    createFakeTui(),
    createFakeTheme(),
    createFakeKeybindings(),
    (value) => {
      closed = value;
    },
  );
  await sleep(10);

  const lines = component.render(120);
  assert.ok(lines.join("\n").includes("Quipu review"), lines.join("\n"));

  component.handleInput(key("tui.select.down"));
  component.handleInput("e");
  const detailLines = component.render(120).join("\n");
  assert.match(detailLines, /#7|fts5 trigger/, detailLines);

  component.handleInput("q");
  assert.equal(closed, null);
});

test("(10) a degraded daemon gets its own chip reason and widget line, distinct from empty", async (t) => {
  const state = {
    status: UNHEALTHY_STATUS_FIXTURE,
    summary: SUMMARY_FIXTURE,
    doctor: doctorFixture({ migrations: "fail" }),
  };
  const { host } = boot(t, stateful(state));
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  // /status alone knows the daemon is unwell but not why: never invent a reason.
  assert.equal(host.status(STATUS_ID), "mnemora quipu · degraded");
  let text = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(text, /^Mnemora Quipu · mnemora-quipu/);
  assert.match(text, /degraded/);
  assert.match(text, /error since \d{2}:\d{2}/);
  assert.doesNotMatch(text, /sin datos todavía/);

  // A write while degraded refreshes /doctor, so the reason reaches the chrome.
  await host.tools.get("quipu_sync").execute("call-degraded", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  assert.equal(host.status(STATUS_ID), "mnemora quipu · degraded: migrations");
  text = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(text, /degraded · migrations · error since \d{2}:\d{2}/);
  assert.match(text, /facts 12/);
});

test("(11) a healthy but empty graph shows no widget; a degraded one states the emptiness", async (t) => {
  const state = { status: STATUS_FIXTURE, summary: EMPTY_SUMMARY_FIXTURE };
  const { host } = boot(t, stateful(state));
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  assert.equal(host.status(STATUS_ID), "mnemora quipu · online");
  assert.equal(host.widgetLines(WIDGET_ID), undefined, "a healthy daemon needs no widget");

  state.status = UNHEALTHY_STATUS_FIXTURE;
  await host.tools.get("quipu_sync").execute("call-empty", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  const text = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(text, /sin datos todavía/);
  assert.doesNotMatch(text, /facts 0/);
  assert.doesNotMatch(text, /nodes 0/);
  assert.doesNotMatch(text, /edges 0/);
  assert.match(text, /degraded/);
});

test("(12) the lastError age survives a successful degraded refresh and recovery clears it", async (t) => {
  const state = { status: UNHEALTHY_STATUS_FIXTURE, summary: SUMMARY_FIXTURE };
  const { host } = boot(t, stateful(state));
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.match(host.widgetLines(WIDGET_ID).join("\n"), /error since \d{2}:\d{2}/);

  // A later refresh succeeds (HTTP 200) but the daemon is still unwell.
  await host.tools.get("quipu_sync").execute("call-1", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · degraded");
  assert.match(host.widgetLines(WIDGET_ID).join("\n"), /degraded/);
  assert.match(host.widgetLines(WIDGET_ID).join("\n"), /error since \d{2}:\d{2}/);

  state.status = STATUS_FIXTURE;
  await host.tools.get("quipu_sync").execute("call-2", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  assert.equal(host.status(STATUS_ID), "mnemora quipu · online");
  assert.equal(host.widgetLines(WIDGET_ID), undefined, "recovery takes the widget off the screen");
});

test("(13) routine refreshes never fetch /doctor; a write after degradation does", async (t) => {
  const state = { status: STATUS_FIXTURE, summary: SUMMARY_FIXTURE, doctor: DOCTOR_FIXTURE };
  const { host, calls } = boot(t, stateful(state));
  const doctorCalls = () => calls.filter((call) => call.url.endsWith("/doctor")).length;

  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  await host.tools.get("quipu_sync").execute("call-1", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);
  assert.equal(doctorCalls(), 0, "routine refresh and a healthy write never poll /doctor");

  state.status = UNHEALTHY_STATUS_FIXTURE;
  await host.tools.get("quipu_sync").execute("call-2", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);
  assert.equal(doctorCalls(), 0, "that write happened while the client still looked healthy");
  assert.equal(host.status(STATUS_ID), "mnemora quipu · degraded");

  await host.tools.get("quipu_sync").execute("call-3", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);
  assert.equal(doctorCalls(), 1, "a write while degraded refreshes the doctor");
});

test("(14) /quipu doctor fetches the checks on demand and renders all eight in the panel", async (t) => {
  const state = {
    status: STATUS_FIXTURE,
    summary: SUMMARY_FIXTURE,
    doctor: doctorFixture({ migrations: "fail" }),
  };
  const { host, calls } = boot(t, stateful(state));
  const doctorCalls = () => calls.filter((call) => call.url.endsWith("/doctor")).length;

  await host.commands.get("quipu").handler("doctor", host.ctx);
  assert.equal(host.ui.customCalls.length, 1);
  assert.equal(doctorCalls(), 0, "nothing is fetched before the panel opens");

  let closed = "unset";
  const component = host.ui.customCalls[0](
    createFakeTui(),
    createFakeTheme(),
    createFakeKeybindings(),
    (value) => {
      closed = value;
    },
  );
  await sleep(10);
  assert.equal(doctorCalls(), 1, "one on-demand fetch");

  const lines = component.render(200);
  assert.match(lines[0], /Quipu doctor/);
  for (const name of [
    "db_integrity",
    "migrations",
    "stale_lock",
    "orphan_refs",
    "stuck_jobs",
    "engram",
    "context7",
    "disk",
  ]) {
    assert.ok(lines.some((line) => line.includes(name)), `${name} rendered`);
  }
  assert.ok(lines.some((line) => line.includes("PRAGMA integrity_check returned ok")), "full detail in the panel");

  component.handleInput(key("tui.select.down"));
  const selected = component.render(200).find((line) => line.startsWith("›"));
  assert.ok(selected?.includes("fail migrations"), selected);

  component.handleInput("q");
  assert.equal(closed, null);
});

test("(15) the widget never renders per-call data, even right after a write", async (t) => {
  const state = { status: UNHEALTHY_STATUS_FIXTURE, summary: SUMMARY_FIXTURE };
  const { host } = boot(t, stateful(state));

  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  await host.tools
    .get("quipu_capture")
    .execute("call-h1", { text: "ZEBRA-UNIQUE-FACT" }, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  const text = host.widgetLines(WIDGET_ID).join("\n");
  assert.doesNotMatch(text, /ZEBRA/);
  assert.doesNotMatch(text, /capture/i);
  assert.doesNotMatch(text, /last[- ]capture/i);
  assert.doesNotMatch(text, /saved #/);
  // The visible block is totals only when the daemon is not healthy (H1).
  assert.match(text, /facts 12 · nodes 34 · edges 56/);
  assert.match(text, /review 2 pending/);
  assert.match(text, /sync 2m ago/);
});

test("(16) the offline widget states a clock time that does not drift while offline", async (t) => {
  // Boot the client at a pinned instant so the failure time is predictable;
  // the session then sits idle for five minutes before the next refresh.
  const realNow = Date.now;
  const base = new Date(2026, 11, 1, 14, 32, 0).getTime();
  let offsetMs = 0;
  Date.now = () => base + offsetMs;
  t.after(() => {
    Date.now = realNow;
  });

  const { host } = boot(t, offlineFetch);
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  const first = host.widgetLines(WIDGET_ID).join("\n");
  assert.equal(first, "Mnemora Quipu\noffline since 14:32");

  offsetMs = 5 * 60 * 1000;
  await host.emit("session_start", { reason: "resume" });
  await sleep(WAIT_MS);

  assert.equal(host.widgetLines(WIDGET_ID).join("\n"), first, "same failure, same text");
});

test("(17) a timed-out write says so instead of claiming the daemon is offline", async () => {
  const timeout = {
    ok: false,
    offline: false,
    timeout: true,
    error: "timeout after 60000ms — daemon may still be working; check /quipu doctor or quipu_brief",
  };
  const sync = buildTools({ client: { sync: async () => timeout } }).find((tool) => tool.name === "quipu_sync");

  const result = await sync.execute("call-timeout", { mode: "full" });

  assert.equal(result.content[0].text, timeout.error, "the tool text is the honest timeout message");
  assert.doesNotMatch(result.content[0].text, /^offline:/);
  assert.equal(result.details, timeout);

  const line = sync
    .renderResult(result, { expanded: false, isPartial: false }, createFakeTheme(), {})
    .render(200)[0];
  assert.ok(line.startsWith("↳"), line);
  assert.match(line, /timeout after 60000ms/);
  assert.doesNotMatch(line, /✓/);

  // PRESERVE: a stopped daemon still reads as offline in both surfaces.
  const offline = { ok: false, offline: true, error: "fetch failed" };
  const capture = buildTools({ client: { capture: async () => offline } }).find(
    (tool) => tool.name === "quipu_capture",
  );
  const failed = await capture.execute("call-offline", { text: "note" });
  assert.equal(failed.content[0].text, "offline: fetch failed");
  const offlineLine = capture
    .renderResult(failed, { expanded: false, isPartial: false }, createFakeTheme(), {})
    .render(200)[0];
  assert.match(offlineLine, /offline · fetch failed/);
});

test("(18) the widget appears only while the daemon is offline or degraded", async (t) => {
  const state = { status: STATUS_FIXTURE, summary: SUMMARY_FIXTURE, doctor: doctorFixture({ migrations: "fail" }) };
  const handler = (url, init) => {
    // The write itself lands; the probe right after it finds nothing listening.
    if (state.mode === "offline" && !url.endsWith("/sync")) throw new TypeError("fetch failed");
    return stateful(state)(url, init);
  };
  const { host } = boot(t, handler);
  const contents = () => host.widgetCalls.filter((call) => call.id === WIDGET_ID).map((call) => call.content);
  const sync = () => host.tools.get("quipu_sync").execute("call-toggle", {}, undefined, undefined, host.ctx);

  // Healthy: nothing on screen, only the chip.
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.deepEqual(contents(), [undefined], "a healthy daemon renders the hidden widget");
  assert.equal(host.status(STATUS_ID), "mnemora quipu · online");

  // Offline: the widget comes back and names the failure.
  state.mode = "offline";
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · offline");
  const offlineLines = host.widgetLines(WIDGET_ID);
  assert.equal(offlineLines[0], "Mnemora Quipu");
  assert.match(offlineLines[1], /^offline since \d{2}:\d{2}$/);

  // Back online: hidden again, and hiding only fires on the change.
  state.mode = "online";
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · online");
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
  assert.equal(contents().at(-1), undefined);
  const afterRecovery = contents().length;

  await sync();
  await sleep(WAIT_MS);
  assert.equal(contents().length, afterRecovery, "an unchanged hidden snapshot never re-renders");

  // Degraded: shown again, with totals and the degraded line.
  state.status = UNHEALTHY_STATUS_FIXTURE;
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · degraded");
  const degradedText = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(degradedText, /^Mnemora Quipu · mnemora-quipu/);
  assert.match(degradedText, /facts 12/);
  assert.match(degradedText, /degraded/);

  // Healthy again: hidden (the write while degraded also re-ran /doctor).
  state.status = STATUS_FIXTURE;
  state.doctor = DOCTOR_FIXTURE;
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "mnemora quipu · online");
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
});
