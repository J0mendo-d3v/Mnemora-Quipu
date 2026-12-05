/**
 * Hand-written type shim for the Mnemora-Quipu pi package.
 *
 * The package deliberately does not depend on the pi SDK: pi provides
 * `@earendil-works/pi-coding-agent` at runtime, so this file types only the
 * documented subset this extension uses (ExtensionAPI, ctx.ui widget/status/
 * custom, tool/command/shortcut definitions) plus the daemon wire payloads
 * derived from the engine's public Rust structs (crates/engine/src, read-only
 * for this task). Keep it narrow: it exists for editor/JSDoc fidelity, not as
 * a published SDK surface.
 */

// ── Daemon wire shapes (the local HTTP daemon; engine structs are the source) ──

/**
 * Result of one daemon HTTP call. Never thrown, always resolved. `timeout` marks
 * a request that ran out of its budget: the daemon may still be working, so the
 * tracked health is untouched and `offline` stays false.
 */
export type DaemonResult<T = unknown> =
  | { ok: true; data: T }
  | { ok: false; offline: boolean; timeout?: boolean; error: string; status?: number; data?: unknown };

/** Client-side health states (`HEALTH` in src/daemon.js): unknown → ok | degraded | offline. */
export type HealthState = "unknown" | "ok" | "degraded" | "offline";

/** The frozen `HEALTH` constant (src/daemon.js). */
export const HEALTH: {
  readonly unknown: "unknown";
  readonly ok: "ok";
  readonly degraded: "degraded";
  readonly offline: "offline";
};

/**
 * The frozen per-request budgets (`TIMEOUTS` in src/daemon.js): cheap probes,
 * the long `/sync`, and `/doctor`, which waits on the daemon's own checks.
 */
export const TIMEOUTS: {
  readonly probeMs: number;
  readonly syncMs: number;
  readonly doctorMs: number;
};

/** The frozen endpoint map (`ENDPOINTS` in src/daemon.js). `{id}` is substituted
 * by the client (`/trace/{id}` → `/trace/42`).
 */
export interface Endpoints {
  summary: string;
  capture: string;
  link: string;
  search: string;
  trace: string;
  graphQuery: string;
  sync: string;
  review: string;
  /** POST /incident — the human's report of what failed in their own workflow. */
  incident: string;
  status: string;
  /** GET /doctor — the heavy self-diagnosis; fetched on demand only. */
  doctor: string;
  /** GET /scope?root= — one path's canonical scope; the only endpoint that takes a `root`. */
  scope: string;
  /** GET /decisions?scope= — one scope's validated, fresh facts; never answered unnamed. */
  decisions: string;
}

export interface Totals {
  facts: number;
  nodes: number;
  edges: number;
  sources?: number;
  pending_reviews?: number;
  /**
   * S13 queue composition: pending candidates counted by kind; `{}` when nothing
   * waits, never absent. Waiting incidents ride the same map under the
   * `incident` kind (round v1.5.x), so this is the whole queue's composition
   * while `pending_reviews` keeps counting the typed candidates alone.
   */
  pending_reviews_by_kind?: Record<string, number>;
  /**
   * v1.5.x T4: waiting incidents per category, always the full frozen vocabulary
   * (`bug|gap|confusion|perf`, zeros included), so the shape is stable.
   */
  incidents_open?: Record<string, number>;
}

/**
 * `usage` section of `/summary` and `/status` (C1/S1, migration 011): the
 * served reads of the scope the payload describes. The counters are persisted
 * per scope and measured on the returned payload (the D28-P5 byte rule), and
 * they cover the reads served BEFORE the answer that carries them: the payload
 * is built first and the counter appended afterwards, which is also why a read
 * never depends on its own accounting succeeding.
 */
export interface UsageSection {
  /** Served reads of this scope (one per successful reading-tool answer). */
  calls: number;
  /** Bytes of those payloads, summed (the D28-P5 measurement). */
  bytes_served: number;
  /**
   * S4 label for the two numbers, e.g. `served 3 reads · 1024 bytes` — the
   * wording `quipu_status` shows. It says "served", never "saved": no counter
   * measures a saving and the counterfactual estimate is a deferred decision.
   */
  label: string;
}

/** GET /summary — widget/brief snapshot (totals only, H1). */
export interface SummaryPayload {
  /** The scope the totals count: the requested one, or the daemon's own when unnamed. */
  scope: string;
  totals: Totals;
  last_sync: { at: string; age_seconds: number } | null;
  /** S1: served-read totals of the same scope (present since migration 011). */
  usage: UsageSection;
}

/** POST /capture — `CaptureResult` from crates/engine/src/knowledge.rs. */
export interface CapturePayload {
  fact_id: number;
  class: "complementary" | "contradictory" | "superseding" | "uncertain";
  created: boolean;
  lifecycle_state: string;
  derived_freshness: string;
  occurrence_count: number;
  review_candidate_id?: number | null;
  /** D19a chrome counters; older daemons omit them (plain chrome fallback). */
  counts_written?: number | Record<string, number>;
  dedup_outcome?: string;
  bridge_edges?: number;
}

/** GET /search — `SearchReport` from crates/engine/src/query.rs. */
export interface SearchPayload {
  rows: Array<{ kind: "fact" | "node" | "edge"; id: number; label: string; score: number }>;
  truncated?: boolean;
  bytes?: number;
}

/** GET /trace/{id} — `TraceReport` from crates/engine/src/trace.rs. */
export interface TracePayload {
  fact_id: number;
  predicate: string;
  fact_text?: string | null;
  lifecycle_state: string;
  derived_freshness: string;
  expires_at?: string | null;
  superseded_by?: number | null;
  recorded_at: string;
  attributes_json: string;
  evidences: Array<{
    role: string;
    source_type: string;
    locator?: string | null;
    excerpt_hash?: string | null;
    state: string;
  }>;
  bridge: Array<{
    edge_id: number;
    kind: string;
    source_node_id: number;
    target_node_id: number;
    provenance: string;
    invalidated: boolean;
  }>;
  verdict: string;
  reason: string;
}

/** GET /graph/query — bounded traversal/preview page. */
export interface GraphQueryPayload {
  nodes?: Array<{ id: number; kind: string; label: string }>;
  edges?: Array<{ id: number; kind: string; source_node_id: number; target_node_id: number }>;
  rows?: Array<{ id: number; kind: string; label?: string }>;
  truncated?: boolean;
  bytes?: number;
}

/** GET /decisions — the decision briefing (crates/daemon/src/api.rs `decisions`). */
export interface DecisionsPayload {
  /** The canonical scope the briefing was served for. */
  scope: string;
  /** Size of `facts` (rows the byte budget dropped are not counted). */
  count: number;
  facts: Array<{
    id: number;
    /** The stored `mq_facts.predicate`. */
    class: string;
    /** The fact text, capped at 240 characters (F1). */
    text: string;
  }>;
  /** True when the byte budget dropped rows. */
  truncated: boolean;
}

/**
 * `timings` of one `/sync` (crates/daemon/src/pipeline.rs `PhaseTimings::json`):
 * integer milliseconds per phase, additive, existing keys untouched.
 */
export interface SyncTimings {
  scan_ms?: number;
  parse_ms?: number;
  persist_ms?: number;
  drift_ms?: number;
  manifests_ms?: number;
  git_ms?: number;
  engram_sweep_ms?: number;
  /** Wall time of the post-sync Engram promotion trigger (S15); `0` when it did not run. */
  engram_promote_ms?: number;
  jobs_ms?: number;
  total_ms?: number;
}

/** POST /sync — `SyncSummary` from crates/engine/src/codegraph.rs. */
export interface SyncPayload {
  files_persisted?: number;
  files_skipped?: number;
  symbols?: number;
  unresolved?: number;
  timings?: SyncTimings;
  /**
   * S15 promotion report, a sibling of `timings` (its duration is
   * `timings.engram_promote_ms`). Refs only: `promoted` counts upserted episode
   * refs, never observation bodies (D24-H3). `note` says how the run ended —
   * including "skipped" when Engram was unreachable, which is not a sync failure.
   */
  engram_promote?: { candidates: number; promoted: number; note?: string };
}

/** POST /review — typed candidates (identity_merge|dedup|observed_in|fact_revalidation|rename_merge). */
export interface ReviewPayload {
  candidates?: Array<{ id: number; kind: string; status: string; label?: string; [key: string]: unknown }>;
  rows?: Array<{ id: number; kind: string; status: string; label?: string }>;
}

/**
 * POST /incident — the stored incident (round v1.5.x, `engine::incidents::Incident`
 * plus the scope it was filed in). `context_json` is the parsed object the
 * filing carried (tool, query, scope) or `null` when it carried none.
 */
export interface IncidentPayload {
  scope: string;
  incident: {
    id: number;
    category: "bug" | "gap" | "confusion" | "perf";
    status: "open" | "triaged" | "resolved" | "dismissed";
    text: string;
    context_json: { tool?: string; query?: string; scope?: string } | null;
    created_at: string;
  };
}

/** GET /status — daemon health and scope info. */
export interface StatusPayload {
  daemon?: string;
  version?: string;
  db_path?: string;
  /** The scope the request was served for: the requested one, or the daemon's own when unnamed. */
  scope?: string;
  /**
   * Where that scope came from (S14): `"named"` when the request carried a
   * `scope`, `"daemon_default"` when it named none. Not `scope_kind` — that is
   * the frozen `mq_scope_bindings` vocabulary, a different question.
   */
  scope_origin?: "named" | "daemon_default";
  /** S1: served-read totals of the same scope, with the S4 wording in `label`. */
  usage?: UsageSection;
  healthy?: boolean;
  [key: string]: unknown;
}

/** GET /doctor — `doctor_report` from crates/daemon/src/api.rs (`mnemora doctor`). */
export interface DoctorPayload {
  /** False only when some check is `fail`: a `warn` still counts as ok. */
  ok: boolean;
  scope: string;
  checks: Array<{ name: string; status: "ok" | "warn" | "fail"; detail: string }>;
}

/**
 * Snapshot of the tracked health (`client.health()`, src/daemon.js); never
 * throws. `lastError` remembers what broke the state until the daemon is clean.
 */
export interface HealthSnapshot {
  state: HealthState;
  /** Names of the `/doctor` checks currently `warn`/`fail`, in payload order. */
  reasons: string[];
  lastError: { kind: "offline" | "status" | "doctor"; message: string; at: number } | null;
}

/** The shared client surface (src/daemon.js). */
export interface DaemonClient {
  baseUrl: string;
  request(method: string, path: string, options?: { query?: Record<string, unknown>; body?: unknown; timeoutMs?: number }): Promise<DaemonResult>;
  /** Remember (or forget, with `undefined`) the scope merged into every scoped request — brief and status included; fails open to the unnamed one. */
  setScope(next?: string): void;
  /** GET /scope?root= — read-only resolution of one path's canonical scope; names no scope itself. */
  resolveScope(root: string): Promise<DaemonResult<{ scope: string; root: string }>>;
  /** GET /decisions — one scope's validated, fresh facts in salience order; the scope is always named. */
  decisions(query?: Record<string, unknown>): Promise<DaemonResult<DecisionsPayload>>;
  summary(query?: Record<string, unknown>): Promise<DaemonResult<SummaryPayload>>;
  capture(body: Record<string, unknown>): Promise<DaemonResult<CapturePayload>>;
  link(body: Record<string, unknown>): Promise<DaemonResult<{ edge_id?: number }>>;
  search(query: Record<string, unknown>): Promise<DaemonResult<SearchPayload>>;
  trace(id: number | string): Promise<DaemonResult<TracePayload>>;
  graphQuery(query: Record<string, unknown>): Promise<DaemonResult<GraphQueryPayload>>;
  sync(body: Record<string, unknown>): Promise<DaemonResult<SyncPayload>>;
  review(body: Record<string, unknown>): Promise<DaemonResult<ReviewPayload>>;
  /** POST /incident — file the human's report; the daemon defaults the category and echoes the row. */
  incident(body: Record<string, unknown>): Promise<DaemonResult<IncidentPayload>>;
  /** Snapshot of the tracked health for the footer chip and widget. */
  health(): HealthSnapshot;
  status(query?: Record<string, unknown>): Promise<DaemonResult<StatusPayload>>;
  doctor(query?: Record<string, unknown>): Promise<DaemonResult<DoctorPayload>>;
}

// ── pi extension API (documented subset) ──

export interface TuiLike {
  requestRender?(): void;
  terminal?: { width: number; height: number };
}

export interface KeybindingsLike {
  matches(data: string, keybindingId: string): boolean;
}

export interface PanelComponent {
  render(width: number): string[];
  handleInput(data: string): void;
  invalidate(): void;
}

export interface UiApi {
  /** Sidebar widget above the editor; `undefined` clears it (D21). */
  setWidget(id: string, content?: string[], options?: { placement?: "aboveEditor" | "belowEditor" }): void;
  /** Footer status chip; `undefined` clears it. */
  setStatus(id: string, text?: string): void;
  notify(message: string, level?: "info" | "warning" | "error"): void;
  /** Replaces the editor with an interactive component until `done()` (D23). */
  custom<T = unknown>(
    factory: (tui: TuiLike, theme: unknown, keybindings: KeybindingsLike, done: (value: T | null) => void) => PanelComponent,
    options?: { overlay?: boolean },
  ): Promise<T | null>;
}

export interface ExtensionContext {
  ui: UiApi;
  hasUI: boolean;
  mode: "tui" | "rpc" | "json" | "print";
  cwd: string;
}

export interface ToolResult {
  content: Array<{ type: "text"; text: string }>;
  details?: unknown;
}

export interface ToolDefinition {
  name: string;
  label: string;
  description: string;
  parameters: Record<string, unknown>;
  execute(
    toolCallId: string,
    args: Record<string, any>,
    signal?: AbortSignal,
    onUpdate?: unknown,
    ctx?: ExtensionContext,
  ): Promise<ToolResult>;
  renderCall?(args: Record<string, any>, theme: unknown, context: unknown): PanelComponent;
  renderResult?(result: ToolResult, options: { expanded: boolean; isPartial: boolean }, theme: unknown, context: unknown): PanelComponent;
}

export interface CommandDefinition {
  description: string;
  handler(args: string, ctx: ExtensionContext): unknown;
}

export interface ShortcutDefinition {
  description: string;
  handler(ctx: ExtensionContext): unknown;
}

export interface ExtensionAPI {
  on(event: string, handler: (event: unknown, ctx: ExtensionContext) => unknown): void;
  registerTool(definition: ToolDefinition): void;
  registerCommand(name: string, options: CommandDefinition): void;
  registerShortcut(shortcut: string, options: ShortcutDefinition): void;
}
