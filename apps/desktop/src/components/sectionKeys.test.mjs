import assert from "node:assert/strict";
import { test } from "node:test";
import { sectionKey } from "./sectionKeys.ts";

function key(values) {
  return { altKey: true, key: "2", code: "Digit2", getModifierState: () => false, ...values };
}

test("Alt and Option reach all five sections and theme", () => {
  ["home", "lexicon", "doctor", "conductor", "history"].forEach((name, i) => {
    const digit = String(i + 1);
    assert.equal(sectionKey(key({ code: "Digit" + digit, key: "¡™£¢∞"[i] }), "mac"), name);
    for (const os of ["linux", "windows"]) {
      assert.equal(sectionKey(key({ code: "Digit" + digit, key: digit }), os), name);
    }
  });
  assert.equal(sectionKey(key({ code: "KeyT", key: "†" }), "mac"), "theme");
  assert.equal(sectionKey(key({ code: "KeyT", key: "T" }), "windows"), "theme");
});

test("AltGr, composition, repeats and other shortcuts belong to their owner", () => {
  for (const os of ["windows", "linux"]) {
    assert.equal(sectionKey(key({ getModifierState: (k) => k === "AltGraph" }), os), undefined);
    assert.equal(sectionKey(key({ key: "@" }), os), undefined);
  }
  for (const os of ["mac", "windows", "linux"]) {
    for (const modifier of ["isComposing", "ctrlKey", "metaKey", "shiftKey", "repeat", "defaultPrevented"]) {
      assert.equal(sectionKey(key({ [modifier]: true }), os), undefined);
    }
    for (const value of ["Dead", "Process"]) {
      assert.equal(sectionKey(key({ key: value }), os), undefined);
    }
    assert.equal(sectionKey(key({ altKey: false }), os), undefined);
  }
});
