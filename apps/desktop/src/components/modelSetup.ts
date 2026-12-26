import type { AppSnapshot, FirstRunAsrCandidate, ModelPreflight } from "../types/ipc";

export function modelLabel(id: string) {
  if (id === "whisper-base-en-q5_1") return "Whisper Base · English";
  if (id === "whisper-large-v3-turbo") return "Whisper Turbo · Multilingual";
  return id;
}

export function draftsAvailable(setup: AppSnapshot["settings"]["first_run"]): boolean {
  return modelReady(setup) && setup.selected_asr_model_id === "whisper-base-en-q5_1"
    && setup.asr_runtime.runtime === "whisper.cpp" && ["cpu", "gpu"].includes(setup.asr_runtime.lane ?? "");
}

export function modelReady(setup: AppSnapshot["settings"]["first_run"]): boolean {
  return setup.model_ready && !!setup.selected_asr_model_id && setup.asr_runtime?.adapter_ready === true
    && setup.asr_runtime.selected_model_id === setup.selected_asr_model_id;
}

export function unavailableReason(model: FirstRunAsrCandidate): string {
  if (model.license_review_required) return "License review pending";
  if (model.state !== "ready" && !model.download_available) return "No approved file";
  return "";
}

// Only the native registry can authorize an artifact. Never use the previous
// selection's approval while a new preflight is in flight.
export function modelActions(model: FirstRunAsrCandidate | undefined, plan: ModelPreflight | null) {
  const approved = !!model && !!plan && !unavailableReason(model) && model.id === plan.model_id
    && plan.available === true && plan.license_review_required === false && !!plan.expected_sha256;
  return {
    canImport: approved,
    canDownload: approved && plan?.download_enabled === true && !!plan.sources[0] && model?.state !== "ready",
  };
}
