// Daemon HTTP client (D1/D18): one JSON endpoint map for both the pi extension
// and the MCP stdio server. The Rust daemon (port 7461, D27-PA10) is not built
// yet, so every call resolves — never throws — and a stopped daemon is a
// first-class `offline` result the chrome/widget can render. A request that
// runs out of its budget is NOT offline: the daemon may still be working, so it
// comes back as `timeout` and the tracked health is left untouched.
//
// No error caching and no payload caching: the next event retries on its own
// (freshness over staleness, D25).

/** @typedef {import("./types.d.ts").DaemonResult} DaemonResult */

const DEFAULT_BASE_URL = "http://127.0.0.1:7461";

/**
 * Client-side request budgets in ms. Cheap probes stay tight; an endpoint that
 * does real work on the daemon gets room to finish instead of being reported as
 * a failure (a full `/sync` takes seconds — 4118ms measured for 60 files).
 * `/doctor` runs the daemon's own checks, and its Engram and Context7 probes are
 * each allowed 30s (crates/engine/src/engram_reader.rs, crates/context7/src/lib.rs),
 * so its budget has to clear that worst case.
 */
export const TIMEOUTS = Object.freeze({
  probeMs: 2000,
  syncMs: 60000,
  doctorMs: 65000,
});

/** Client-side health states (T9): unknown → ok | degraded | offline. */
export const HEALTH = Object.freeze({
  unknown: "unknown",
  ok: "ok",
  degraded: "degraded",
  offline: "offline",
});

/** The frozen endpoint map (D1). `{id}` is substituted by the client. */
export const ENDPOINTS = Object.freeze({
  summary: "/summary",
  capture: "/capture",
  link: "/link",
  search: "/search",
  trace: "/trace/{id}",
  graphQuery: "/graph/query",
  sync: "/sync",
  review: "/review",
  status: "/status",
  doctor: "/doctor",
});

function queryString(query) {
  if (!query) return "";
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined || value === null || value === "") continue;
    params.set(key, Array.isArray(value) ? value.join(",") : String(value));
  }
  const serialized = params.toString();
  return serialized ? `?${serialized}` : "";
}

/** `AbortSignal.timeout()` aborts with a DOMException named `TimeoutError`. */
function isTimeout(error) {
  return error?.name === "TimeoutError";
}

/**
 * @param {{ baseUrl?: string, timeoutMs?: number, syncTimeoutMs?: number, doctorTimeoutMs?: number, fetchImpl?: typeof fetch }} [options]
 */
export function createDaemonClient(options = {}) {
  const baseUrl = (options.baseUrl ?? process.env.MNEMORA_QUIPU_URL ?? DEFAULT_BASE_URL).replace(/\/+$/, "");
  const timeoutMs = options.timeoutMs ?? TIMEOUTS.probeMs;
  const syncTimeoutMs = options.syncTimeoutMs ?? TIMEOUTS.syncMs;
  const doctorTimeoutMs = options.doctorTimeoutMs ?? TIMEOUTS.doctorMs;
  const fetchImpl = options.fetchImpl ?? ((...args) => globalThis.fetch(...args));

  // Health is derived from what the daemon answered, never from a cache: the
  // last `/status` verdict, the last `/doctor` checks, and the transport state.
  // `/status` is cheap enough for every refresh; `/doctor` is not (main.js
  // fetches it on demand and after a write only while degraded).
  let healthState = HEALTH.unknown;
  let statusHealthy = null;
  let checks = null;
  let transportDown = false;
  let transportMessage = "";
  /** The failure that broke the state, kept until the daemon is clean again. */
  let lastError = null;

  const problemChecks = () =>
    Array.isArray(checks)
      ? checks.filter((check) => check && (check.status === "fail" || check.status === "warn"))
      : [];

  const degradedReasons = () =>
    problemChecks()
      .map((check) => check.name)
      .filter((name) => typeof name === "string");

  function deriveState() {
    if (transportDown) return HEALTH.offline;
    if (statusHealthy === false || problemChecks().length > 0) return HEALTH.degraded;
    if (statusHealthy === true || Array.isArray(checks)) return HEALTH.ok;
    return HEALTH.unknown;
  }

  /** Recompute the state; a break time is recorded once per transition. */
  function remember() {
    const next = deriveState();
    const previous = healthState;
    healthState = next;
    if (next === HEALTH.ok) {
      lastError = null;
      return;
    }
    if (next === HEALTH.unknown || previous === next) return;
    if (next === HEALTH.offline) {
      lastError = { kind: "offline", message: transportMessage || "daemon unreachable", at: Date.now() };
      return;
    }
    const reasons = degradedReasons();
    lastError =
      reasons.length > 0
        ? { kind: "doctor", message: reasons.join(", "), at: Date.now() }
        : { kind: "status", message: "healthy=false", at: Date.now() };
  }

  async function request(method, path, { query, body, timeoutMs: budgetMs } = {}) {
    const budget = budgetMs ?? timeoutMs;
    const url = `${baseUrl}${path}${queryString(query)}`;
    try {
      const response = await fetchImpl(url, {
        method,
        headers: body === undefined ? undefined : { "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal: AbortSignal.timeout(budget),
      });
      const text = await response.text();
      // Anything that answered proves the transport is up; the payload decides
      // whether the daemon is clean.
      transportDown = false;
      remember();
      let data = null;
      if (text.length > 0) {
        try {
          data = JSON.parse(text);
        } catch {
          return { ok: false, offline: false, status: response.status, error: `invalid JSON from ${path}` };
        }
      }
      if (!response.ok) {
        return { ok: false, offline: false, status: response.status, error: `HTTP ${response.status} ${path}`, data };
      }
      return { ok: true, data };
    } catch (error) {
      // A timeout says nothing about the transport: the daemon may be busy with
      // this very request (a full /sync runs for seconds). Report it honestly
      // and leave the tracked health exactly as it was.
      if (isTimeout(error)) {
        return {
          ok: false,
          offline: false,
          timeout: true,
          error: `timeout after ${budget}ms — daemon may still be working; check /quipu doctor or quipu_brief`,
        };
      }
      // fetch-level rejection: nothing listening, DNS failure.
      transportDown = true;
      transportMessage = error?.message ?? "daemon unreachable";
      remember();
      return { ok: false, offline: true, error: transportMessage };
    }
  }

  async function status(query) {
    const result = await request("GET", ENDPOINTS.status, { query });
    if (result.ok) {
      const healthy = result.data?.healthy;
      if (typeof healthy === "boolean") statusHealthy = healthy;
      remember();
    }
    return result;
  }

  async function doctor(query) {
    const result = await request("GET", ENDPOINTS.doctor, { query, timeoutMs: doctorTimeoutMs });
    if (result.ok && Array.isArray(result.data?.checks)) {
      checks = result.data.checks;
      remember();
    }
    return result;
  }

  return {
    baseUrl,
    request,
    /**
     * Snapshot of the tracked health, for the footer/widget (never throws).
     * @returns {{ state: "unknown"|"ok"|"degraded"|"offline", reasons: string[], lastError: { kind: string, message: string, at: number } | null }}
     */
    health() {
      return {
        state: healthState,
        reasons: degradedReasons(),
        lastError: lastError === null ? null : { ...lastError },
      };
    },
    /** GET /summary — widget/brief snapshot (totals only, H1). */
    summary: (query) => request("GET", ENDPOINTS.summary, { query }),
    /** POST /capture — curated capture (What/Why/Where, D9). */
    capture: (body) => request("POST", ENDPOINTS.capture, { body }),
    /** POST /link — the sole bridge author (D24-H3). */
    link: (body) => request("POST", ENDPOINTS.link, { body }),
    /** GET /search — preview rows + ids first (D28-P1). */
    search: (query) => request("GET", ENDPOINTS.search, { query }),
    /** GET /trace/{id} — provenance + freshness verdict (D25). */
    trace: (id, query) => request("GET", ENDPOINTS.trace.replace("{id}", encodeURIComponent(String(id))), { query }),
    /** GET /graph/query — bounded traversal (D13 caps). */
    graphQuery: (query) => request("GET", ENDPOINTS.graphQuery, { query }),
    /** POST /sync — filesystem-first code/evidence sync (D13/D27-PA4); waits up to `syncTimeoutMs`. */
    sync: (body) => request("POST", ENDPOINTS.sync, { body, timeoutMs: syncTimeoutMs }),
    /** POST /review — typed review candidates and lifecycle transitions (D11/D27-PA7). */
    review: (body) => request("POST", ENDPOINTS.review, { body }),
    /** GET /status — daemon health/scope/model info; also the routine health probe. */
    status,
    /** GET /doctor — the heavy self-diagnosis; fetched on demand only. */
    doctor,
  };
}
