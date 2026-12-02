// F5 extension surface (T9): tools, chrome, summary widget, panel, lifecycle.
// Drives the real entry point through tests/host.mjs — no pi SDK needed.

import test from "node:test";
import assert from "node:assert/strict";

import activate from "../src/main.js";
import { WIDGET_ID, STATUS_ID } from "../src/widget.js";
import {
  SUMMARY_FIXTURE,
  REVIEW_FIXTURE,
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
  if (url.endsWith("/review")) return jsonResponse(REVIEW_FIXTURE);
  return jsonResponse({ ok: true, url, method: init?.method ?? "GET" });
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

test("(2) session_start renders a totals-only widget from /summary", async (t) => {
  const { host, calls } = boot(t);
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);

  assert.ok(calls.some((call) => call.url.endsWith("/summary")), "summary fetched");

  const lines = host.widgetLines(WIDGET_ID);
  assert.ok(Array.isArray(lines) && lines.length > 0, "widget rendered");
  const text = lines.join("\n");
  assert.ok(!/capture/i.test(text), `no per-call data in widget: ${text}`);
  assert.ok(/facts 12/.test(text), text);
  assert.ok(/nodes 34/.test(text), text);
  assert.ok(/edges 56/.test(text), text);
  assert.ok(/review 2 pending/.test(text), text);
  assert.ok(/sync 2m ago/.test(text), text);
  assert.equal(host.status(STATUS_ID), "quipu · online");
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
  const { host } = boot(t);
  await host.emit("session_start", { reason: "startup" });
  await sleep(WAIT_MS);
  assert.ok(host.widgetLines(WIDGET_ID), "widget was rendered before shutdown");

  await host.emit("session_shutdown", { reason: "quit" });

  const lastWidget = host.widgetCalls.at(-1);
  assert.equal(lastWidget.id, WIDGET_ID);
  assert.equal(lastWidget.content, undefined);
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
  assert.equal(host.status(STATUS_ID), "quipu · offline");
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
  assert.equal(host.status(STATUS_ID), "quipu · offline");
  assert.equal(host.widgetLines(WIDGET_ID), undefined);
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
