// Daemon HTTP client: endpoint map, JSON safety, graceful offline.

import test from "node:test";
import assert from "node:assert/strict";

import { createDaemonClient, ENDPOINTS, TIMEOUTS } from "../src/daemon.js";
import {
  SUMMARY_FIXTURE,
  STATUS_FIXTURE,
  UNHEALTHY_STATUS_FIXTURE,
  jsonResponse,
  installFetch,
  offlineFetch,
  doctorFixture,
} from "./host.mjs";

function client(t, handler) {
  const calls = installFetch(t, handler);
  return { daemon: createDaemonClient({ baseUrl: "http://127.0.0.1:7461" }), calls };
}

/**
 * A request that never answers on its own: it rejects with the abort reason
 * once the client's budget expires, which is what a busy daemon looks like.
 * Every abort is appended to `order` so a test can assert which budget ran out
 * first without sleeping for the shipped default.
 */
function hangUntilAbort(order = []) {
  return (url, init) =>
    new Promise((_resolve, reject) => {
      init.signal.addEventListener(
        "abort",
        () => {
          order.push(new URL(String(url)).pathname);
          reject(init.signal.reason);
        },
        { once: true },
      );
    });
}

test("summary returns the parsed payload with the documented endpoint map", async (t) => {
  const { daemon, calls } = client(t, () => jsonResponse(SUMMARY_FIXTURE));
  const result = await daemon.summary();
  assert.equal(result.ok, true);
  assert.deepEqual(result.data, SUMMARY_FIXTURE);
  assert.equal(calls[0].url, "http://127.0.0.1:7461/summary");
  assert.equal(calls[0].method, "GET");
  assert.deepEqual(ENDPOINTS, {
    summary: "/summary",
    capture: "/capture",
    link: "/link",
    search: "/search",
    trace: "/trace/{id}",
    graphQuery: "/graph/query",
    sync: "/sync",
    review: "/review",
    incident: "/incident",
    status: "/status",
    doctor: "/doctor",
    scope: "/scope",
    decisions: "/decisions",
    entityPartners: "/entity/{id}/partners",
  });
});

test("a session scope rides GET queries and POST bodies, and an explicit scope wins", async (t) => {
  const { daemon, calls } = client(t, () => jsonResponse({ ok: true }));
  const SCOPE = "other-project@1a2b3c4d";
  daemon.setScope(SCOPE);

  // One choke point: a GET carries `scope=` in its query, a POST in its body.
  await daemon.search({ query: "fts5 edge", limit: 5 });
  const search = new URL(calls.at(-1).url);
  assert.equal(search.pathname, "/search");
  assert.equal(search.searchParams.get("scope"), SCOPE);
  assert.equal(search.searchParams.get("limit"), "5");

  await daemon.capture({ text: "hello" });
  assert.equal(calls.at(-1).method, "POST");
  assert.deepEqual(JSON.parse(calls.at(-1).body), { text: "hello", scope: SCOPE });

  await daemon.graphQuery({ node_id: 7, depth: 2 });
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), SCOPE);

  // The caller stays the owner of its own scope name.
  await daemon.trace(7, { max_bytes: 1024, scope: "explicit-zone@aabbccdd" });
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), "explicit-zone@aabbccdd");
  await daemon.capture({ text: "hello", scope: "explicit-zone@aabbccdd" });
  assert.deepEqual(JSON.parse(calls.at(-1).body), { text: "hello", scope: "explicit-zone@aabbccdd" });

  // The brief and the status answer for the caller's project too: their daemon
  // handlers resolve the same named scope, so the session scope rides the GET.
  await daemon.summary();
  assert.equal(new URL(calls.at(-1).url).pathname, "/summary");
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), SCOPE);
  await daemon.status();
  assert.equal(new URL(calls.at(-1).url).pathname, "/status");
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), SCOPE);

  // The caller stays the owner of its own scope name there as well.
  await daemon.summary({ scope: "explicit-zone@aabbccdd" });
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), "explicit-zone@aabbccdd");
  await daemon.status({ scope: "explicit-zone@aabbccdd" });
  assert.equal(new URL(calls.at(-1).url).searchParams.get("scope"), "explicit-zone@aabbccdd");

  // `/doctor` answers for the daemon itself (api.rs `doctor` uses its own scope),
  // so it keeps today's URL.
  await daemon.doctor();
  assert.equal(new URL(calls.at(-1).url).search, "");

  // No resolved scope → today's bytes, exactly (a failed resolution fails open).
  daemon.setScope(undefined);
  await daemon.search({ query: "fts5 edge", limit: 5 });
  assert.equal(new URL(calls.at(-1).url).search, "?query=fts5+edge&limit=5");
  await daemon.summary();
  assert.equal(new URL(calls.at(-1).url).search, "", "an unscoped brief keeps the unnamed URL");
  await daemon.status();
  assert.equal(new URL(calls.at(-1).url).search, "", "an unscoped status keeps the unnamed URL");
  await daemon.capture({ text: "hello" });
  assert.deepEqual(JSON.parse(calls.at(-1).body), { text: "hello" });
});

test("resolving a root is one read-only /scope call that never names a scope itself", async (t) => {
  const { daemon, calls } = client(t, () =>
    jsonResponse({ scope: "repo@deadbeef", root: "/tmp/repo" }),
  );
  daemon.setScope("stale-project@11223344");

  const result = await daemon.resolveScope("/tmp/repo");

  assert.equal(result.ok, true);
  assert.deepEqual(result.data, { scope: "repo@deadbeef", root: "/tmp/repo" });
  assert.equal(calls.length, 1, "one probe, nothing else");
  const sent = new URL(calls[0].url);
  assert.equal(sent.pathname, "/scope");
  assert.equal(sent.searchParams.get("root"), "/tmp/repo");
  assert.deepEqual([...sent.searchParams.keys()], ["root"], "the probe names only the root");
  assert.equal(calls[0].method, "GET");
  assert.equal(calls[0].body, undefined, "resolving writes nothing");

  // A failed resolution is reported, never thrown; the caller decides what to store.
  const failing = createDaemonClient({
    baseUrl: "http://127.0.0.1:7461",
    fetchImpl: () => jsonResponse({ error: "root is required" }, 400),
  });
  const rejected = await failing.resolveScope("/nope");
  assert.equal(rejected.ok, false);
  assert.equal(rejected.status, 400);
  assert.equal(rejected.data.error, "root is required");
});

test("the decision briefing is one GET carrying the session scope and its budget", async (t) => {
  const { daemon, calls } = client(t, () =>
    jsonResponse({ scope: "repo@deadbeef", count: 1, facts: [{ id: 4, class: "marks", text: "one fact" }], truncated: false }),
  );
  daemon.setScope("repo@deadbeef");

  const result = await daemon.decisions({ max_bytes: 1200 });

  assert.equal(result.ok, true);
  assert.equal(result.data.count, 1);
  assert.equal(calls.length, 1, "one read, nothing else");
  const sent = new URL(calls[0].url);
  assert.equal(sent.pathname, "/decisions");
  assert.equal(sent.searchParams.get("scope"), "repo@deadbeef");
  assert.equal(sent.searchParams.get("max_bytes"), "1200");
  assert.deepEqual([...sent.searchParams.keys()], ["max_bytes", "scope"], "only the budget and the scope");
  assert.equal(calls[0].method, "GET");
});

test("a stopped daemon is reported as offline and never throws", async (t) => {
  const { daemon } = client(t, offlineFetch);
  const result = await daemon.summary();
  assert.equal(result.ok, false);
  assert.equal(result.offline, true);
  assert.match(result.error, /fetch failed/);
});

test("HTTP errors are failures but not offline", async (t) => {
  const { daemon } = client(t, () => jsonResponse({ error: "boom" }, 500));
  const result = await daemon.status();
  assert.equal(result.ok, false);
  assert.equal(result.offline, false);
  assert.match(result.error, /500/);
});

test("non-JSON bodies are failures, not exceptions", async (t) => {
  const { daemon } = client(t, () => new Response("<html>nope</html>", { status: 200 }));
  const result = await daemon.status();
  assert.equal(result.ok, false);
  assert.equal(result.offline, false);
  assert.match(result.error, /JSON/i);
});

test("reading tools encode query parameters and ids", async (t) => {
  const { daemon, calls } = client(t, () => jsonResponse({ rows: [] }));
  await daemon.search({ query: "fts5 edge", kinds: ["fact", "node"], limit: 5, max_bytes: 8192 });
  await daemon.trace(42);
  await daemon.graphQuery({ node_id: 7, depth: 2 });

  const [search, trace, graph] = calls.map((call) => new URL(call.url));
  assert.equal(search.pathname, "/search");
  assert.equal(search.searchParams.get("query"), "fts5 edge");
  assert.equal(search.searchParams.get("kinds"), "fact,node");
  assert.equal(search.searchParams.get("limit"), "5");
  assert.equal(search.searchParams.get("max_bytes"), "8192");
  assert.equal(trace.pathname, "/trace/42");
  assert.equal(graph.pathname, "/graph/query");
  assert.equal(graph.searchParams.get("node_id"), "7");
  assert.equal(graph.searchParams.get("depth"), "2");
});

test("write tools post JSON bodies", async (t) => {
  const { daemon, calls } = client(t, () => jsonResponse({ fact_id: 1 }));
  await daemon.capture({ text: "hello", why: "test" });
  assert.equal(calls[0].method, "POST");
  assert.equal(calls[0].url, "http://127.0.0.1:7461/capture");
  assert.deepEqual(JSON.parse(calls[0].body), { text: "hello", why: "test" });
});

test("client health starts unknown and a clean /status answers ok", async (t) => {
  const { daemon } = client(t, (url) =>
    url.endsWith("/status") ? jsonResponse(STATUS_FIXTURE) : jsonResponse({}),
  );

  assert.deepEqual(daemon.health(), { state: "unknown", reasons: [], lastError: null });

  await daemon.status();
  assert.deepEqual(daemon.health(), { state: "ok", reasons: [], lastError: null });
});

test("an unhealthy /status is degraded and invents no reason", async (t) => {
  const { daemon } = client(t, () => jsonResponse(UNHEALTHY_STATUS_FIXTURE));

  await daemon.status();
  const health = daemon.health();
  assert.equal(health.state, "degraded");
  assert.deepEqual(health.reasons, []);
  assert.equal(health.lastError.kind, "status");
  assert.equal(typeof health.lastError.at, "number");
});

test("a failing doctor check names itself; a warn-only doctor degrades; a clean doctor clears it", async (t) => {
  let doctor = doctorFixture({ migrations: "fail", context7: "warn" });
  const { daemon } = client(t, (url) =>
    url.endsWith("/doctor") ? jsonResponse(doctor) : jsonResponse(STATUS_FIXTURE),
  );

  await daemon.status();
  assert.equal(daemon.health().state, "ok", "status alone is clean");

  await daemon.doctor();
  assert.equal(daemon.health().state, "degraded");
  assert.deepEqual(daemon.health().reasons, ["migrations", "context7"]);
  assert.equal(daemon.health().lastError.kind, "doctor");

  doctor = doctorFixture({ context7: "warn" });
  await daemon.doctor();
  assert.equal(daemon.health().state, "degraded", "a warn degrades when the doctor was asked");
  assert.deepEqual(daemon.health().reasons, ["context7"]);

  doctor = doctorFixture();
  await daemon.doctor();
  assert.deepEqual(daemon.health(), { state: "ok", reasons: [], lastError: null });
});

test("the shipped budgets keep cheap probes at 2s and give /sync 60s to finish", () => {
  assert.deepEqual(
    { ...TIMEOUTS },
    { probeMs: 2000, syncMs: 60000, doctorMs: 65000 },
    "the daemon's own engram/context7 probes can each take 30s, so /doctor gets room too",
  );
});

test("sync and doctor wait on their own long budget; the cheap probes keep the short one", async (t) => {
  const order = [];
  installFetch(t, hangUntilAbort(order));
  const daemon = createDaemonClient({
    baseUrl: "http://127.0.0.1:7461",
    timeoutMs: 50,
    syncTimeoutMs: 400,
    doctorTimeoutMs: 800,
  });

  const [status, sync, doctor] = await Promise.all([
    daemon.status(),
    daemon.sync({ mode: "full" }),
    daemon.doctor(),
  ]);

  assert.deepEqual(order, ["/status", "/sync", "/doctor"], "each endpoint ran out of its own budget");
  assert.match(status.error, /timeout after 50ms/);
  assert.match(sync.error, /timeout after 400ms/, "sync never runs on the 2000ms probe budget");
  assert.match(doctor.error, /timeout after 800ms/);
});

test("a per-request budget overrides the endpoint default", async (t) => {
  const order = [];
  installFetch(t, hangUntilAbort(order));
  const daemon = createDaemonClient({ baseUrl: "http://127.0.0.1:7461", syncTimeoutMs: 400 });

  const result = await daemon.request("POST", ENDPOINTS.sync, { body: {}, timeoutMs: 25 });

  assert.match(result.error, /timeout after 25ms/);
});

test("a timeout is not offline: it keeps the health state and says the daemon may still be working", async (t) => {
  const hang = hangUntilAbort();
  let slow = false;
  installFetch(t, (url, init) => (slow ? hang(url, init) : jsonResponse(STATUS_FIXTURE)));
  const daemon = createDaemonClient({ baseUrl: "http://127.0.0.1:7461", timeoutMs: 20, syncTimeoutMs: 30 });

  slow = true;
  const cold = await daemon.sync({ mode: "full" });
  assert.equal(cold.ok, false);
  assert.equal(cold.offline, false, "a timeout never claims the daemon is offline");
  assert.equal(cold.timeout, true);
  assert.match(cold.error, /^timeout after 30ms — daemon may still be working/);
  assert.match(cold.error, /\/quipu doctor|quipu_brief/);
  assert.deepEqual(daemon.health(), { state: "unknown", reasons: [], lastError: null }, "nothing was learned");

  slow = false;
  await daemon.status();
  assert.deepEqual(daemon.health(), { state: "ok", reasons: [], lastError: null });

  slow = true;
  await daemon.sync({ mode: "full" });
  assert.deepEqual(
    daemon.health(),
    { state: "ok", reasons: [], lastError: null },
    "a slow sync leaves the last known health untouched",
  );
});

test("a refused connection is still offline, not a timeout", async (t) => {
  installFetch(t, () => {
    const error = new TypeError("fetch failed");
    error.cause = { code: "ECONNREFUSED" };
    throw error;
  });
  const daemon = createDaemonClient({ baseUrl: "http://127.0.0.1:7461" });

  const result = await daemon.sync({});

  assert.equal(result.ok, false);
  assert.equal(result.offline, true);
  assert.ok(!result.timeout, "a connection refusal is not a timeout");
  assert.match(result.error, /fetch failed/);
  assert.equal(daemon.health().state, "offline");
  assert.equal(daemon.health().lastError.kind, "offline");
});

test("a transport failure is offline and remembers when it broke until the daemon answers again", async (t) => {
  let down = true;
  const { daemon } = client(t, (url) => {
    if (down) throw new TypeError("fetch failed");
    return jsonResponse(url.endsWith("/status") ? STATUS_FIXTURE : SUMMARY_FIXTURE);
  });

  const failed = await daemon.summary();
  assert.equal(failed.ok, false);
  assert.equal(failed.offline, true);

  const offline = daemon.health();
  assert.equal(offline.state, "offline");
  assert.equal(offline.lastError.kind, "offline");
  assert.match(offline.lastError.message, /fetch failed/);
  const at = offline.lastError.at;

  await daemon.summary();
  assert.equal(daemon.health().lastError.at, at, "the break time survives repeated failures");

  down = false;
  await daemon.status();
  await daemon.summary();
  assert.deepEqual(daemon.health(), { state: "ok", reasons: [], lastError: null });
});
