// The thirteen quipu tools (docs/plan.md §5, D28-P3 minimal surface).
//
// Every reading tool previews first (ids + totals) and leaves detail to a
// second call (D28-P1); budgeted tools advertise the D28-P5 byte ceiling so
// the daemon can truncate UTF-8-safely at the same number. Each definition
// carries the D19a chrome renderers and forwards successful writes to the
// widget refresh hook.

import { callRenderer, resultRenderer } from "./chrome.js";

/** Default byte budget per reading tool (D28-P5). */
export const BUDGET_DEFAULT = 8192;

const BUDGET = Object.freeze({
  type: "integer",
  minimum: 1,
  default: BUDGET_DEFAULT,
  description: "Response byte budget (D28-P5).",
});

const str = (description) => ({ type: "string", description });
const int = (description) => ({ type: "integer", description });
const strings = (description) => ({ type: "array", items: { type: "string" }, description });

/**
 * The standard scope argument (unit P1): a caller-named scope always wins, and
 * an unnamed call is served for the session/project scope the client merges at
 * its single choke point or — with nothing resolved — the daemon's own scope.
 * The old text claimed the canonical scope outright, which stopped being true
 * when brief and status started honouring a named one.
 */
const SCOPE = Object.freeze({
  type: "string",
  description: "Scope id; defaults to the session/project scope or the daemon's canonical scope.",
});

const params = (properties, required) => ({
  type: "object",
  properties,
  ...(required ? { required } : {}),
  additionalProperties: false,
});

const BRIDGE_RELATIONS = ["justifies", "affects", "implemented_as", "observed_in"];

/** Text for one failed call: only an unreachable daemon is offline. */
function failureText(response) {
  return response.offline === true ? `offline: ${response.error}` : response.error;
}

/**
 * `quipu_review`'s call: a decision also answers how many candidates still wait,
 * so a reviewer working a 20+ queue knows the loop is not done.
 *
 * The daemon's decision arm answers the decided candidate only (`reviewed` +
 * `candidate`, crates/daemon/src/api.rs `review`); the remaining queue is what it
 * already reports as `/summary`'s `totals.pending_reviews` (R5/S13). The count is
 * composed here, client-side, and only when the decision succeeded: a list, a
 * failed decision and a daemon that cannot answer the follow-up all keep the
 * daemon's payload exactly as it came.
 */
async function reviewCall(client, args) {
  const response = await client.review(args);
  const deciding = (args.action ?? "list") !== "list";
  if (!response.ok || !deciding) return response;
  const summary = await client.summary();
  const pending = summary.ok ? summary.data?.totals?.pending_reviews : undefined;
  if (typeof pending !== "number") return response;
  return { ...response, data: { ...(response.data ?? {}), pending_reviews: pending } };
}

/**
 * `/graph/query` parameters, shared by the two tools that read it.
 *
 * The daemon resolves by id whenever `node_id`/`node` arrives and by name only
 * through `query` (crates/daemon/src/api.rs `graph_query`); `q` is not part of
 * that endpoint, so a name must travel as `query`. A name lookup therefore
 * drops any `node_id` from the argument bag instead of letting it win, and the
 * budget/depth/limit knobs pass through untouched.
 */
function graphQueryArgs(args = {}) {
  const named = typeof args.query === "string" && args.query.length > 0;
  return {
    query: named ? args.query : undefined,
    node_id: named ? undefined : args.node_id,
    path: args.path,
    relation: args.relation,
    depth: args.depth,
    limit: args.limit,
    max_bytes: args.max_bytes,
  };
}

/**
 * `quipu_entity_partners` — "who co-occurs with X" (round v1.5.0, T2 [S2]).
 *
 * An id reads the daemon's page directly. A name is resolved through the ONE
 * node lookup the graph tools already use (`/graph/query?query=`, the daemon's
 * `normalize_node_name` + `mq_nodes` resolution), and the `node_id` that lookup
 * answers is what the partnership read is asked for — no second resolution rule
 * is invented here, and a name the daemon cannot resolve is its own 404, returned
 * unchanged (never retried against the page as a name).
 *
 * A call with neither form fails locally, before any request: that message is
 * the client's, so it carries no offline prefix.
 */
async function entityPartnersCall(client, args = {}) {
  const query = { max_bytes: args.max_bytes, scope: args.scope };
  if (typeof args.entity_id === "number") return client.entityPartners(args.entity_id, query);
  const name = typeof args.entity === "string" ? args.entity.trim() : "";
  if (name.length === 0) {
    return { ok: false, offline: false, error: "entity_id or entity (name) is required" };
  }
  const resolved = await client.graphQuery({ query: name, limit: 1, scope: args.scope });
  if (!resolved.ok) return resolved;
  const nodeId = resolved.data?.node_id;
  if (typeof nodeId !== "number") {
    return { ok: false, offline: false, error: `entity ${JSON.stringify(name)} not found in scope` };
  }
  return client.entityPartners(nodeId, query);
}

export const TOOL_SPECS = [
  {
    name: "quipu_brief",
    label: "Quipu Brief",
    description:
      "Scope brief: graph totals, freshness and pending reviews (count per kind). No raw content.",
    // `scope` needs no extra wiring: the args bag IS the `/summary` query, and
    // the client merges the session scope only when none was named.
    parameters: params({ scope: SCOPE, max_bytes: BUDGET }),
    run: (client, args) => client.summary(args),
  },
  {
    name: "quipu_capture",
    label: "Quipu Capture",
    description: "Capture one curated fact with Why/Where evidence. Dedupes by content hash.",
    parameters: params(
      {
        text: str("The fact, as one sentence."),
        why: str("Why it matters (capture metadata)."),
        where: str("Where it came from (path, doc section, session)."),
        evidence: strings("Evidence refs: source locators or Engram observation ids."),
        operation_id: str("Idempotency key; retrying the same id never duplicates."),
        scope: SCOPE,
      },
      ["text"],
    ),
    write: true,
    run: (client, args) => client.capture(args),
  },
  {
    name: "quipu_link",
    label: "Quipu Link",
    // Symbol ends resolve by qualified name on the daemon (D-S1/D-S2); the id
    // keys of each end stay exactly as they were.
    description:
      "Author one bridge edge between knowledge and code (sole bridge author). " +
      "A code symbol end resolves by qualified name (source_symbol/target_symbol).",
    parameters: params(
      {
        source_id: int("Source node id."),
        source_symbol: str("Source code symbol by qualified name (e.g. plan_sync or Request.query)."),
        target_id: int("Target node id."),
        target_symbol: str("Target code symbol by qualified name (e.g. plan_sync or Request.query)."),
        relation: { type: "string", enum: BRIDGE_RELATIONS, description: "Frozen bridge vocabulary." },
        justification: str("Why the edge holds."),
        scope: SCOPE,
      },
      ["relation"],
    ),
    write: true,
    run: (client, args) => client.link(args),
  },
  {
    name: "quipu_search",
    label: "Quipu Search",
    description: "Lexical+graph preview search: ids, labels, scores. Fetch detail by id.",
    parameters: params(
      {
        query: str("Search terms (FTS5)."),
        kinds: {
          type: "array",
          items: { type: "string", enum: ["fact", "node", "edge"] },
          description: "Restrict to these kinds.",
        },
        limit: int("Max preview rows."),
        scope: SCOPE,
        max_bytes: BUDGET,
      },
      ["query"],
    ),
    run: (client, args) => client.search(args),
  },
  {
    name: "quipu_graph_query",
    label: "Quipu Graph Query",
    description: "Bounded graph traversal from a node; returns neighbour ids and edge kinds.",
    parameters: params({
      node_id: int("Start node id."),
      query: str("Node name lookup instead of an id."),
      relation: str("Only these relations."),
      depth: int("Traversal depth (cap 1000 nodes, D13)."),
      limit: int("Max rows."),
      max_bytes: BUDGET,
    }),
    run: (client, args) => client.graphQuery(graphQueryArgs(args)),
  },
  {
    name: "quipu_entity_partners",
    label: "Quipu Entity Partners",
    description:
      "Who co-occurs with one entity: partner names and co-occurrence counts, best first, " +
      "budgeted and truncated-flagged. A name resolves through the graph node lookup; " +
      "an entity this scope never saw is a legible 404.",
    parameters: params({
      entity_id: int("Entity node id."),
      entity: str("Entity name (resolved through the graph node lookup)."),
      scope: SCOPE,
      max_bytes: BUDGET,
    }),
    run: (client, args) => entityPartnersCall(client, args),
  },
  {
    name: "quipu_trace",
    label: "Quipu Trace",
    description: "Full provenance chain and freshness verdict for one fact id.",
    parameters: params(
      {
        fact_id: int("Fact id to trace."),
        scope: SCOPE,
        max_bytes: BUDGET,
      },
      ["fact_id"],
    ),
    // `scope` rides the query (the daemon's `scope_for` reads `scope` on a GET);
    // the client drops an undefined key, so an unscoped call keeps today's URL.
    run: (client, args) => client.trace(args.fact_id, { max_bytes: args.max_bytes, scope: args.scope }),
  },
  {
    name: "quipu_review",
    label: "Quipu Review",
    description:
      "List typed review candidates (never auto-merges); status defaults to pending. " +
      "A decision result names the remaining pending count, so a batch stays countable.",
    // The args bag IS the `/review` body (`client.review(args)`), so `kind` and
    // `status` travel to the daemon's list filter exactly as given (R3/S11).
    parameters: params({
      action: {
        type: "string",
        enum: ["list", "accept", "reject"],
        default: "list",
        description: "Queue action.",
      },
      status: {
        type: "string",
        enum: ["pending", "approved", "rejected", "dismissed"],
        default: "pending",
        description: "List filter: pending queue or past decisions.",
      },
      candidate_id: int("Candidate id for accept/reject."),
      note: str("Decision note."),
      max_bytes: BUDGET,
    }),
    write: (args) => (args.action ?? "list") !== "list",
    run: (client, args) => reviewCall(client, args),
  },
  {
    name: "quipu_code_map",
    label: "Quipu Code Map",
    description: "Code-graph slice: files/symbols/paths with ids and drift counts.",
    parameters: params({
      path: str("Repo-relative path prefix."),
      query: str("Symbol or file name search."),
      depth: int("Traversal depth."),
      limit: int("Max rows."),
      max_bytes: BUDGET,
    }),
    run: (client, args) => client.graphQuery({ ...graphQueryArgs(args), kind: "code" }),
  },
  {
    name: "quipu_sync",
    label: "Quipu Sync",
    description: "Sync the code graph and external evidence (filesystem-first, D13).",
    parameters: params({
      scope: SCOPE,
      paths: strings("Only these paths."),
      mode: { type: "string", enum: ["incremental", "full"], default: "incremental", description: "Sync mode." },
    }),
    write: true,
    run: (client, args) => client.sync(args),
  },
  {
    name: "quipu_status",
    label: "Quipu Status",
    description:
      "Daemon health, canonical scope and its origin (named or daemon default), database path, model version, and per-scope usage (calls, bytes served).",
    // A named `scope` is what makes the answer this project's, not whichever
    // scope the daemon resolved for itself (unit P1).
    parameters: params({ scope: SCOPE, max_bytes: BUDGET }),
    run: (client, args) => client.status(args),
  },
  {
    name: "quipu_lifecycle",
    label: "Quipu Lifecycle",
    description: "Move one fact through expire/revalidate/supersede; audited, never deletes.",
    parameters: params(
      {
        fact_id: int("Fact to transition."),
        action: {
          type: "string",
          enum: ["expire", "revalidate", "supersede"],
          description: "Lifecycle move (D25).",
        },
        superseded_by: int("Replacement fact id (supersede only)."),
        note: str("Reason for the transition."),
      },
      ["fact_id", "action"],
    ),
    write: true,
    // Lifecycle moves ride the typed review surface (D11/D27-PA7) until the
    // daemon grows a dedicated endpoint; only this line changes then.
    run: (client, args) => client.review({ ...args, kind: "lifecycle" }),
  },
  {
    name: "quipu_incident",
    label: "Quipu Incident",
    // D15-safe by instruction, and the instruction is the description the host
    // shows the agent: this tool files what the human reported, never what the
    // agent inferred. It is the ONE product-feedback surface (D28-P3) — a bug, a
    // gap, a confusion or a slow path in the user's own Mnemora workflow.
    description:
      "File an incident the USER reports about their own Mnemora workflow (bug, gap, " +
      "confusion, perf). Human-triggered only: register what the human asked you to " +
      "register — never on your own initiative, and never a guess at what they meant. " +
      "Text is stored locally and redacted; nothing is sent anywhere.",
    parameters: params(
      {
        text: str("What failed, was missing or was confusing, in the user's own words."),
        category: {
          type: "string",
          enum: ["bug", "gap", "confusion", "perf"],
          description: "Feedback kind; the daemon defaults it to bug and echoes what it stored.",
        },
        // The session context the CLI cannot see: the two things an agent knows
        // about the moment a tool disappointed the human. They travel as
        // `context`; a call with neither sends an empty object and the daemon
        // stores no context at all.
        tool: str("The quipu tool that failed, when the incident came from one (e.g. quipu_search)."),
        query: str("The query or argument that produced the failure, when there was one."),
        scope: SCOPE,
      },
      ["text"],
    ),
    write: true,
    run: (client, args) =>
      client.incident({
        text: args.text,
        category: args.category,
        context: { tool: args.tool, query: args.query },
        scope: args.scope,
      }),
  },
];

/**
 * Materialize the thirteen pi tool definitions over one daemon client.
 *
 * @param {{ client: import("./types.d.ts").DaemonClient, onWrite?: () => void }} options
 * @returns {import("./types.d.ts").ToolDefinition[]}
 */
export function buildTools(options) {
  const { client, onWrite = () => {} } = options;

  return TOOL_SPECS.map((spec) => ({
    name: spec.name,
    label: spec.label,
    description: spec.description,
    parameters: spec.parameters,
    async execute(_toolCallId, args = {}) {
      const response = await spec.run(client, args ?? {});
      const wrote = typeof spec.write === "function" ? spec.write(args ?? {}) : spec.write === true;
      if (response.ok && wrote) onWrite();
      return {
        content: [
          {
            type: "text",
            text: response.ok ? JSON.stringify(response.data) : failureText(response),
          },
        ],
        details: response,
      };
    },
    renderCall: callRenderer(spec.name),
    renderResult: resultRenderer(),
  }));
}
