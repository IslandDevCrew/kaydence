import { useState, type FormEvent } from "react";
import type { LexiconEntryDto } from "../types/ipc";

const CATEGORIES = ["Engineering", "Names", "Platform", "Security", "Custom"] as const;

export interface LexiconViewProps {
  entries: LexiconEntryDto[];
  onUpsert: (spoken: string, replacement: string, category: string | null) => Promise<void>;
  onDelete: (id: string) => Promise<void>;
}

export function LexiconView({
  entries,
  onUpsert,
  onDelete,
}: LexiconViewProps): JSX.Element {
  const [spoken, setSpoken] = useState("");
  const [replacement, setReplacement] = useState("");
  const [category, setCategory] = useState<string>("Engineering");
  const [filter, setFilter] = useState("");
  const [busy, setBusy] = useState(false);

  const visibleEntries = entries.filter((entry) => {
    if (!filter.trim()) return true;
    const q = filter.trim().toLowerCase();
    return (
      entry.spoken.toLowerCase().includes(q) ||
      entry.replacement.toLowerCase().includes(q) ||
      (entry.category ?? "").toLowerCase().includes(q)
    );
  });

  async function handleSubmit(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (!spoken.trim() || !replacement.trim()) return;
    setBusy(true);
    try {
      await onUpsert(spoken.trim(), replacement.trim(), category || null);
      setSpoken("");
      setReplacement("");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: "12px" }}>
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">Lexical Vocabulary · Formerly Voiceprint (D4)</div>
          <h1>Personal Lexicon</h1>
          <p>
            Deterministic spoken-phrase to written-term mapping applied locally after ASR.
            Never records, extracts, or stores speaker embeddings or acoustic voiceprints.
          </p>
        </div>
        <span className="kd-badge kd-badge-good">
          Text-Only · Zero Biometric Data
        </span>
      </header>

      <div className="kd-two-col">
        <section className="kd-card" aria-label="Personal Lexicon entries">
          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: "10px",
              marginBottom: "10px",
            }}
          >
            <strong style={{ fontSize: "var(--text-sm)" }}>
              Active Terms ({visibleEntries.length})
            </strong>
            <input
              type="search"
              className="kd-input"
              style={{ maxWidth: "210px" }}
              placeholder="Filter spoken or written…"
              aria-label="Filter Personal Lexicon"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
            />
          </div>

          {visibleEntries.length === 0 ? (
            <p style={{ margin: 0, fontSize: "var(--text-xs)", color: "var(--muted)" }}>
              No matching lexicon entries. Add a custom phrase on the right.
            </p>
          ) : (
            visibleEntries.map((item) => (
              <div className="kd-list-row" key={item.id}>
                <div style={{ minWidth: 0, flex: 1 }}>
                  <div style={{ display: "flex", alignItems: "center", gap: "8px", flexWrap: "wrap" }}>
                    <code style={{ fontSize: "var(--text-xs)", color: "var(--muted)" }}>
                      “{item.spoken}”
                    </code>
                    <span aria-hidden="true">→</span>
                    <strong style={{ fontSize: "var(--text-sm)" }}>{item.replacement}</strong>
                    {item.category ? <span className="kd-badge">{item.category}</span> : null}
                  </div>
                </div>
                <div style={{ display: "flex", gap: "5px" }}>
                  <button
                    type="button"
                    className="kd-btn"
                    style={{ minHeight: "24px" }}
                    onClick={() => {
                      setSpoken(item.spoken);
                      setReplacement(item.replacement);
                      setCategory(item.category ?? "Custom");
                    }}
                  >
                    Edit
                  </button>
                  <button
                    type="button"
                    className="kd-btn"
                    style={{ minHeight: "24px", color: "var(--danger-ink)" }}
                    onClick={() => void onDelete(item.id)}
                  >
                    Delete
                  </button>
                </div>
              </div>
            ))
          )}
        </section>

        <section className="kd-card kd-card-elev" aria-label="Add or update lexicon term">
          <div className="kd-eyebrow">Add or Update Term</div>
          <form
            onSubmit={(e) => void handleSubmit(e)}
            style={{ display: "flex", flexDirection: "column", gap: "9px", marginTop: "8px" }}
          >
            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>When ASR hears</span>
              <input
                type="text"
                className="kd-input"
                placeholder="e.g. noise double x"
                value={spoken}
                onChange={(e) => setSpoken(e.target.value)}
                required
              />
            </label>

            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>Always write</span>
              <input
                type="text"
                className="kd-input"
                placeholder="e.g. Noise_XX"
                value={replacement}
                onChange={(e) => setReplacement(e.target.value)}
                required
              />
            </label>

            <label style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
              <span style={{ fontSize: "var(--text-xs)", fontWeight: 600 }}>Category</span>
              <select
                className="kd-select"
                value={category}
                onChange={(e) => setCategory(e.target.value)}
              >
                {CATEGORIES.map((cat) => (
                  <option key={cat} value={cat}>
                    {cat}
                  </option>
                ))}
              </select>
            </label>

            <button
              type="submit"
              className="kd-btn kd-btn-primary"
              disabled={busy || !spoken.trim() || !replacement.trim()}
            >
              {busy ? "Saving…" : "Save Lexicon Entry"}
            </button>
          </form>

          <p
            style={{
              margin: "10px 0 0",
              paddingTop: "8px",
              borderTop: "1px solid var(--line)",
              fontSize: "var(--text-2xs)",
              color: "var(--muted)",
            }}
          >
            BIPA &amp; GDPR Biometric Guarantee: Only plain UTF-8 token replacements live in local
            settings. Zero acoustic templates ever exist in memory or on disk.
          </p>
        </section>
      </div>
    </div>
  );
}
