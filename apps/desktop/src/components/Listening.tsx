import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { captionDelay } from "./captionTiming";
import sample from "./rehearsal.json";
import type { CapsuleStateSnapshot } from "../types/ipc";
import { isTauriRuntime } from "../types/ipc";

const views = {
  words: ["Words", "New words fade in as the draft changes."],
  phrases: ["Phrases", "Read in short groups with fewer visual changes."],
  focus: ["Focus", "Keep just the latest five words in view."],
  split: ["Split", "Separate repeated words from the changing ending."],
  compact: ["Compact", "Hide draft text and keep a small listening indicator."],
} as const;
export type ListeningView = keyof typeof views;

// Only a display preference survives closing the window. Drafts and consent do not.
export function savedView(): ListeningView {
  try {
    const key = localStorage.getItem("kd-listening-view");
    if (Object.hasOwn(views, key ?? "")) return key as ListeningView;
  } catch { /* Storage is optional. */ }
  return "words";
}

function wordsOf(text: string): string[] {
  return text.match(/\S+\s*/gu) ?? [];
}

// Compare only adjacent hypotheses. Neither line represents a commit or a prediction.
export function Draft({ text, view, final = false }: {
  text: string; view: ListeningView; final?: boolean;
}): JSX.Element {
  const box = useRef<HTMLDivElement>(null);
  const [pair, setPair] = useState({ previous: "", current: text });
  if (pair.current !== text) setPair({ previous: pair.current, current: text });
  const words = wordsOf(text);
  const prior = wordsOf(pair.previous);
  let shared = 0;
  while (shared < words.length && prior[shared]?.trim() === words[shared].trim()) shared++;
  useLayoutEffect(() => {
    if (box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [text, view, final]);
  if (view === "compact" && !final) {
    return <span className="ls-quiet">Draft hidden</span>;
  }
  const stride = view === "phrases" ? 4 : 1;
  const firstVisible = view === "focus" ? Math.max(0, words.length - 5) : 0;
  return (
    <div ref={box} className="ls-draft" data-view={view} data-final={final} aria-live="off" dir="auto">
      {final ? text : !text ? <span className="ls-quiet">Waiting for words…</span> :
        view === "split" ? (
          <>
            <div className="ls-repeat"><small>Repeated</small><span>{words.slice(0, shared).join("") || "—"}</span></div>
            <div className="ls-tail"><small>Changing</small><span>{words.slice(shared).join("") || "…"}</span></div>
          </>
        ) : (
          <>
            {words.map((part, i) => {
              if (i < firstVisible) return null;
              if (i % stride !== 0) return null;
              const chunk = stride === 1 ? part : words.slice(i, i + stride).join("");
              const delay = captionDelay(i, prior.length, words.length, stride, firstVisible);
              return <span key={i} className="ls-word" data-arriving={delay !== undefined}
                style={delay === undefined ? undefined : { animationDelay: delay + "ms" }}>{chunk}</span>;
            })}
            <i className="ls-caret" aria-hidden="true" />
          </>
        )}
    </div>
  );
}

// The private build includes the local recording. Source builds can replay just
// the measured trace, without redistributing a system voice.
const withAudio = import.meta.env.VITE_REHEARSAL_AUDIO === "1";
const duration = sample.durationSec + sample.finalDecodeMs / 1000;
function Rehearsal({ view }: { view: ListeningView }): JSX.Element {
  const audio = useRef<HTMLAudioElement>(null);
  const [playing, play] = useState(false);
  const [time, seek] = useState(0);
  const [silent, mute] = useState(!withAudio);
  const done = time >= duration;
  const frame = sample.frames.filter(f => f.timeSec + f.decodeMs / 1000 <= time).at(-1);
  useEffect(() => {
    const player = audio.current;
    return () => player?.pause();
  }, []);
  useEffect(() => {
    if (!playing) return;
    let timer = 0;
    let previous = performance.now();
    function update(now: number): void {
      const delta = Math.max(0, (now - previous) / 1000);
      previous = now;
      const player = audio.current;
      seek(t => Math.min(duration, !silent && player && !player.ended ? player.currentTime : t + delta));
      timer = requestAnimationFrame(update);
    }
    timer = requestAnimationFrame(update);
    return () => cancelAnimationFrame(timer);
  }, [playing, silent]);
  useEffect(() => { if (done) play(false); }, [done]);
  function scrub(t: number): void {
    if (audio.current) audio.current.currentTime = Math.min(t, sample.durationSec);
    seek(t);
  }
  function toggle(): void {
    if (playing) {
      audio.current?.pause();
      play(false);
    } else {
      if (done) scrub(0);
      if (!silent) void audio.current?.play().catch(() => mute(true));
      play(true);
    }
  }
  return (
    <>
      <div className="ls-transcript">
        {time === 0
          ? <span className="ls-lead">Please send the meeting notes to the team.<i className="ls-caret" /></span>
          : <Draft key={done ? "final" : "draft"} view={view} final={done} text={done ? sample.finalText : frame?.text ?? ""} />}
      </div>
      <div className="ls-transport">
        {withAudio && <audio ref={audio} src="./rehearsal.wav" preload="metadata" onError={() => mute(true)} />}
        <button type="button" className="ls-play" onClick={toggle}
          aria-label={playing ? "Pause sample" : done ? "Replay sample" : "Play sample"}>
          <svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true">
            <path d={playing ? "M6 4h4v16H6zM14 4h4v16h-4z" : "M6 3.5v17L21 12z"} />
          </svg>
        </button>
        <div className="ls-wave">
          <svg viewBox="0 0 624 100" preserveAspectRatio="none" aria-hidden="true">
            {sample.amplitudes.map((h, i) => (
              <path key={i} d={`M${i * 4 + 2} ${50 - h * .46}v${Math.max(2, h * .92)}`}
                className={time / duration > i / sample.amplitudes.length ? "ls-past" : ""} />
            ))}
          </svg>
          <input aria-label="Seek sample" type="range" min="0" max={duration} step="any" value={time}
            aria-valuetext={time.toFixed(1) + " seconds"} onChange={e => scrub(e.target.valueAsNumber)} />
        </div>
        <span className="kd-mono">{time.toFixed(1)} / {duration.toFixed(1)}s</span>
      </div>
      <div className="ls-caption">
        <span>{silent ? "Visual replay" : "Synthetic speech"} · {done ? "Final text" : "Recorded drafts"} · No microphone</span>
        {time > 0 && <button className="ls-link" onClick={() => { audio.current?.pause(); play(false); scrub(0); }}>Reset</button>}
      </div>
    </>
  );
}

export function ListeningPanel({ view, change, enabled, enable, capsule, busy, canPreview }: {
  view: ListeningView; change: (v: ListeningView) => void;
  enabled: boolean; enable: (value: boolean) => void; capsule: CapsuleStateSnapshot; busy: boolean;
  canPreview: boolean;
}): JSX.Element {
  const active = ["arming","listening","processing","refused"].includes(capsule.state);
  return (
    <section className="ls-panel" aria-label="Listening view">
      <div className="ls-top">
        <span className="kd-eyebrow">Listening view</span>
        {isTauriRuntime() ? <label className="ls-live">
          <input type="checkbox" checked={enabled} disabled={active || busy || view === "compact" || !canPreview}
            onChange={e => enable(e.target.checked)} />
          {canPreview ? "Live drafts · this window" : "Live drafts need Whisper Base"}
        </label> : <span className="ls-quiet">Sample playback</span>}
      </div>
      <div className="ls-modes" role="group" aria-label="Listening style">
        {(Object.keys(views) as ListeningView[]).map((id) => (
          <button type="button" key={id} aria-pressed={view === id} disabled={busy || (active && id === "compact" && enabled)}
            title={views[id][1]} onClick={() => change(id)}>
            <svg width="20" height="16" viewBox="0 0 20 16" aria-hidden="true" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round">
              <path d={({words:"M2 8h3m3 0h5m3 0h2", phrases:"M2 5h8m3 0h5M2 11h12",focus:"M4 3H2v10h2m12 0h2V3h-2M7 8h6",split:"M2 4h16M8 11h9",compact:"M2 8v1m4-4v6m4-9v12m4-9v6m4-3v1"})[id]} />
            </svg>{views[id][0]}
          </button>
        ))}
      </div>
      <p className="ls-explain">{views[view][1]}</p>
      {active ? <div className="ls-transcript ls-quiet">Sample paused during dictation.</div> :
        <Rehearsal view={view} />}
    </section>
  );
}
