// Minimal fake pi extension host for node:test.
//
// The real harness is not a local dependency (only `@types/node` is installed),
// so these tests drive the extension through a recording host that mimics the
// documented `ExtensionAPI`/`ExtensionContext` shape: registerTool,
// registerCommand, registerShortcut, on(...) plus the `ctx.ui` widget/status/
// custom surface. `activate()` is called with `host.pi`; tests then invoke the
// recorded callbacks manually.

export const SUMMARY_FIXTURE = Object.freeze({
  scope: "mnemora-quipu",
  totals: { facts: 12, nodes: 34, edges: 56, pending_reviews: 2 },
  last_sync: { at: "2026-12-01T19:00:00Z", age_seconds: 125 },
});

export const REVIEW_FIXTURE = Object.freeze({
  candidates: [
    { id: 5, kind: "identity_merge", status: "pending", label: "rust · cargo" },
    { id: 7, kind: "fact_revalidation", status: "pending", label: "fts5 trigger" },
  ],
});

/** `GET /status` — the frozen daemon health payload (crates/daemon/src/api.rs). */
export const STATUS_FIXTURE = Object.freeze({
  ok: true,
  healthy: true,
  daemon: "mnemora",
  version: "0.1.0",
  port: 7461,
  scope: "mnemora-quipu",
  db_path: "/home/test/.mnemora/mnemora.db",
  uptime: 128,
  migrations_applied: 12,
  jobs: { queued: 0, running: 0, failed: 0 },
  engram: { last_run_at: null },
});

/** The daemon answering, but reporting itself unhealthy. */
export const UNHEALTHY_STATUS_FIXTURE = Object.freeze({ ...STATUS_FIXTURE, healthy: false });

/** `GET /doctor` — eight checks, only db_integrity/migrations can fail. */
export const DOCTOR_FIXTURE = Object.freeze({
  ok: true,
  scope: "mnemora-quipu",
  checks: [
    { name: "db_integrity", status: "ok", detail: "PRAGMA integrity_check returned ok" },
    { name: "migrations", status: "ok", detail: "schema version 12 applied" },
    { name: "stale_lock", status: "ok", detail: "no stale daemon lock" },
    { name: "orphan_refs", status: "ok", detail: "0 orphan references" },
    { name: "stuck_jobs", status: "ok", detail: "no sync job has been running past the window" },
    { name: "engram", status: "ok", detail: "engram answered" },
    { name: "context7", status: "ok", detail: "context7 answered" },
    { name: "disk", status: "ok", detail: "12 GiB free" },
  ],
});

/** Copy of {@link DOCTOR_FIXTURE} with named checks moved: `doctorFixture({ migrations: "fail" })`. */
export function doctorFixture(overrides = {}) {
  const checks = DOCTOR_FIXTURE.checks.map((check) =>
    overrides[check.name] ? { ...check, status: overrides[check.name] } : { ...check },
  );
  return { ok: !checks.some((check) => check.status === "fail"), scope: DOCTOR_FIXTURE.scope, checks };
}

/** A reachable daemon whose graph is still empty (totals at zero, no sync yet). */
export const EMPTY_SUMMARY_FIXTURE = Object.freeze({
  scope: "mnemora-quipu",
  totals: { facts: 0, nodes: 0, edges: 0, pending_reviews: 0 },
  last_sync: null,
});

export function jsonResponse(data, status = 200) {
  return new Response(JSON.stringify(data), {
    status,
    headers: { "content-type": "application/json" },
  });
}

/** Install a recording fetch stub; `t.after` restores the real global. */
export function installFetch(t, handler) {
  const original = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init = {}) => {
    calls.push({
      url: String(url),
      method: String(init.method ?? "GET").toUpperCase(),
      body: init.body,
    });
    return handler(String(url), init);
  };
  if (t && typeof t.after === "function") {
    t.after(() => {
      globalThis.fetch = original;
    });
  }
  return calls;
}

/** A fetch that behaves like a stopped daemon. */
export function offlineFetch() {
  throw new TypeError("fetch failed");
}

export function createFakeTheme() {
  return {
    fg: (_key, text) => text,
    bold: (text) => text,
  };
}

const KEYMAP = {
  "tui.select.up": "\u001b[A",
  "tui.select.down": "\u001b[B",
  "tui.select.confirm": "\r",
  "tui.select.cancel": "\u001b",
};

export function createFakeKeybindings() {
  return { matches: (data, id) => KEYMAP[id] === data };
}

export function key(keybindingId) {
  return KEYMAP[keybindingId];
}

export function createFakeTui() {
  return { requestRender() {}, terminal: { width: 120, height: 40 } };
}

export function createFakeHost() {
  const tools = new Map();
  const commands = new Map();
  const shortcuts = new Map();
  const handlers = new Map();
  const widgetCalls = [];
  const statusCalls = [];
  const widgets = new Map();
  const statuses = new Map();

  const ui = {
    customCalls: [],
    setWidget(id, content, options) {
      widgetCalls.push({ id, content, options });
      if (content === undefined) widgets.delete(id);
      else widgets.set(id, content);
    },
    setStatus(id, value) {
      statusCalls.push({ id, value });
      if (value === undefined) statuses.delete(id);
      else statuses.set(id, value);
    },
    notify() {},
    async custom(factory) {
      ui.customCalls.push(factory);
      return undefined;
    },
  };

  const pi = {
    on(event, handler) {
      const list = handlers.get(event) ?? [];
      list.push(handler);
      handlers.set(event, list);
    },
    registerTool(definition) {
      tools.set(definition.name, definition);
    },
    registerCommand(name, options) {
      commands.set(name, options);
    },
    registerShortcut(shortcut, options) {
      shortcuts.set(shortcut, options);
    },
  };

  const ctx = { ui, hasUI: true, mode: "tui", cwd: process.cwd() };

  return {
    pi,
    ui,
    ctx,
    tools,
    commands,
    shortcuts,
    handlers,
    widgetCalls,
    statusCalls,
    widgets,
    statuses,
    emit(event, payload) {
      const list = handlers.get(event) ?? [];
      return Promise.all(list.map((handler) => handler(payload, ctx)));
    },
    widgetLines(id) {
      return widgets.get(id);
    },
    status(id) {
      return statuses.get(id);
    },
  };
}

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
