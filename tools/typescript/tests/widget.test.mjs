// Health widget wording (T9): the offline and degraded lines carry an absolute
// local clock time for the failure. The widget re-renders only when its text
// changes (D24), so a relative age froze on screen as "offline since 0s ago".

import test from "node:test";
import assert from "node:assert/strict";

import { HEALTH } from "../src/daemon.js";
import {
  OFFLINE_STATUS,
  ONLINE_STATUS,
  PULSE_DOT,
  PULSE_MS,
  PULSE_STATUS,
  STARTING_STATUS,
  createSummarySurface,
  formatClock,
  formatHealthWidget,
  formatStatus,
} from "../src/widget.js";

const SUMMARY = Object.freeze({
  scope: "mnemora-quipu",
  totals: { facts: 12, nodes: 34, edges: 56, pending_reviews: 2 },
  last_sync: { at: "2026-12-01T19:00:00Z", age_seconds: 125 },
});

/** Pin `Date.now` for one test; `t.after` restores the real one. */
function freezeNow(t, nowMs) {
  const realNow = Date.now;
  Date.now = () => nowMs;
  t.after(() => {
    Date.now = realNow;
  });
}

test("formatClock states HH:MM on the same local day", () => {
  const at = new Date(2026, 11, 1, 14, 32, 5).getTime();
  const now = new Date(2026, 11, 1, 23, 59, 0).getTime();
  assert.equal(formatClock(at, now), "14:32");
});

test("formatClock zero-pads hours and minutes", () => {
  const now = new Date(2026, 11, 1, 9, 6, 0).getTime();
  assert.equal(formatClock(new Date(2026, 11, 1, 9, 5, 0).getTime(), now), "09:05");
  assert.equal(formatClock(new Date(2026, 11, 1, 0, 7, 0).getTime(), now), "00:07");
});

test("formatClock adds the date when the failure is not from today", () => {
  const at = new Date(2026, 11, 1, 14, 32, 0).getTime();
  const now = new Date(2026, 11, 2, 9, 5, 0).getTime();
  assert.equal(formatClock(at, now), "2026-12-01 14:32");
});

test("the offline widget names the failure time, or says offline when unknown", (t) => {
  const at = new Date(2026, 11, 1, 14, 32, 0).getTime();
  freezeNow(t, new Date(2026, 11, 1, 18, 0, 0).getTime());

  assert.deepEqual(formatHealthWidget(undefined, { state: HEALTH.offline, lastError: { at } }, false), [
    "Mnemora Quipu",
    "offline since 14:32",
  ]);
  assert.deepEqual(formatHealthWidget(undefined, { state: HEALTH.offline, lastError: null }, false), [
    "Mnemora Quipu",
    "offline",
  ]);
});

test("the offline line does not drift while the same failure stands", (t) => {
  const at = new Date(2026, 11, 1, 14, 32, 0).getTime();
  freezeNow(t, at + 5_000);

  const first = formatHealthWidget(undefined, { state: HEALTH.offline, lastError: { at } }, false);
  // An hour later the failure has not moved, so neither may the text: the
  // surface skips re-renders on an identical snapshot.
  Date.now = () => at + 3_600_000;
  const later = formatHealthWidget(undefined, { state: HEALTH.offline, lastError: { at } }, false);

  assert.deepEqual(later, first);
  assert.match(first.join("\n"), /offline since 14:32/);
});

test("the degraded line carries the failure time and keeps the totals block", (t) => {
  const at = new Date(2026, 11, 1, 14, 32, 0).getTime();
  freezeNow(t, new Date(2026, 11, 1, 15, 0, 0).getTime());

  assert.deepEqual(formatHealthWidget(SUMMARY, { state: HEALTH.degraded, reasons: ["migrations"], lastError: { at } }), [
    "Mnemora Quipu · mnemora-quipu",
    "facts 12 · nodes 34 · edges 56",
    "review 2 pending",
    "sync 2m ago",
    "degraded · migrations · error since 14:32",
  ]);

  // Degraded with no known failure time states the reasons alone.
  const unreported = formatHealthWidget(SUMMARY, { state: HEALTH.degraded, reasons: ["disk"], lastError: null });
  assert.equal(unreported.at(-1), "degraded · disk");
});

test("a healthy snapshot keeps the totals block and the relative sync age", () => {
  assert.deepEqual(formatHealthWidget(SUMMARY, { state: HEALTH.ok, lastError: null }), [
    "Mnemora Quipu · mnemora-quipu",
    "facts 12 · nodes 34 · edges 56",
    "review 2 pending",
    "sync 2m ago",
  ]);
});

test("the footer chip carries the icon and the Mnemora Quipu name in all four states", () => {
  assert.equal(formatStatus({ state: HEALTH.ok }), "🧠 Mnemora Quipu · Online");
  assert.equal(formatStatus({ state: HEALTH.offline }), "🧠 Mnemora Quipu · offline");
  assert.equal(
    formatStatus({ state: HEALTH.degraded, reasons: ["migrations", "disk"] }),
    "🧠 Mnemora Quipu · degraded: migrations, disk",
  );
  assert.equal(formatStatus({ state: HEALTH.degraded, reasons: [] }), "🧠 Mnemora Quipu · degraded");
  assert.equal(formatStatus({ state: HEALTH.unknown }), "🧠 Mnemora Quipu · starting");

  // The pin the surface publishes: a pulsing chip is the same text with the dot.
  assert.equal(ONLINE_STATUS, "🧠 Mnemora Quipu · Online");
  assert.equal(OFFLINE_STATUS, "🧠 Mnemora Quipu · offline");
  assert.equal(STARTING_STATUS, "🧠 Mnemora Quipu · starting");
  assert.equal(PULSE_STATUS, "🧠 Mnemora Quipu · Online 🟢");
  assert.equal(PULSE_STATUS, `${ONLINE_STATUS} ${PULSE_DOT}`, "the dot follows the whole state text");
});

// Dogfood finding: before the first probe resolves the daemon has said nothing,
// so a green "online" chip claimed a fact nobody had established yet.
test("the footer chip starts neutral while no probe has resolved", () => {
  assert.equal(formatStatus({ state: HEALTH.unknown }), STARTING_STATUS);
  assert.notEqual(formatStatus({ state: HEALTH.unknown }), ONLINE_STATUS);
});

/** A tracking surface around a fake client whose health a test pins. */
function surfaceFixture(t, state) {
  const statuses = [];
  const client = {
    status: async () => ({ ok: true, data: {} }),
    summary: async () => ({ ok: true, data: SUMMARY }),
    health: () => ({ state, reasons: [], lastError: null }),
  };
  const surface = createSummarySurface({
    client,
    ui: {
      setStatus: (_id, value) => statuses.push(value),
      setWidget: () => {},
    },
    debounceMs: 0,
  });
  t.after(() => surface.dispose());
  return { surface, statuses };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

// F2: any answered interaction makes the online chip blink green, then it goes
// back to the plain online text on its own.
test("one interaction pulses the online chip and reverts to the plain text", async (t) => {
  const { surface, statuses } = surfaceFixture(t, HEALTH.ok);

  surface.activity();
  assert.deepEqual(statuses, [PULSE_STATUS], "the first paint is the pulsing chip");

  await sleep(PULSE_MS + 200);
  assert.equal(statuses.at(-1), ONLINE_STATUS, "the pulse reverts on its own");
  assert.equal(statuses.filter((value) => value === PULSE_STATUS).length, 1, "one pulse, one revert");
});

// F2: two interactions inside the window share the single revert timer instead
// of stacking, and the chip still ends on the plain online text.
test("two rapid interactions re-arm the pulse and end on the plain online chip", async (t) => {
  const { surface, statuses } = surfaceFixture(t, HEALTH.ok);

  surface.activity();
  await sleep(PULSE_MS - 200);
  surface.activity();

  // Past the first window, still inside the re-armed one: the pulse is alive.
  await sleep(300);
  assert.equal(statuses.at(-1), PULSE_STATUS, "the second activity re-armed the revert");

  await sleep(PULSE_MS);
  assert.equal(statuses.at(-1), ONLINE_STATUS, "one revert, on the plain online text");
  assert.equal(statuses.filter((value) => value === ONLINE_STATUS).length, 1, "a single revert write");
});

// F2: a problem state must never blink green.
test("the chip never pulses outside the online state", (t) => {
  for (const state of [HEALTH.offline, HEALTH.degraded, HEALTH.unknown]) {
    const { surface, statuses } = surfaceFixture(t, state);
    surface.activity();
    assert.deepEqual(statuses, [], `${state} paints no pulse`);
  }
});

// R5/S13: the review line carries the queue composition when the payload has it
// (`/summary` totals `pending_reviews_by_kind`), and stays the plain count when
// it does not — the daemon and the widget ship separately.
test("the review line names the queue composition when the payload carries it", () => {
  const composed = {
    ...SUMMARY,
    totals: { ...SUMMARY.totals, pending_reviews_by_kind: { fact_revalidation: 2 } },
  };
  assert.deepEqual(formatHealthWidget(composed, { state: HEALTH.ok, lastError: null }), [
    "Mnemora Quipu · mnemora-quipu",
    "facts 12 · nodes 34 · edges 56",
    "review 2 pending · fact_revalidation 2",
    "sync 2m ago",
  ]);
});
