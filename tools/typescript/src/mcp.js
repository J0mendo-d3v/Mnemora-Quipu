// MCP stdio server (D1/D20): the same thirteen tools over JSON-RPC 2.0,
// newline-delimited messages on stdin/stdout. No dependencies: the daemon
// client and the tool registry are the only collaborators, so an external
// agent sees exactly what the pi extension sees.

import { createInterface } from "node:readline";

import { createDaemonClient } from "./daemon.js";
import { buildTools } from "./tools.js";

const PROTOCOL_VERSION = "2024-11-05";
const SERVER_INFO = Object.freeze({ name: "mnemora-quipu", version: "0.1.0" });

function resultResponse(id, result) {
  return { jsonrpc: "2.0", id, result };
}

function errorResponse(id, code, message) {
  return { jsonrpc: "2.0", id, error: { code, message } };
}

function toMCPTool(tool) {
  return { name: tool.name, description: tool.description, inputSchema: tool.parameters };
}

/**
 * JSON-RPC dispatcher. Returns `null` for notifications and a promise only for
 * `tools/call` (everything else is synchronous).
 *
 * @param {{ client?: import("./daemon.js").DaemonClient, tools?: Array<Record<string, any>> }} [options]
 */
export function createServer(options = {}) {
  const client = options.client ?? createDaemonClient();
  const toolList = options.tools ?? buildTools({ client });
  const byName = new Map(toolList.map((tool) => [tool.name, tool]));

  return {
    handle(message) {
      if (!message || typeof message !== "object" || typeof message.method !== "string") {
        return errorResponse(message?.id ?? null, -32600, "invalid request");
      }

      const { id, method, params } = message;
      const isNotification = id === undefined || id === null;

      switch (method) {
        case "initialize":
          return resultResponse(id, {
            protocolVersion: params?.protocolVersion ?? PROTOCOL_VERSION,
            capabilities: { tools: {} },
            serverInfo: SERVER_INFO,
          });
        case "ping":
          return resultResponse(id, {});
        case "tools/list":
          return resultResponse(id, { tools: toolList.map(toMCPTool) });
        case "tools/call": {
          const tool = byName.get(params?.name);
          if (!tool) return errorResponse(id, -32602, `unknown tool: ${params?.name}`);
          const toolCallId = `mcp-${id ?? "notification"}`;
          return tool.execute(toolCallId, params?.arguments ?? {}).then((result) => {
            const failed = result?.details?.ok === false;
            return resultResponse(id, {
              content: result?.content ?? [],
              ...(failed ? { isError: true } : {}),
            });
          });
        }
        case "notifications/initialized":
        case "notifications/cancelled":
          return null;
        default:
          return isNotification ? null : errorResponse(id, -32601, `unknown method: ${method}`);
      }
    },
  };
}

/**
 * Serve MCP over a stdio stream pair (the `mnemora-quipu-mcp` bin).
 *
 * @param {{ client?: import("./daemon.js").DaemonClient, input?: NodeJS.ReadableStream, output?: NodeJS.WritableStream }} [options]
 */
export function startStdio(options = {}) {
  const input = options.input ?? process.stdin;
  const output = options.output ?? process.stdout;
  const server = createServer({ client: options.client });
  const lines = createInterface({ input });

  lines.on("line", (line) => {
    const frame = line.trim();
    if (!frame) return;
    let message;
    try {
      message = JSON.parse(frame);
    } catch {
      output.write(`${JSON.stringify(errorResponse(null, -32700, "parse error"))}\n`);
      return;
    }
    Promise.resolve(server.handle(message))
      .then((response) => {
        if (response) output.write(`${JSON.stringify(response)}\n`);
      })
      .catch((error) => {
        output.write(
          `${JSON.stringify(errorResponse(message?.id ?? null, -32603, error?.message ?? "internal error"))}\n`,
        );
      });
  });

  return { server, close: () => lines.close() };
}
