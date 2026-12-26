import { useEffect, useState } from "react";
import { isTauriRuntime, modelPreflight, type AppSnapshot, type ModelPreflight } from "../types/ipc";
import { modelActions, modelLabel, modelReady, unavailableReason } from "./modelSetup";

export type ModelAction = "select" | "import" | "download" | "check";

const progress = {
  select: "Switching speech models…",
  import: "Waiting for a file or verifying it locally…",
  download: "Downloading and verifying the model…",
  check: "Checking the file and starting the speech engine…",
};

interface Props {
  setup: AppSnapshot["settings"]["first_run"];
  home: boolean;
  busy: ModelAction | null;
  disabled: boolean;
  onAction: (action: ModelAction, id: string) => void;
}

export function SpeechModel({ setup, home, busy, disabled, onAction }: Props) {
  const native = isTauriRuntime();
  const id = setup.selected_asr_model_id ?? "";
  const selected = setup.asr_candidates.find(model => model.id === id);
  const [review, setReview] = useState<ModelPreflight | "error" | null>(null);
  useEffect(() => {
    if (!native || !id || busy) return;
    let current = true;
    function failed() {
      if (!current) return;
      setReview("error");
      window.addEventListener("focus", check, { once: true });
    }
    // Reads local registry metadata only. A download always needs its own click.
    function check() {
      setReview(null);
      void modelPreflight(id).then(plan => {
        if (plan?.model_id !== id) failed();
        else if (current) setReview(plan);
      }, failed);
    }
    check();
    return () => {
      current = false;
      window.removeEventListener("focus", check);
    };
  }, [native, id, busy]);

  const plan = review && review !== "error" && review.model_id === id ? review : null;
  const { canImport, canDownload } = modelActions(selected, plan);
  const locked = disabled || !!busy || !native;
  const verified = selected?.state === "ready";
  const reason = selected && unavailableReason(selected);
  const status = !native ? "Preview only. Use the desktop app to install a speech model."
    : busy ? progress[busy]
    : !selected ? "The model list is unavailable. Check again to reload it."
    : reason ? reason + ". Choose another model to continue."
    : review === "error" ? "Couldn’t read the model details. Check again to retry."
    : !plan ? "Reading local model details…"
    : verified && modelReady(setup) ? "File verified. Speech engine ready."
    : verified && setup.asr_runtime.state === "blocked" ? "The file is verified. The speech engine couldn’t start. Check again to retry."
    : verified ? "File verified. Check again to start the speech engine. This build needs " + selected.runtime + " support."
    : !canImport ? "This file hasn’t been approved. Choose another model."
    : selected.state === "blocked" ? "The local file failed verification. " +
      (canDownload ? "Download it again or import a trusted copy." : "Import a trusted copy to repair it.")
    : canDownload ? "Download once or import a local copy. Speech stays on this device."
    : "Downloads are off in this build. Import a local copy of the file below.";

  return (
    <section className="kd-card ls-model" aria-label="Speech model setup">
      <div className="ls-model-head">
        <div>
          {home ? <h1>{verified ? "Start the speech engine." : "Set up local dictation."}</h1>
            : <div className="kd-eyebrow">Speech model</div>}
          <p role="status">{status}</p>
        </div>
        <select className="kd-select" aria-label="Offline speech model" value={id}
          disabled={locked || !setup.asr_candidates.length} onChange={e => onAction("select", e.target.value)}>
          {!selected && <option value={id} disabled>Choose a model</option>}
          {setup.asr_candidates.map(model => {
            const blocked = unavailableReason(model);
            return <option value={model.id} key={model.id} disabled={!!blocked}>
              {modelLabel(model.id)} · {blocked || model.size_mb + " MB"}
            </option>;
          })}
        </select>
      </div>
      {native && <div className="ls-model-actions">
        {plan && <span><code>{plan.file}</code> · {plan.license}</span>}
        {canDownload && <button className="kd-btn kd-btn-primary" disabled={locked}
          onClick={() => onAction("download", id)}>Download {selected?.size_mb} MB</button>}
        {canImport && <button className={canDownload || verified ? "kd-btn" : "kd-btn kd-btn-primary"}
          disabled={locked} onClick={() => onAction("import", id)}>Import local model…</button>}
        <button className="kd-btn" disabled={locked} onClick={() => onAction("check", id)}>Check again</button>
      </div>}
      {plan && canImport && <details>
        <summary>Source and verification</summary>
        {plan.sources.map(source => <code key={source}>{source}</code>)}
        <code>SHA-256 · {plan.expected_sha256}</code>
      </details>}
    </section>
  );
}
