import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";

type Input = {
  paused: boolean; device: string; received: boolean; speech: boolean;
  elapsed_ms: number; stalled: boolean; fault: boolean; dropped_input_samples: number;
};

// One status poll per active token. Keep the last reading across a temporary
// recorder lock, but never share the state of a previous utterance.
export function useMicrophoneStatus(token: string, ended?: () => void) {
  const [status, setStatus] = useState<{ token: string; input: Input } | null>(null);
  useEffect(() => {
    if (!token) return;
    let stopped = false;
    let timer: number;
    async function check() {
      try {
        const input = await invoke<Input | null>("microphone_status", { token });
        if (stopped) return;
        if (input) setStatus({ token, input });
        else {
          setStatus(null);
          if (ended) { ended(); return; }
        }
      } catch { /* The native recorder may be busy between chunks. */ }
      if (!stopped) timer = window.setTimeout(check, 200);
    }
    void check();
    return () => { stopped = true; window.clearTimeout(timer); };
  }, [token, ended]);
  return token && status?.token === token ? status.input : null;
}
