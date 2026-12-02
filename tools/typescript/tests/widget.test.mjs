// Health widget wording (T9): the offline and degraded lines carry an absolute
// local clock time for the failure. The widget re-renders only when its text
// changes (D24), so a relative age froze on screen as "offline since 0s ago".

import test from "node:test";
import assert from "node:assert/strict";

import { HEALTH } from "../src/daemon.js";
import { ONLINE_STATUS, formatClock, formatHealthWidget, formatStatus } from "../src/widget.js";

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

test("the footer chip names the product as Mnemora Quipu in all three states", () => {
  assert.equal(formatStatus({ state: HEALTH.ok }), "mnemora quipu · online");
  assert.equal(formatStatus({ state: HEALTH.offline }), "mnemora quipu · offline");
  assert.equal(formatStatus({ state: HEALTH.degraded, reasons: ["migrations", "disk"] }), "mnemora quipu · degraded: migrations, disk");
  assert.equal(formatStatus({ state: HEALTH.degraded, reasons: [] }), "mnemora quipu · degraded");
});

// Dogfood finding: before the first probe resolves the daemon has said nothing,
// so a green "online" chip claimed a fact nobody had established yet.
test("the footer chip starts neutral while no probe has resolved", () => {
  assert.equal(formatStatus({ state: HEALTH.unknown }), "mnemora quipu · starting");
  assert.notEqual(formatStatus({ state: HEALTH.unknown }), ONLINE_STATUS);
});
