// MCP stdio surface (D1): JSON-RPC 2.0 frames over stdin/stdout, same daemon.

import test from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";

import { createServer, startStdio } from "../src/mcp.js";
import { createDaemonClient } from "../src/daemon.js";
import {
  SUMMARY_FIXTURE,
  jsonResponse,
  installFetch,
  offlineFetch,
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

const CAPTURE_FIXTURE = {
  fact_id: 42,
  class: "complementary",
  created: true,
  counts_written: { facts: 1, nodes: 2 },
  dedup_outcome: "created",
  bridge_edges: 0,
};

function boot(t, handler = () => jsonResponse(CAPTURE_FIXTURE)) {
  installFetch(t, handler);
  const client = createDaemonClient({ baseUrl: "http://127.0.0.1:7461" });
  return createServer({ client });
}

test("initialize negotiates the protocol and identifies the server", (t) => {
  const server = boot(t);
  const response = server.handle({
    jsonrpc: "2.0",
    id: 1,
    method: "initialize",
    params: { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "test" } },
  });
  assert.equal(response.jsonrpc, "2.0");
  assert.equal(response.id, 1);
  assert.equal(response.result.protocolVersion, "2024-11-05");
  assert.equal(response.result.serverInfo.name, "mnemora-quipu");
  assert.ok(response.result.capabilities.tools);
});

test("notifications/initialized produces no response frame", (t) => {
  const server = boot(t);
  assert.equal(server.handle({ jsonrpc: "2.0", method: "notifications/initialized" }), null);
});

test("tools/list exposes the same thirteen tools with JSON schemas", (t) => {
  const server = boot(t);
  const response = server.handle({ jsonrpc: "2.0", id: 2, method: "tools/list" });
  const names = response.result.tools.map((tool) => tool.name);
  assert.deepEqual(names, TOOL_NAMES);
  for (const tool of response.result.tools) {
    assert.ok(tool.description.length > 0, tool.name);
    assert.equal(tool.inputSchema.type, "object", tool.name);
  }
});

test("tools/call reaches quipu_entity_partners through the same daemon client", async (t) => {
  const server = boot(t, (url) =>
    jsonResponse({
      scope: "mnemora-quipu@0a1b2c3d",
      entity: { id: 3, name: "SQLite" },
      count: 1,
      partners: [{ id: 4, name: "FTS5", cooccurrence_count: 3 }],
      truncated: false,
      max_rows: 25,
      max_bytes: 8192,
      url,
    }),
  );
  const response = await server.handle({
    jsonrpc: "2.0",
    id: 7,
    method: "tools/call",
    params: { name: "quipu_entity_partners", arguments: { entity_id: 3 } },
  });
  assert.equal(response.result.isError, undefined);
  const page = JSON.parse(response.result.content[0].text);
  assert.equal(page.entity.name, "SQLite");
  assert.equal(page.partners[0].name, "FTS5");
  assert.match(page.url, /\/entity\/3\/partners$/);
});

test("tools/call proxies to the same daemon client", async (t) => {
  const server = boot(t);
  const response = await server.handle({
    jsonrpc: "2.0",
    id: 3,
    method: "tools/call",
    params: { name: "quipu_capture", arguments: { text: "fts5 prefix index" } },
  });
  assert.equal(response.result.isError, undefined);
  const text = response.result.content[0].text;
  assert.match(text, /"fact_id":42/);
});

test("tools/call reports daemon failure as isError, not a JSON-RPC error", async (t) => {
  const server = boot(t, offlineFetch);
  const response = await server.handle({
    jsonrpc: "2.0",
    id: 4,
    method: "tools/call",
    params: { name: "quipu_brief", arguments: {} },
  });
  assert.equal(response.result.isError, true);
  assert.match(response.result.content[0].text, /offline/i);
});

test("unknown method and unknown tool answer with JSON-RPC errors", async (t) => {
  const server = boot(t, () => jsonResponse(SUMMARY_FIXTURE));
  const method = server.handle({ jsonrpc: "2.0", id: 5, method: "nope" });
  assert.equal(method.error.code, -32601);

  const tool = await server.handle({
    jsonrpc: "2.0",
    id: 6,
    method: "tools/call",
    params: { name: "quipu_missing", arguments: {} },
  });
  assert.equal(tool.error.code, -32602);
});

test("startStdio answers one newline-delimited frame at a time", async (t) => {
  installFetch(t, () => jsonResponse(SUMMARY_FIXTURE));
  const input = new PassThrough();
  const output = new PassThrough();
  const frames = [];
  const twoFrames = new Promise((resolve) => {
    output.on("data", (chunk) => {
      frames.push(...String(chunk).split("\n").filter(Boolean));
      if (frames.length >= 2) resolve();
    });
  });

  startStdio({ client: createDaemonClient({ baseUrl: "http://127.0.0.1:7461" }), input, output });
  input.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} })}\n`);
  input.write("this is not json\n");
  input.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
  await twoFrames;

  assert.equal(frames.length, 2, "notification stays silent");
  const byId = new Map(frames.map((frame) => [JSON.parse(frame).id, JSON.parse(frame)]));
  assert.equal(byId.get(1).result.serverInfo.name, "mnemora-quipu");
  assert.equal(byId.get(null).error.code, -32700);
});
