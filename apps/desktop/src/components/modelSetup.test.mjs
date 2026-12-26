// node --experimental-strip-types --test apps/desktop/src/components/modelSetup.test.mjs
import assert from "node:assert/strict";
import { test } from "node:test";
import { draftsAvailable, modelActions, modelReady, unavailableReason } from "./modelSetup.ts";

test("live drafts require the running local Base adapter", () => {
  const id = "whisper-base-en-q5_1";
  const asr_runtime = { selected_model_id: id, adapter_ready: true, runtime: "whisper.cpp", lane: "cpu" };
  const setup = { selected_asr_model_id: id, model_ready: true, asr_runtime };
  assert.equal(draftsAvailable(setup), true);
  assert.equal(draftsAvailable({ ...setup, model_ready: false }), false);
  for (const override of [{ adapter_ready: false }, { lane: "cloud" }, { selected_model_id: "turbo" }, { runtime: "other" }]) {
    assert.equal(draftsAvailable({ ...setup, asr_runtime: { ...asr_runtime, ...override } }), false);
  }
});

const model = { id: "base", state: "missing", download_available: true, license_review_required: false };
const plan = { model_id: "base", available: true, download_enabled: true,
  sources: ["reviewed"], expected_sha256: "a".repeat(64), license_review_required: false };
const disabled = { canImport: false, canDownload: false };

test("only the selected and warmed adapter is ready for practice", () => {
  const active = { selected_asr_model_id: "base", model_ready: true,
    asr_runtime: { selected_model_id: "base", adapter_ready: true } };
  assert.equal(modelReady(active), true);
  assert.equal(modelReady({ ...active, selected_asr_model_id: "other" }), false);
  assert.equal(modelReady({ ...active, model_ready: false }), false);
  assert.equal(modelReady({ ...active, asr_runtime: { ...active.asr_runtime, adapter_ready: false } }), false);
});

test("only a matching approved model can be installed or repaired", () => {
  assert.deepEqual(modelActions(model, null), disabled);
  for (const mismatch of [{ model_id: "old" }, { available: false },
    { license_review_required: true }, { expected_sha256: null }]) {
    assert.deepEqual(modelActions(model, { ...plan, ...mismatch }), disabled);
  }
  const repair = { ...model, state: "blocked" };
  assert.deepEqual(modelActions(repair, plan), { canImport: true, canDownload: true });
  for (const block of [{ download_available: false }, { license_review_required: true }]) {
    assert.ok(unavailableReason({ ...repair, ...block }));
    assert.deepEqual(modelActions({ ...repair, ...block }, plan), disabled);
  }
});

test("a reviewed source alone never enables a download", () => {
  for (const unsupported of [{ download_enabled: false }, { download_enabled: undefined }, { sources: [] }]) {
    assert.deepEqual(modelActions(model, { ...plan, ...unsupported }), { canImport: true, canDownload: false });
  }
  assert.equal(modelActions({ ...model, state: "ready" }, plan).canDownload, false);
});
