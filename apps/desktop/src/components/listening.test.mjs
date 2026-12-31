// node --experimental-strip-types --test apps/desktop/src/components/listening.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { captionDelay } from "./captionTiming.ts";
import { findRule, sameRule } from "./lexiconFormState.ts";

test("new words share one bounded timeline, even after a long pause", () => {
  for (const n of [1, 2, 3, 10, 101, 512]) {
    const delays = Array.from({ length: n }, (_, i) => captionDelay(i, 0, n, 1, 0));
    assert.equal(delays[0], 0);
    assert.equal(delays.every((delay, i) => (!i || delay >= delays[i - 1]) && delay + 40 <= 90), true);
  }
});

test("revisions, shortened drafts and reused positions never wait", () => {
  assert.equal(captionDelay(1, 3, 5, 1, 0), undefined);
  assert.equal(captionDelay(1, 5, 2, 1, 0), undefined);
  assert.equal(captionDelay(0, 1, 7, 4, 0), undefined);
  assert.equal(captionDelay(4, 1, 7, 4, 0), 0);
  assert.equal(captionDelay(0, 0, 0, 1, 0), undefined);
  assert.equal(captionDelay(17, 2, 22, 1, 17), 0);
});

const phrase = {
  id: "01", spoken: "a p i", replacement: "API", category: "acronym", updatedAt: 12,
};
test("editing uses the existing store's ASCII trigger identity", () => {
  assert.equal(findRule([phrase], " A P I "), phrase);
  assert.equal(findRule([{ ...phrase, spoken: "é" }], "É"), undefined);
  assert.equal(findRule([phrase], "my a p i"), undefined);
});

test("undo respects edits, deletion and recreation of a rule", () => {
  assert.equal(sameRule({ ...phrase }, phrase), true);
  assert.equal(sameRule(undefined, undefined), true);
  assert.equal(sameRule(undefined, phrase), false);
  assert.equal(sameRule({ ...phrase, id: "new" }, phrase), false);
  assert.equal(sameRule({ ...phrase, updatedAt: 20 }, phrase), false);
  assert.equal(sameRule({ ...phrase, replacement: "API!" }, phrase), false);
  assert.equal(sameRule({ ...phrase, category: "term" }, phrase), false);
});
