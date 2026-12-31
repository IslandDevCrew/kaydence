import assert from "node:assert/strict";
import { test } from "node:test";
import { retryDelayMs, retryStep, showRetry } from "./heldReview.ts";

test("recovery offers retry only for ordinary drafts with a destination", () => {
  const held = { id: "1", reason: "focus_changed", targetApp: "Notes", text: "Example" };
  assert.equal(showRetry(held), true);
  assert.equal(showRetry({ ...held, reason: "no_focus" }), true);
  for (const reason of ["delivery_unconfirmed", "secure_field", "unknown"]) {
    assert.equal(showRetry({ ...held, reason }), false);
  }
  assert.equal(showRetry({ ...held, transientOnly: true }), false);
  for (const targetApp of ["", "  ", undefined, null]) {
    assert.equal(showRetry({ ...held, targetApp }), false);
  }
});

test("retry waits for the full delay and requires the reviewer to leave the app", () => {
  assert.equal(retryStep(retryDelayMs, true, retryDelayMs), 5);
  assert.equal(retryStep(3300, false, 3300), 4);
  assert.equal(retryStep(1, false, 1), 1);
  assert.equal(retryStep(-200, false, 700), 1);
  assert.equal(retryStep(-60000, false, 500), "cancel");
  assert.equal(retryStep(0, true, 0), "cancel");
  assert.equal(retryStep(0, false, 0), "insert");
  assert.equal(retryStep(-125, false, -125), "insert");
});

test("a sleeping webview or a clock reset cannot run a stale retry", () => {
  for (const remaining of [-1501, -60000, 5001, NaN, Infinity]) {
    assert.equal(retryStep(remaining, false, remaining), "cancel");
  }
});
