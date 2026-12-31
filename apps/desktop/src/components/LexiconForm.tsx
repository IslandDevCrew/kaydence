import { useState, type FormEvent } from "react";
import { isTauriRuntime, type LexiconEntryDto } from "../types/ipc";
import { findRule } from "./lexiconFormState";

const types = [
  ["term", "Term"], ["snippet", "Snippet"], ["acronym", "Acronym"],
  ["Engineering", "Engineering"], ["Names", "Names"], ["Platform", "Platform"],
  ["Security", "Security"], ["Custom", "Custom"],
];

export interface RuleEditor {
  entries: LexiconEntryDto[];
  enabled: boolean;
  busy: boolean;
  onSave: (spoken: string, replacement: string, category: string, before?: LexiconEntryDto) => Promise<void>;
}

export function LexiconForm({ editor, original, transcript, onFinish }: {
  editor: RuleEditor;
  original?: LexiconEntryDto;
  transcript?: string;
  onFinish: () => void;
}): JSX.Element {
  const [spoken, setSpoken] = useState(original?.spoken ?? "");
  const [replacement, setReplacement] = useState(original?.replacement ?? "");
  const [category, setCategory] = useState(original?.category ?? "term");
  const [error, setError] = useState("");
  const prior = findRule(editor.entries, spoken);
  const snippet = category === "snippet";
  const disabled = editor.busy || !editor.enabled;
  async function submit(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (disabled || !spoken.trim() || !replacement.trim()) return;
    setError("");
    // A stripped control character could turn a new trigger into an existing
    // rule after the update prompt. Only submit single-line, visible triggers.
    if (/\p{Cc}/u.test(spoken)) {
      setError("Choose a single line without tabs or control characters.");
      return;
    }
    if (Array.from(spoken.trim()).length > 512 || Array.from(replacement.trim()).length > 512) {
      setError("Use up to 512 characters in each field.");
      return;
    }
    try {
      await editor.onSave(spoken.trim(), replacement.trim(), category, prior);
      setSpoken("");
      setReplacement("");
      onFinish();
    } catch {
      setError("Couldn’t save this rule. Check the current entry and try again.");
    }
  }
  return (
    <form className="ls-rule" autoComplete="off" onSubmit={event => void submit(event)}>
      {transcript && <label>
        Select the words to correct, or type them below
        <textarea className="kd-textarea" readOnly value={transcript} rows={3}
          spellCheck={false} dir="auto" onSelect={event => {
            const { selectionStart, selectionEnd } = event.currentTarget;
            if (!disabled && selectionEnd > selectionStart) {
              const selected = transcript.slice(selectionStart, selectionEnd).trim();
              if (/\p{Cc}/u.test(selected)) {
                setError("Select a phrase on one line.");
                setSpoken("");
              } else {
                setError("");
                setSpoken(selected);
              }
            }
          }} />
      </label>}
      <label>
        Rule type
        <select className="kd-select" value={category} disabled={disabled}
          onChange={event => setCategory(event.target.value)}>
          {types.map(([id, name]) => <option key={id} value={id}>{name}</option>)}
          {!types.some(([id]) => id === category) && <option>{category}</option>}
        </select>
      </label>
      <label>
        {snippet ? "Trigger phrase" : "When I say"}
        <input className="kd-input" value={spoken} disabled={disabled || Boolean(original)} dir="auto"
          placeholder={snippet ? "my sign off" : category === "acronym" ? "A P I" : "new york"}
          required spellCheck={false} onChange={event => setSpoken(event.target.value)} />
      </label>
      <label>
        {snippet ? "Expand to" : "Write instead"}
        <textarea className="kd-textarea" value={replacement} disabled={disabled} dir="auto"
          placeholder={snippet ? "Thanks for your time." : category === "acronym" ? "API" : "New York"}
          rows={snippet ? 4 : 2} required spellCheck={false}
          onChange={event => setReplacement(event.target.value)} />
      </label>
      <div className="ls-rule-note">
        {!editor.enabled ? "Personal Lexicon is turned off." : <>
          {(snippet || category === "acronym") && "Match the trigger exactly, including capitals. "}
          Rules apply to future cleaned text. Raw keeps the original.
        </>}
      </div>
      {prior && !original && <div className="ls-rule-warning">
        This replaces the saved rule for “{prior.spoken}” → “{prior.replacement}”.
      </div>}
      {error && <div role="alert">{error}</div>}
      <div className="ls-top">
        <span className="ls-quiet">{isTauriRuntime() ? "This device only" : "Sample · resets on reload"}</span>
        <button className="kd-btn kd-btn-primary" type="submit"
          disabled={disabled || !spoken.trim() || !replacement.trim()}>
          {editor.busy ? "Saving…" : prior ? "Update rule" : "Save rule"}
        </button>
      </div>
    </form>
  );
}
