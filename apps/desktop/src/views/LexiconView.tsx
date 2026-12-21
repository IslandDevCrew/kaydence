import { useState } from "react";
import { LexiconForm, type RuleEditor } from "../components/LexiconForm";

export function LexiconView({ editor, onDelete }: {
  editor: RuleEditor;
  onDelete: (id: string) => void;
}): JSX.Element {
  const [editId, setEditId] = useState("");
  const [filter, setFilter] = useState("");
  const [removing, setRemoving] = useState("");
  const original = editor.entries.find(entry => entry.id === editId);
  const query = filter.trim().toLowerCase();
  const visible = editor.entries.filter(entry =>
    [entry.spoken, entry.replacement, entry.category].some(field => field?.toLowerCase().includes(query)));
  return (
    <div className="ls-lexicon">
      <header className="kd-view-head">
        <div>
          <div className="kd-eyebrow">Local · Text only</div>
          <h1>Personal Lexicon</h1>
          <p>Correct a name, keep an acronym or expand a short phrase into a snippet.</p>
        </div>
      </header>
      <div className="kd-two-col">
        <section className="kd-card" aria-label="Personal Lexicon entries">
          <div className="ls-top">
            <strong>Saved rules · {visible.length}</strong>
            <input type="search" className="kd-input" placeholder="Search rules"
              aria-label="Filter Personal Lexicon" value={filter} autoComplete="off"
              onChange={event => setFilter(event.target.value)} />
          </div>
          {!visible.length && <p className="ls-rule-note">
            {query ? "No matching rules." : "Add a rule here or choose Teach correction after you dictate."}
          </p>}
          {visible.map(item => (
            <div className="kd-list-row" key={item.id}>
              <div className="ls-rule-pair">
                <small>{item.category || "term"}</small>
                <div dir="auto">{item.spoken} → <strong>{item.replacement}</strong></div>
              </div>
              {removing === item.id ? <>
                <button className="kd-btn" disabled={editor.busy} onClick={() => setRemoving("")}>Cancel</button>
                <button className="kd-btn" disabled={editor.busy}
                  onClick={() => { setRemoving(""); onDelete(item.id); }}>Confirm delete</button>
              </> : <>
                <button className="kd-btn" disabled={editor.busy || !editor.enabled}
                  onClick={() => { setEditId(item.id); setRemoving(""); }}>Edit</button>
                <button className="ls-link" disabled={editor.busy || !editor.enabled}
                  onClick={() => setRemoving(item.id)}>Delete</button>
              </>}
            </div>
          ))}
        </section>
        <section className="kd-card kd-card-elev" aria-label="Add or update lexicon term">
          <div className="ls-top">
            <div className="kd-eyebrow">{original ? "Edit rule" : "New rule"}</div>
            {original && <button className="ls-link" disabled={editor.busy} onClick={() => setEditId("")}>Cancel edit</button>}
          </div>
          <LexiconForm key={original?.id ?? "new"} editor={editor} original={original} onFinish={() => setEditId("")} />
        </section>
      </div>
    </div>
  );
}
