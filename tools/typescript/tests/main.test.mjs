// F5 extension surface (T9): tools, chrome, summary widget, panel, lifecycle.
// Drives the real entry point through tests/host.mjs — no pi SDK needed.

import test from "node:test";
import assert from "node:assert/strict";

import activate from "../src/main.js";
import { createDaemonClient } from "../src/daemon.js";
import { buildTools } from "../src/tools.js";
import { WIDGET_ID, STATUS_ID, PULSE_MS, PULSE_STATUS } from "../src/widget.js";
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
  "quipu_entity_partners",
  "quipu_trace",
  "quipu_review",
  "quipu_code_map",
  "quipu_sync",
  "quipu_status",
  "quipu_lifecycle",
  "quipu_incident",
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

/**
 * `GET /graph/query` exactly as the daemon answers it (crates/daemon/src/api.rs
 * `graph_query`): `node`/`node_id` is the id form, `query` is the name lookup,
 * everything else (`q`) is ignored, and neither of the two accepted forms means
 * `400`. A name that resolves is answered with rows. `kind=code` is the code
 * listing (unit D): it needs a `path` prefix and never resolves a node.
 */
function graphQueryRoute(url) {
  const params = new URL(url).searchParams;
  if (params.get("kind") === "code") {
    const prefix = params.get("path");
    if (!prefix) return jsonResponse({ error: "kind=code needs a path prefix" }, 400);
    const limit = Number(params.get("limit") ?? 100);
    const symbols = [
      {
        id: 4,
        name: "graph_query",
        qualified_name: "graph_query",
        kind: "function",
        path: `${prefix}/src/api.rs`,
        start_line: 1621,
      },
      {
        id: 7,
        name: "code_map",
        qualified_name: "code_map",
        kind: "function",
        path: `${prefix}/src/api.rs`,
        start_line: 1700,
      },
    ].slice(0, limit);
    return jsonResponse({
      kind: "code",
      root: "/repo",
      path: prefix,
      count: symbols.length,
      symbols,
      truncated: limit < 2,
    });
  }
  const id = params.get("node_id") ?? params.get("node");
  const name = params.get("query");
  if (!id && !name) return jsonResponse({ error: "node (id) or query (node name) is required" }, 400);
  const nodeId = id ? Number(id) : 1;
  return jsonResponse({
    rows: [{ id: nodeId, node_id: nodeId, kind: "node", label: name ?? `node ${nodeId}`, depth: 1 }],
    node_id: nodeId,
    depth: 2,
    requested_depth: 2,
    truncated: false,
    bytes: 64,
  });
}

/** {@link routes} with the real `/graph/query` contract in place. */
function graphRoutes(url, init) {
  if (new URL(url).pathname === "/graph/query") return graphQueryRoute(url);
  return routes(url, init);
}

/**
 * `GET /entity/<id>/partners` as the daemon answers it
 * (crates/daemon/src/api.rs `entity_partners`): a numeric id is required, the
 * page carries the entity, its partners ordered by count and the `truncated`
 * flag, and an id that is not an entity of the resolved scope is a 404 naming
 * both.
 */
function partnersRoute(url) {
  const path = new URL(url).pathname;
  const match = /^\/entity\/(\d+)\/partners$/.exec(path);
  if (!match) return jsonResponse({ error: `unknown endpoint ${path}` }, 404);
  const id = Number(match[1]);
  if (id === 424242) {
    return jsonResponse({ error: "entity 424242 does not exist in scope mnemora-quipu@0a1b2c3d" }, 404);
  }
  return jsonResponse({
    scope: "mnemora-quipu@0a1b2c3d",
    entity: { id, name: "SQLite" },
    count: 2,
    partners: [
      { id: 4, name: "FTS5", cooccurrence_count: 3 },
      { id: 5, name: "WAL", cooccurrence_count: 1 },
    ],
    truncated: false,
    max_rows: 25,
    max_bytes: 4096,
  });
}

/** {@link routes} with the real `/entity` and node-lookup contracts in place. */
function partnerRoutes(url, init) {
  const path = new URL(url).pathname;
  if (path.startsWith("/entity/")) return partnersRoute(url);
  if (path === "/graph/query") return graphQueryRoute(url);
  return routes(url, init);
}

/**
 * {@link routes} with the real `/link` contract in place: each end needs one of
 * its own keys, and forgetting one is the daemon's 400, not a write.
 */
function linkRoutes(url, init) {
  if (!url.endsWith("/link")) return routes(url, init);
  const body = JSON.parse(init.body);
  const ends = [
    ["from_node", "source_id", "source_symbol"],
    ["to_node", "target_id", "target_symbol"],
  ];
  for (const keys of ends) {
    if (!keys.some((key) => body[key] !== undefined)) {
      return jsonResponse({ error: `link needs ${keys.join(" or ")}` }, 400);
    }
  }
  return jsonResponse({ bridge_edges: 1, created: true, edge_id: 3, from_node_id: 1, to_node_id: 2 });
}

function boot(t, handler = routes) {
  const host = createFakeHost();
  const calls = installFetch(t, handler);
  activate(host.pi);
  return { host, calls };
}

test("(1) registers the thirteen quipu tools with compact JSON schemas and a byte budget", () => {
  const { host } = boot();
  assert.deepEqual([...host.tools.keys()], TOOL_NAMES);

  const budgeted = [
    "quipu_brief",
    "quipu_search",
    "quipu_graph_query",
    "quipu_entity_partners",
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online");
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · offline");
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · offline");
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · degraded");
  let text = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(text, /^Mnemora Quipu · mnemora-quipu/);
  assert.match(text, /degraded/);
  assert.match(text, /error since \d{2}:\d{2}/);
  assert.doesNotMatch(text, /sin datos todavía/);

  // A write while degraded refreshes /doctor, so the reason reaches the chrome.
  await host.tools.get("quipu_sync").execute("call-degraded", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · degraded: migrations");
  text = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(text, /degraded · migrations · error since \d{2}:\d{2}/);
  assert.match(text, /facts 12/);
});

test("(11) a healthy but empty graph shows no widget; a degraded one states the emptiness", async (t) => {
  const state = { status: STATUS_FIXTURE, summary: EMPTY_SUMMARY_FIXTURE };
  const { host } = boot(t, stateful(state));
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online");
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · degraded");
  assert.match(host.widgetLines(WIDGET_ID).join("\n"), /degraded/);
  assert.match(host.widgetLines(WIDGET_ID).join("\n"), /error since \d{2}:\d{2}/);

  state.status = STATUS_FIXTURE;
  await host.tools.get("quipu_sync").execute("call-2", {}, undefined, undefined, host.ctx);
  await sleep(WAIT_MS);

  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online");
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · degraded");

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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online");

  // Offline: the widget comes back and names the failure.
  state.mode = "offline";
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · offline");
  const offlineLines = host.widgetLines(WIDGET_ID);
  assert.equal(offlineLines[0], "Mnemora Quipu");
  assert.match(offlineLines[1], /^offline since \d{2}:\d{2}$/);

  // Back online: hidden again, and hiding only fires on the change.
  state.mode = "online";
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online");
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
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · degraded");
  const degradedText = host.widgetLines(WIDGET_ID).join("\n");
  assert.match(degradedText, /^Mnemora Quipu · mnemora-quipu/);
  assert.match(degradedText, /facts 12/);
  assert.match(degradedText, /degraded/);

  // Healthy again: hidden (the write while degraded also re-ran /doctor).
  state.status = STATUS_FIXTURE;
  state.doctor = DOCTOR_FIXTURE;
  await sync();
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online");
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
});

test("(19) a name lookup reaches /graph/query as `query`, never as an id", async (t) => {
  const { host, calls } = boot(t, graphRoutes);
  const graphQuery = host.tools.get("quipu_graph_query");

  // The name wins over a node_id left in the same argument bag: the daemon
  // resolves by id whenever `node_id` arrives, so a name lookup that kept it
  // would traverse (or 404 on) a node the caller never asked for.
  const result = await graphQuery.execute(
    "call-name",
    { node_id: 9, query: "mnemora-quipu", limit: 5, max_bytes: 4096 },
    undefined,
    undefined,
    host.ctx,
  );

  const sent = new URL(calls.at(-1).url);
  assert.equal(calls.at(-1).method, "GET");
  assert.equal(`${sent.pathname}${sent.search}`, "/graph/query?query=mnemora-quipu&limit=5&max_bytes=4096");
  assert.equal(sent.searchParams.get("node_id"), null, "a name lookup never sends node_id");
  assert.equal(result.details.ok, true);
  assert.equal(result.details.data.rows[0].label, "mnemora-quipu", "the daemon rows are returned");
  assert.deepEqual(JSON.parse(result.content[0].text), result.details.data);
});

test("(20) an id lookup keeps the node_id form and passes depth/limit through", async (t) => {
  const { host, calls } = boot(t, graphRoutes);
  const graphQuery = host.tools.get("quipu_graph_query");

  const result = await graphQuery.execute(
    "call-id",
    { node_id: 7, depth: 2, limit: 3 },
    undefined,
    undefined,
    host.ctx,
  );

  const sent = new URL(calls.at(-1).url);
  assert.equal(`${sent.pathname}${sent.search}`, "/graph/query?node_id=7&depth=2&limit=3");
  assert.equal(sent.searchParams.get("query"), null, "an id lookup sends no name");
  assert.equal(result.details.data.node_id, 7);
  assert.equal(result.details.data.rows[0].label, "node 7");
});

test("(21) code_map sends the path prefix for a symbol listing and keeps the path-less 400", async (t) => {
  const { host, calls } = boot(t, graphRoutes);
  const codeMap = host.tools.get("quipu_code_map");

  // kind=code is a symbol listing over the code graph: the path prefix is the
  // filter, the listing comes back whole and the text body is that payload.
  const listed = await codeMap.execute("call-map-path", { path: "crates/daemon", limit: 4 }, undefined, undefined, host.ctx);
  const sent = new URL(calls.at(-1).url);
  assert.equal(`${sent.pathname}${sent.search}`, "/graph/query?path=crates%2Fdaemon&limit=4&kind=code");
  assert.equal(sent.searchParams.get("path"), "crates/daemon");
  assert.equal(sent.searchParams.get("kind"), "code");
  assert.equal(listed.details.ok, true);
  assert.equal(listed.details.data.kind, "code");
  assert.equal(listed.details.data.path, "crates/daemon");
  assert.equal(listed.details.data.count, 2);
  assert.equal(listed.details.data.truncated, false);
  assert.deepEqual(
    listed.details.data.symbols.map((symbol) => symbol.name),
    ["graph_query", "code_map"],
  );
  assert.equal(listed.content[0].text, JSON.stringify(listed.details.data), "the listing is the text body");

  // A name search over code symbols has no daemon branch today: the query still
  // travels as `query`, and the path-less kind=code form answers with the one
  // thing it needs instead of pretending the name filtered the symbols.
  const pathLess = await codeMap.execute("call-map-query", { query: "graph_query", limit: 4 }, undefined, undefined, host.ctx);
  const sentPathless = new URL(calls.at(-1).url);
  assert.equal(`${sentPathless.pathname}${sentPathless.search}`, "/graph/query?query=graph_query&limit=4&kind=code");
  assert.equal(pathLess.details.ok, false);
  assert.equal(pathLess.details.status, 400);
  assert.equal(pathLess.details.data.error, "kind=code needs a path prefix");
  // A1: the daemon's own message is the error, with the old status+path form
  // kept in parentheses so no reader loses which call failed.
  assert.equal(pathLess.content[0].text, "kind=code needs a path prefix (HTTP 400 /graph/query)");
});

test("(22) quipu_link sends a mixed id+symbol end pair as the flat per-end keys", async (t) => {
  const { host, calls } = boot(t, linkRoutes);
  const link = host.tools.get("quipu_link");
  const linkCalls = () => calls.filter((call) => call.url.endsWith("/link"));

  const mixed = await link.execute(
    "call-link-mixed",
    { source_id: 9, target_symbol: "plan_sync", relation: "implemented_as", justification: "sync owns the plan" },
    undefined,
    undefined,
    host.ctx,
  );

  assert.equal(linkCalls().length, 1);
  assert.equal(linkCalls()[0].method, "POST");
  assert.deepEqual(JSON.parse(linkCalls()[0].body), {
    source_id: 9,
    target_symbol: "plan_sync",
    relation: "implemented_as",
    justification: "sync owns the plan",
  });
  assert.equal(mixed.details.ok, true);

  // The symbol end may sit on either side of the bridge.
  await link.execute(
    "call-link-mixed-reverse",
    { source_symbol: "Request.query", target_id: 4, relation: "observed_in" },
    undefined,
    undefined,
    host.ctx,
  );
  assert.deepEqual(JSON.parse(linkCalls().at(-1).body), {
    source_symbol: "Request.query",
    target_id: 4,
    relation: "observed_in",
  });
});

test("(23) quipu_link resolves two symbol ends independently", async (t) => {
  const { host, calls } = boot(t, linkRoutes);
  const definition = host.tools.get("quipu_link");

  for (const name of ["source_symbol", "target_symbol"]) {
    assert.equal(definition.parameters.properties[name]?.type, "string", `${name} is a string param`);
  }
  assert.deepEqual(definition.parameters.required, ["relation"], "only the relation is required");
  assert.match(definition.description, /qualified name/i);

  await definition.execute(
    "call-link-symbols",
    { source_symbol: "plan_sync", target_symbol: "Request.query", relation: "affects" },
    undefined,
    undefined,
    host.ctx,
  );

  // One shared `symbol` key would collapse both ends into one symbol; each end
  // travels under its own key.
  assert.deepEqual(JSON.parse(calls.filter((call) => call.url.endsWith("/link")).at(-1).body), {
    source_symbol: "plan_sync",
    target_symbol: "Request.query",
    relation: "affects",
  });
});

test("(24) quipu_link keeps the id-form body and invents no end", async (t) => {
  const { host, calls } = boot(t, linkRoutes);
  const link = host.tools.get("quipu_link");
  const linkCalls = () => calls.filter((call) => call.url.endsWith("/link"));

  await link.execute(
    "call-link-ids",
    { source_id: 7, target_id: 8, relation: "justifies" },
    undefined,
    undefined,
    host.ctx,
  );
  assert.deepEqual(JSON.parse(linkCalls()[0].body), { source_id: 7, target_id: 8, relation: "justifies" });

  // PRESERVE: a call without its target end is still an error that writes
  // nothing — now the daemon's own per-end 400, since an end may also be
  // satisfied by a symbol instead of an id.
  const incomplete = await link.execute(
    "call-link-incomplete",
    { source_id: 7, relation: "justifies" },
    undefined,
    undefined,
    host.ctx,
  );
  assert.deepEqual(JSON.parse(linkCalls().at(-1).body), { source_id: 7, relation: "justifies" });
  assert.equal(incomplete.details.ok, false);
  assert.equal(incomplete.details.status, 400);
  assert.match(incomplete.details.data.error, /link needs to_node or target_id or target_symbol/);
  assert.match(incomplete.content[0].text, /HTTP 400 \/link/);
});

test("(25) quipu_trace forwards a named scope and keeps today's query shape without one", async (t) => {
  const { host, calls } = boot(t);
  const trace = host.tools.get("quipu_trace");

  // The param is advertised, or the harness never offers it to a caller.
  assert.ok(
    trace.parameters.properties.scope,
    "quipu_trace declares the scope argument it forwards",
  );

  // A named scope travels as `scope=` in the query, the one key the daemon's
  // `scope_for` reads on a GET (crates/daemon/src/api.rs `named_scope`).
  const scoped = await trace.execute(
    "call-trace-scope",
    { fact_id: 11, scope: "other-project@1a2b3c4d", max_bytes: 4096 },
    undefined,
    undefined,
    host.ctx,
  );
  const sent = new URL(calls.at(-1).url);
  assert.equal(sent.pathname, "/trace/11");
  assert.equal(sent.searchParams.get("scope"), "other-project@1a2b3c4d");
  assert.equal(sent.searchParams.get("max_bytes"), "4096");
  assert.equal(scoped.details.ok, true);

  // Without a scope the query string is byte-identical to today's: no
  // `scope=` key, not even an empty or `undefined` one.
  await trace.execute("call-trace-plain", { fact_id: 12, max_bytes: 2048 }, undefined, undefined, host.ctx);
  const bare = new URL(calls.at(-1).url);
  assert.equal(`${bare.pathname}${bare.search}`, "/trace/12?max_bytes=2048");
  assert.equal(bare.searchParams.get("scope"), null, "no scope key is sent when none is named");

  await trace.execute("call-trace-bare", { fact_id: 13 }, undefined, undefined, host.ctx);
  const minimal = new URL(calls.at(-1).url);
  assert.equal(`${minimal.pathname}${minimal.search}`, "/trace/13");
});

test("(26) session_start resolves the project scope once and every quipu request names it", async (t) => {
  const SCOPE = "other-project@1a2b3c4d";
  const { host, calls } = boot(t, (url, init) => {
    if (new URL(url).pathname === "/scope") return jsonResponse({ scope: SCOPE, root: process.cwd() });
    return routes(url, init);
  });

  await host.emit("session_start", { reason: "startup" });

  // F3: resolved once per session, for the process's own project.
  const probes = calls.filter((call) => new URL(call.url).pathname === "/scope");
  assert.equal(probes.length, 1, "one resolution per session");
  assert.equal(new URL(probes[0].url).searchParams.get("root"), process.cwd());
  assert.equal(probes[0].method, "GET");

  // F4: the resolved scope rides a GET query …
  const search = host.tools.get("quipu_search");
  await search.execute("call-search", { query: "fts5", limit: 5 }, undefined, undefined, host.ctx);
  const sent = new URL(calls.at(-1).url);
  assert.equal(sent.pathname, "/search");
  assert.equal(sent.searchParams.get("scope"), SCOPE);

  // … and a POST body, with no per-tool code naming it.
  const capture = host.tools.get("quipu_capture");
  await capture.execute("call-capture", { text: "one fact" }, undefined, undefined, host.ctx);
  assert.equal(calls.at(-1).method, "POST");
  assert.equal(JSON.parse(calls.at(-1).body).scope, SCOPE, "the body carries the session scope");

  // The caller's own scope still wins over the session one.
  const trace = host.tools.get("quipu_trace");
  await trace.execute(
    "call-trace",
    { fact_id: 4, scope: "explicit-zone@aabbccdd" },
    undefined,
    undefined,
    host.ctx,
  );
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), "explicit-zone@aabbccdd");
});

test("(27) a failed scope resolution fails open: the next session's requests stay unnamed", async (t) => {
  // No `/scope` route: the daemon answers the generic probe, without a scope.
  const { host, calls } = boot(t);
  await host.emit("session_start", { reason: "startup" });

  await host.tools
    .get("quipu_search")
    .execute("call-search", { query: "fts5" }, undefined, undefined, host.ctx);
  assert.equal(`${new URL(calls.at(-1).url).pathname}${new URL(calls.at(-1).url).search}`, "/search?query=fts5");

  await host.tools
    .get("quipu_capture")
    .execute("call-capture", { text: "one fact" }, undefined, undefined, host.ctx);
  assert.deepEqual(JSON.parse(calls.at(-1).body), { text: "one fact" }, "no scope key is invented");
});

/**
 * `GET /decisions` as the daemon answers it (crates/daemon/src/api.rs
 * `decisions`): validated + active facts of ONE named scope, salience order.
 */
const DECISIONS_FIXTURE = Object.freeze({
  scope: "other-project@1a2b3c4d",
  count: 3,
  facts: [
    { id: 7, class: "marks", text: "the daemon never guesses a caller's scope" },
    { id: 9, class: "uses", text: "the briefing is fetched once per session" },
    { id: 11, class: "shows", text: "the widget appears only when the daemon needs attention" },
  ],
  truncated: false,
});

/** {@link routes} with the real `/scope` + `/decisions` contracts in place. */
function briefingRoutes(decisionsPayload) {
  return (url, init) => {
    const path = new URL(url).pathname;
    if (path === "/scope") return jsonResponse({ scope: DECISIONS_FIXTURE.scope, root: process.cwd() });
    if (path === "/decisions") return decisionsPayload();
    return routes(url, init);
  };
}

/** The `/decisions` calls a recorded session made. */
function decisionCalls(calls) {
  return calls.filter((call) => new URL(call.url).pathname === "/decisions");
}

test("(28) session_start fetches the briefing once and the first user turn injects it exactly once", async (t) => {
  const { host, calls } = boot(t, briefingRoutes(() => jsonResponse(DECISIONS_FIXTURE)));

  await host.emit("session_start", { reason: "startup" });

  // F2: one fetch per session, naming the resolved scope and its budget.
  const fetches = decisionCalls(calls);
  assert.equal(fetches.length, 1, "one briefing fetch per session");
  const sent = new URL(fetches[0].url);
  assert.equal(sent.searchParams.get("scope"), DECISIONS_FIXTURE.scope);
  assert.equal(sent.searchParams.get("max_bytes"), "1200");
  assert.equal(fetches[0].method, "GET");

  // F3: a run started by a custom message is not a user turn — it injects
  // nothing and leaves the briefing pending.
  const [skipped] = await host.emit("before_agent_start", { messageType: "custom", message: {} });
  assert.equal(skipped, undefined, "no injection on a non-user run");

  const [first] = await host.emit("before_agent_start", { messageType: "user", prompt: "hola" });
  assert.ok(first?.message, "the first user turn receives one agent-context message");
  assert.equal(typeof first.message.customType, "string", "the message is tagged with a customType");
  const content = first.message.content;
  assert.equal(typeof content, "string", "the briefing is plain text");
  assert.ok(
    content.startsWith(`mnemora decisions for ${DECISIONS_FIXTURE.scope}`),
    `the header names the scope: ${content}`,
  );
  assert.ok(content.includes("3 facts"), `the header counts the facts: ${content}`);
  assert.ok(!content.trimStart().startsWith("#"), `no markdown headers: ${content}`);
  for (const fact of DECISIONS_FIXTURE.facts) {
    assert.ok(content.includes(fact.text), `every fact line is present: ${fact.text}`);
  }
  assert.ok(content.length < 1500, `the briefing stays under 1500 chars (${content.length})`);

  // F3: consumed after the first injection — no later turn repeats it, and no
  // other lifecycle fetches /decisions (F4).
  const [second] = await host.emit("before_agent_start", { messageType: "user", prompt: "again" });
  assert.equal(second, undefined, "the briefing is injected exactly once");
  await host.emit("turn_start", { turnIndex: 1, timestamp: Date.now() });
  await host.tools
    .get("quipu_search")
    .execute("call-search", { query: "fts5" }, undefined, undefined, host.ctx);
  await host.tools
    .get("quipu_capture")
    .execute("call-capture", { text: "one fact" }, undefined, undefined, host.ctx);
  assert.equal(decisionCalls(calls).length, 1, "/decisions is only fetched at session_start");
});

test("(29) a session whose briefing fetch failed injects nothing, ever", async (t) => {
  const { host, calls } = boot(t, briefingRoutes(() => jsonResponse({ error: "store: busy" }, 500)));

  await host.emit("session_start", { reason: "startup" });
  assert.equal(decisionCalls(calls).length, 1, "the session still asked once");

  for (const prompt of ["hola", "y esto?"]) {
    const [injection] = await host.emit("before_agent_start", { messageType: "user", prompt });
    assert.equal(injection, undefined, "a failed fetch leaves nothing to inject");
  }
});

test("(30) an empty briefing injects nothing, and an unresolved scope never fetches one", async (t) => {
  const empty = boot(t, briefingRoutes(() => jsonResponse({ scope: DECISIONS_FIXTURE.scope, count: 0, facts: [], truncated: false })));
  await empty.host.emit("session_start", { reason: "startup" });
  const [injection] = await empty.host.emit("before_agent_start", { messageType: "user", prompt: "hola" });
  assert.equal(injection, undefined, "an empty fact list is not a briefing");
  empty.host.emit("session_shutdown", { reason: "quit" });

  // The daemon never guesses the caller's project, so a session without a
  // resolved scope has nothing to ask for.
  const unresolved = boot(t);
  await unresolved.host.emit("session_start", { reason: "startup" });
  assert.equal(decisionCalls(unresolved.calls).length, 0, "no scope resolved, no briefing fetched");
  const [absent] = await unresolved.host.emit("before_agent_start", { messageType: "user", prompt: "hola" });
  assert.equal(absent, undefined, "nothing pending, nothing injected");
});

test("(31) request() reports one activity per answered response, never on a timeout", async () => {
  const answered = [];
  const counting = createDaemonClient({
    baseUrl: "http://127.0.0.1:7461",
    fetchImpl: async () => jsonResponse(STATUS_FIXTURE),
    onActivity: () => answered.push("ok"),
  });
  await counting.status();
  assert.equal(answered.length, 1, "one answered request, one activity");

  // "responde" counts even when the answer is an error: the chip reports the
  // interaction, not its outcome.
  const refused = [];
  const failing = createDaemonClient({
    baseUrl: "http://127.0.0.1:7461",
    fetchImpl: async () => jsonResponse({ error: "store: busy" }, 500),
    onActivity: () => refused.push("error"),
  });
  const failed = await failing.status();
  assert.equal(failed.ok, false);
  assert.equal(refused.length, 1, "an error response still counts");

  // A request that ran out of budget received nothing, so nothing pulses.
  let ticked = 0;
  const slow = createDaemonClient({
    baseUrl: "http://127.0.0.1:7461",
    timeoutMs: 20,
    fetchImpl: hangUntilAbort(),
    onActivity: () => {
      ticked += 1;
    },
  });
  const timedOut = await slow.status();
  assert.equal(timedOut.timeout, true);
  assert.equal(ticked, 0, "a timeout has no response, so it reports no activity");

  // PRESERVE: a client created without the option (MCP, the panel's) is
  // unchanged — it answers and nothing is notified anywhere.
  const silent = createDaemonClient({
    baseUrl: "http://127.0.0.1:7461",
    fetchImpl: async () => jsonResponse(STATUS_FIXTURE),
  });
  assert.equal((await silent.status()).ok, true);
});

/** A daemon that never answers: only the client's own budget ends the call. */
function hangUntilAbort() {
  return (_url, init = {}) =>
    new Promise((_resolve, reject) => {
      const signal = init.signal;
      if (!signal) return;
      if (signal.aborted) {
        reject(signal.reason);
        return;
      }
      signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    });
}

// F2/F3: a saved write pulses the online chip, a routine refresh inside the
// window must not eat the pulse, and it reverts on its own.
test("(32) an answered write pulses the online chip and reverts to the plain text", async (t) => {
  const { host } = boot(t, stateful({}));
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online", "the settled chip");

  await host.tools
    .get("quipu_capture")
    .execute("call-pulse", { text: "one fact" }, undefined, undefined, host.ctx);
  assert.equal(host.status(STATUS_ID), PULSE_STATUS, "the answered write pulses the chip");

  await sleep(WAIT_MS);
  assert.equal(host.status(STATUS_ID), PULSE_STATUS, "the write's own refresh keeps the pulse alive");

  await sleep(PULSE_MS);
  assert.equal(host.status(STATUS_ID), "🧠 Mnemora Quipu · Online", "the pulse reverts on its own");
});

// F2: a problem state must not blink green, even when the daemon answers.
test("(33) the chip never pulses while offline or degraded", async (t) => {
  const offline = boot(t, offlineFetch);
  await offline.host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.equal(offline.host.status(STATUS_ID), "🧠 Mnemora Quipu · offline");

  const degraded = boot(t, stateful({ status: UNHEALTHY_STATUS_FIXTURE, summary: SUMMARY_FIXTURE }));
  await degraded.host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.equal(degraded.host.status(STATUS_ID), "🧠 Mnemora Quipu · degraded");

  for (const { host } of [offline, degraded]) {
    const before = host.statusCalls.length;
    await host.tools.get("quipu_capture").execute("call-pulse", { text: "one fact" }, undefined, undefined, host.ctx);
    assert.ok(
      !host.statusCalls.slice(before).some((call) => call.value === PULSE_STATUS),
      "a problem state never blinks green",
    );
    assert.notEqual(host.status(STATUS_ID), PULSE_STATUS);
  }
});

test("(34) quipu_review forwards the status filter and leaves today's list body alone", async (t) => {
  const { host, calls } = boot(t);
  const review = host.tools.get("quipu_review");
  const reviewCalls = () => calls.filter((call) => call.url.endsWith("/review"));

  // R3/S11: the param is advertised, or the harness never offers it to a caller.
  const status = review.parameters.properties.status;
  assert.deepEqual(status?.enum, ["pending", "approved", "rejected", "dismissed"], "the four stored statuses");
  assert.match(status.description, /pending/i, "the param says what the default is");
  assert.match(review.description, /pending/i, "the tool description mentions the filter");

  // PRESERVE: a filter-less list is today's request body, unchanged.
  await review.execute("call-review-default", { action: "list" }, undefined, undefined, host.ctx);
  assert.deepEqual(JSON.parse(reviewCalls().at(-1).body), { action: "list" });

  // A named status travels to the daemon's list arm as its `status` field
  // (crates/daemon/src/api.rs `requested_status`), next to any `kind`.
  await review.execute(
    "call-review-status",
    { action: "list", status: "approved" },
    undefined,
    undefined,
    host.ctx,
  );
  assert.deepEqual(JSON.parse(reviewCalls().at(-1).body), { action: "list", status: "approved" });
});

// R5/S13+S14: the daemon payload grew a queue composition and a scope origin,
// so the two tool descriptions that present those payloads mention them — a
// reader learns the field exists without opening the daemon's handler.
test("(35) the brief and status descriptions name the queue composition and the scope origin", (t) => {
  const { host } = boot(t);

  const brief = host.tools.get("quipu_brief");
  assert.match(brief.description, /per kind/i, "quipu_brief presents the pending queue by kind");

  const status = host.tools.get("quipu_status");
  assert.match(status.description, /origin/i, "quipu_status presents the scope origin");
  assert.match(status.description, /named|daemon default/i, "the origin says which of the two it was");
});

// A1 (S17): a non-2xx answer is still the daemon talking, so the legible body
// message it sends (`crates/daemon/src/api.rs` errors are written for a caller)
// is what the result says. Before this contract the body survived only in
// `details.data` and this pair read "offline: HTTP 400 /graph/query" — a status,
// never a fix. The `(HTTP <status> <path>)` tail keeps the form the chrome, the
// review panel and the MCP surface already render legible.
test("(36) a non-2xx body's message is the error a tool result shows, status and path kept", async (t) => {
  const { host } = boot(t, (url, init) =>
    new URL(url).pathname === "/graph/query"
      ? jsonResponse({ error: "link needs a kind; got a number; expected kind: fact|statement|decision" }, 400)
      : routes(url, init),
  );
  const graphQuery = host.tools.get("quipu_graph_query");

  const result = await graphQuery.execute("call-body-error", { node_id: 7 }, undefined, undefined, host.ctx);

  assert.equal(result.details.ok, false);
  assert.equal(result.details.status, 400);
  assert.equal(
    result.details.data.error,
    "link needs a kind; got a number; expected kind: fact|statement|decision",
    "the raw body stays in data",
  );
  assert.equal(
    result.details.error,
    "link needs a kind; got a number; expected kind: fact|statement|decision (HTTP 400 /graph/query)",
  );
  assert.equal(
    result.content[0].text,
    "link needs a kind; got a number; expected kind: fact|statement|decision (HTTP 400 /graph/query)",
  );
});

// A1 reverse: only a non-empty string `error` in the body replaces the form.
// An empty body, a body without one, and an empty string all keep the old
// "HTTP <status> <path>" text byte for byte.
test("(37) a non-2xx answer whose body carries no message keeps the old HTTP form", async (t) => {
  const bodies = [
    ["empty body", new Response("", { status: 400 })],
    ["no error field", jsonResponse({ ok: false }, 400)],
    ["empty error string", jsonResponse({ error: "" }, 400)],
  ];

  for (const [label, response] of bodies) {
    const { host } = boot(t, () => response);
    const result = await host.tools
      .get("quipu_graph_query")
      .execute("call-quiet-error", { node_id: 7 }, undefined, undefined, host.ctx);

    assert.equal(result.details.ok, false, label);
    assert.equal(result.details.status, 400, label);
    assert.equal(result.details.error, "HTTP 400 /graph/query", label);
    assert.equal(result.content[0].text, "HTTP 400 /graph/query", label);
  }
});

// L21-L23 (room-scale review queue): a reviewer working a 20+ candidate queue
// needs to know the loop is not done. The daemon already reports the remaining
// queue in `/summary`'s `totals.pending_reviews`, so a decision result names it
// next to the decided candidate — client-side only, no new endpoint.
test("(38) a quipu_review decision result names the remaining pending count; a list stays as it was", async (t) => {
  const decided = {
    id: 7,
    kind: "fact_revalidation",
    status: "approved",
    provenance: "engram:mnemora-quipu/observation-42",
    payload_json: JSON.stringify({ fact_id: 4, symbol: "promote_candidate", relation: "affects" }),
    decided_at: "2026-12-02T10:00:00.000Z",
    decided_by: "reviewer",
    label: "fact_revalidation",
  };
  const reviewBodies = [];
  const { host } = boot(t, (url, init) => {
    if (url.endsWith("/review")) {
      const body = JSON.parse(init.body);
      reviewBodies.push(body);
      if ((body.action ?? "list") === "list") return jsonResponse(REVIEW_FIXTURE);
      if (body.candidate_id === 404) return jsonResponse({ error: "review candidate 404 not found" }, 404);
      return jsonResponse({ reviewed: 1, candidate: decided });
    }
    if (url.endsWith("/summary")) {
      return jsonResponse({
        scope: "mnemora-quipu",
        totals: { facts: 12, nodes: 34, edges: 56, pending_reviews: 19 },
        last_sync: null,
      });
    }
    return jsonResponse({ ok: true });
  });
  const review = host.tools.get("quipu_review");

  // The description tells a caller the loop stays countable (batching).
  assert.match(review.description, /remaining pending count/i, review.description);

  // PRESERVE: a list result is the daemon's payload, and the list body is the
  // request it always was — no follow-up read rides along.
  const listed = await review.execute("call-list", { action: "list" }, undefined, undefined, host.ctx);
  assert.deepEqual(JSON.parse(listed.content[0].text), REVIEW_FIXTURE);
  assert.deepEqual(reviewBodies.at(-1), { action: "list" });

  const result = await review.execute(
    "call-accept",
    { action: "accept", candidate_id: 7 },
    undefined,
    undefined,
    host.ctx,
  );
  const text = JSON.parse(result.content[0].text);
  assert.deepEqual(reviewBodies.at(-1), { action: "accept", candidate_id: 7 });
  assert.equal(text.reviewed, 1, "the daemon's decision payload is kept");
  assert.equal(text.pending_reviews, 19, "the remaining queue is named");
  assert.equal(text.candidate.provenance, decided.provenance, "the decided candidate keeps its provenance");
  assert.equal(text.candidate.payload_json, decided.payload_json, "and its reason-bearing payload");

  // PRESERVE: a failed decision is that failure, with no queue read behind it.
  const failed = await review.execute("call-accept-missing", { action: "accept", candidate_id: 404 }, undefined, undefined, host.ctx);
  assert.equal(failed.content[0].text, "review candidate 404 not found (HTTP 404 /review)");
  assert.equal(failed.details.data.pending_reviews, undefined);

  // The write's coalesced snapshot refresh lands inside this test, not after it.
  await sleep(WAIT_MS);
});

// v1.5.0 T2 [S2,S4]: `quipu_entity_partners` — "who co-occurs with X" from
// inside the session. The read is the daemon's `/entity/<id>/partners` page, so
// the tool is a thin budget-carrying client plus the node lookup the graph tools
// already use; it adds no surface of its own.
test("(39) quipu_entity_partners reads the page by id and keeps the budget on the wire", async (t) => {
  const { host, calls } = boot(t, partnerRoutes);
  const partners = host.tools.get("quipu_entity_partners");

  const result = await partners.execute(
    "call-partners-id",
    { entity_id: 3, max_bytes: 4096 },
    undefined,
    undefined,
    host.ctx,
  );

  const sent = new URL(calls.at(-1).url);
  assert.equal(calls.at(-1).method, "GET");
  assert.equal(`${sent.pathname}${sent.search}`, "/entity/3/partners?max_bytes=4096");
  assert.equal(result.details.ok, true);
  assert.equal(result.details.data.entity.name, "SQLite");
  assert.equal(result.details.data.count, 2);
  assert.deepEqual(
    result.details.data.partners.map((partner) => [partner.name, partner.cooccurrence_count]),
    [
      ["FTS5", 3],
      ["WAL", 1],
    ],
  );
  assert.equal(result.details.data.truncated, false, "the budget cut nothing");
  assert.equal(
    result.content[0].text,
    JSON.stringify(result.details.data),
    "the budgeted page is the tool's text body",
  );
  assert.equal(calls.length, 1, "an id read needs no resolution call");
});

test("(40) a name resolves through the existing node lookup, and the resolved id is what is read", async (t) => {
  const { host, calls } = boot(t, partnerRoutes);
  const partners = host.tools.get("quipu_entity_partners");

  const result = await partners.execute(
    "call-partners-name",
    { entity: "SQLite", max_bytes: 8192 },
    undefined,
    undefined,
    host.ctx,
  );

  const [lookup, read] = calls.slice(-2).map((call) => new URL(call.url));
  assert.equal(
    `${lookup.pathname}${lookup.search}`,
    "/graph/query?query=SQLite&limit=1",
    "the name travels as the graph tools send it, never as an id",
  );
  assert.equal(
    `${read.pathname}${read.search}`,
    "/entity/1/partners?max_bytes=8192",
    "the partnership read uses the id the lookup answered",
  );
  assert.equal(result.details.ok, true);
  assert.equal(result.details.data.entity.id, 1);

  // A name the daemon cannot resolve is the daemon's own 404, not an invention
  // of the tool: the message and the status reach the caller unchanged.
  const { host: emptyHost, calls: emptyCalls } = boot(t, (url, init) => {
    if (new URL(url).pathname === "/graph/query") {
      return jsonResponse({ error: "node name \"Nope\" not found in scope" }, 404);
    }
    return routes(url, init);
  });
  const missing = await emptyHost.tools
    .get("quipu_entity_partners")
    .execute("call-partners-missing-name", { entity: "Nope" }, undefined, undefined, emptyHost.ctx);
  assert.equal(missing.details.ok, false);
  assert.equal(missing.details.status, 404);
  assert.equal(
    missing.content[0].text,
    "node name \"Nope\" not found in scope (HTTP 404 /graph/query)",
  );
  assert.equal(
    emptyCalls.filter((call) => new URL(call.url).pathname.startsWith("/entity/")).length,
    0,
    "an unresolved name never reads a partnership page",
  );
});

test("(41) an unknown entity is a legible 404 with no offline prefix", async (t) => {
  const { host } = boot(t, partnerRoutes);
  const partners = host.tools.get("quipu_entity_partners");

  const result = await partners.execute(
    "call-partners-404",
    { entity_id: 424242 },
    undefined,
    undefined,
    host.ctx,
  );

  assert.equal(result.details.ok, false);
  assert.equal(result.details.offline, false);
  assert.equal(result.details.status, 404);
  assert.equal(
    result.content[0].text,
    "entity 424242 does not exist in scope mnemora-quipu@0a1b2c3d (HTTP 404 /entity/424242/partners)",
    "the daemon's own message, never dropped and never prefixed as offline",
  );
});

test("(42) a stopped daemon is the one offline failure; a missing argument is not", async (t) => {
  // One host, two daemon states: reachable while the argument check runs, then
  // transport-down. A second `boot()` would stack fetch stubs.
  let down = false;
  const { host, calls } = boot(t, (url, init) => (down ? offlineFetch() : partnerRoutes(url, init)));
  const partners = host.tools.get("quipu_entity_partners");

  // Nothing to read: the tool says so itself, and that is not a transport
  // failure — no offline prefix on a message the daemon never sent.
  const bare = await partners.execute("call-partners-bare", {}, undefined, undefined, host.ctx);
  assert.equal(bare.details.ok, false);
  assert.equal(bare.details.offline, false);
  assert.equal(bare.content[0].text, "entity_id or entity (name) is required");
  assert.equal(calls.length, 0, "a call with nothing to read makes no request");

  down = true;
  const stopped = await partners.execute("call-partners-down", { entity_id: 3 }, undefined, undefined, host.ctx);
  assert.equal(stopped.details.ok, false);
  assert.equal(stopped.details.offline, true);
  assert.equal(stopped.content[0].text, "offline: fetch failed", "the preserve pin: transport down stays offline");
});

// v1.5.x T3 [S4]: `quipu_incident` — the thirteenth tool, and the only one that
// files PRODUCT feedback rather than graph knowledge. The human reports what
// failed, was missing or was confusing; the agent adds the session context the
// CLI cannot see (the tool that failed, the query that answered nothing) and
// nothing else. D15-safe by instruction: the tool files what the human asked to
// file, never on its own initiative.

/** `POST /incident` exactly as the daemon answers it (crates/daemon/src/api.rs). */
function incidentRoutes(url, init) {
  const { pathname } = new URL(url);
  if (pathname !== "/incident") return routes(url, init);
  return jsonResponse({
    scope: "mnemora-quipu@0a1b2c3d",
    incident: {
      id: 7,
      category: "gap",
      status: "open",
      text: "the CLI never told me which scope my search used",
      context_json: {
        tool: "quipu_search",
        query: "pending reviews by kind",
        scope: "mnemora-quipu@0a1b2c3d",
      },
      created_at: "2026-12-05T10:00:00.000Z",
    },
  });
}

test("(43) quipu_incident files the human's report with the session context it can see", async (t) => {
  const { host, calls } = boot(t, incidentRoutes);
  const incident = host.tools.get("quipu_incident");

  const result = await incident.execute(
    "call-incident",
    {
      text: "the CLI never told me which scope my search used",
      category: "gap",
      tool: "quipu_search",
      query: "pending reviews by kind",
    },
    undefined,
    undefined,
    host.ctx,
  );

  assert.equal(calls.at(-1).method, "POST");
  assert.equal(new URL(calls.at(-1).url).pathname, "/incident");
  assert.deepEqual(JSON.parse(calls.at(-1).body), {
    text: "the CLI never told me which scope my search used",
    category: "gap",
    context: { tool: "quipu_search", query: "pending reviews by kind" },
  });

  assert.equal(result.details.ok, true);
  assert.equal(result.details.data.incident.id, 7, "the daemon's stored row is the answer");
  assert.equal(result.details.data.incident.status, "open");
  assert.match(result.content[0].text, /"id":7/);
  assert.equal(
    result.content[0].text,
    JSON.stringify(result.details.data),
    "the row is the tool's text body",
  );

  // The one instruction that makes this tool D15-safe lives in the description
  // the host shows the agent.
  assert.match(incident.description, /human/i);
  assert.match(incident.description, /never on your own initiative/i);

  // A filing with no tool and no query carries no context: the daemon stores
  // the absence, it does not invent a shape.
  const bare = await incident.execute(
    "call-incident-bare",
    { text: "reference docs were missing" },
    undefined,
    undefined,
    host.ctx,
  );
  const body = JSON.parse(calls.at(-1).body);
  assert.deepEqual(body.context, {}, "nothing to attach stays empty");
  assert.equal(body.category, undefined, "the category default belongs to the daemon, once");
  assert.equal(bare.details.ok, true);
});

test("(44) an unknown category keeps the daemon's own message, never offline", async (t) => {
  const { host } = boot(t, (url, init) => {
    if (new URL(url).pathname === "/incident") {
      return jsonResponse({ error: "category must be one of bug|gap|confusion|perf, got \"wish\"" }, 400);
    }
    return routes(url, init);
  });

  const result = await host.tools
    .get("quipu_incident")
    .execute("call-incident-wish", { text: "it broke", category: "wish" }, undefined, undefined, host.ctx);

  assert.equal(result.details.ok, false);
  assert.equal(result.details.offline, false);
  assert.equal(result.details.status, 400);
  assert.equal(
    result.content[0].text,
    "category must be one of bug|gap|confusion|perf, got \"wish\" (HTTP 400 /incident)",
    "the daemon validates the category; the tool never invents a second rule",
  );
});

test("(45) a stopped daemon is the one offline failure when filing an incident", async (t) => {
  const { host } = boot(t, offlineFetch);

  const result = await host.tools
    .get("quipu_incident")
    .execute("call-incident-down", { text: "it broke" }, undefined, undefined, host.ctx);

  assert.equal(result.details.ok, false);
  assert.equal(result.details.offline, true);
  assert.equal(result.content[0].text, "offline: fetch failed");
});
