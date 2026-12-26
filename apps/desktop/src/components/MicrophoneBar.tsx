import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { isTauriRuntime, type CapsuleStateSnapshot } from "../types/ipc";
import { MicrophonePicker } from "./MicrophonePicker";

type Input = {
  paused: boolean; device: string; received: boolean; speech: boolean;
  elapsed_ms: number; stalled: boolean; fault: boolean; dropped_input_samples: number;
};
type Result = { raw: string; light: string };

function describe(input: Input) {
  if (input.fault || input.dropped_input_samples) return "Input interrupted · check the microphone";
  if (input.paused) return "Paused · mic stays open, audio is discarded";
  if (input.stalled) return "No input · check the microphone";
  if (!input.received) return "Waiting for audio…";
  return input.speech ? "Speech detected" : "Listening";
}

function discard(token: string) {
  void invoke("finish_practice", { token, cancel: true }).catch(() => {
    // The native watchdog also clears sessions when the window is suspended.
  });
}

export function MicrophoneBar({ capsule, ready, onSuccess }: {
  capsule: CapsuleStateSnapshot; ready: boolean; onSuccess: () => void;
}) {
  const native = isTauriRuntime();
  const [practice, setPractice] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [result, setResult] = useState<Result | null>(null);
  const [status, setStatus] = useState<{ token: string; input: Input } | null>(null);
  const session = useRef("");
  const generation = useRef(0);
  const recording = capsule.state === "listening";
  const token = practice || (recording ? capsule.utteranceId : "");
  const input = status?.token === token ? status?.input : null;

  useEffect(() => {
    const release = () => {
      generation.current++;
      if (session.current) discard(session.current);
      session.current = "";
    };
    const clear = () => {
      release();
      setPractice(""); setBusy(false); setResult(null); setMessage("");
    };
    window.addEventListener("blur", clear);
    return () => { window.removeEventListener("blur", clear); release(); };
  }, []);

  useEffect(() => {
    if (!native || !token) return;
    let stopped = false;
    let timer: number;
    async function check() {
      try {
        const next = await invoke<Input | null>("microphone_status", { token });
        if (stopped) return;
        if (!next) {
          setStatus(null);
          if (session.current === token) {
            session.current = "";
            setPractice("");
            setMessage("Practice ended. Try a shorter sentence.");
          }
          return;
        }
        setStatus({ token: token!, input: next });
      } catch {
        if (!stopped) setStatus(null);
      }
      if (!stopped) timer = window.setTimeout(check, 200);
    }
    void check();
    return () => { stopped = true; window.clearTimeout(timer); };
  }, [native, token]);

  async function togglePractice(cancel = false) {
    setMessage(""); setResult(null);
    if (!native) {
      setResult({ raw: "Um, please send the notes.", light: "Please send the notes." });
      return;
    }
    const request = ++generation.current;
    setBusy(true);
    try {
      if (practice) {
        session.current = "";
        setPractice("");
        const pair = await invoke<Result | null>("finish_practice", { token: practice, cancel });
        if (pair) onSuccess();
        if (request === generation.current) setResult(pair);
      } else {
        const id = await invoke<string>("begin_practice");
        if (request !== generation.current) return discard(id);
        session.current = id;
        setPractice(id);
      }
    } catch (e) {
      if (request === generation.current) setMessage(typeof e === "string" ? e : "Check microphone permissions and try again.");
    } finally {
      if (request === generation.current) setBusy(false);
    }
  }

  async function pause() {
    if (!token || !input || practice) return;
    setMessage("");
    try {
      await invoke("pause_dictation", { token, paused: !input.paused });
    } catch { setMessage("Could not change the recording. Check the microphone status."); }
  }

  return (
    <section className="ls-mic" aria-label="Microphone check">
      <div className="ls-mic-row">
        <div>
          <strong role="status">{input ? describe(input) : recording || practice ? "Connecting microphone…" :
            busy ? "Checking…" : native ? "Check your microphone" : "Mic check · sample"}</strong>
          <span>{input ? input.device : !native ? "Preview only · microphone off" :
            recording ? "Dictation in progress" : practice ? "Speak a sentence, then finish." :
            ready ? "Practice privately. No insertion or history." : "Choose a local model to practice."}</span>
        </div>
        {practice && <span>{Math.max(0, 30 - Math.floor((input?.elapsed_ms ?? 0) / 1000))}s left</span>}
        {recording && !practice ?
          <button className="kd-btn" disabled={!input || input.fault} onClick={() => void pause()}>
            {input?.paused ? "Resume" : "Pause"}
          </button> :
          <button className="kd-btn" disabled={busy || (native && !practice && !ready)} onClick={() => void togglePractice()}>
            {practice ? "Finish" : native ? "Try mic" : "View sample"}
          </button>}
        {practice && <button className="ls-link" onClick={() => void togglePractice(true)}>Cancel</button>}
      </div>
      {native && !recording && !practice && <MicrophonePicker
        disabled={busy || capsule.state === "arming" || capsule.state === "processing" || capsule.state === "model_loading"} />}
      {message && <p role="alert">{message}</p>}
      {result && !recording && <div className="ls-mic-results" role="status">
        <strong>Raw</strong><span>{result.raw}</span>
        <strong>Light</strong><span>{result.light}</span>
        <button className="ls-link" onClick={() => setResult(null)}>Clear</button>
      </div>}
    </section>
  );
}
