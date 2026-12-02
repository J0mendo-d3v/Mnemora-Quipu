// Daemon HTTP client: endpoint map, JSON safety, graceful offline.

import test from "node:test";
import assert from "node:assert/strict";

import { createDaemonClient, ENDPOINTS } from "../src/daemon.js";
import { SUMMARY_FIXTURE, jsonResponse, installFetch, offlineFetch } from "./host.mjs";

function client(t, handler) {
  const calls = installFetch(t, handler);
  return { daemon: createDaemonClient({ baseUrl: "http://127.0.0.1:7461" }), calls };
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
    status: "/status",
  });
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
