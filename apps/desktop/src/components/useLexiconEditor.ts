import { useState } from "react";
import {
  fetchPersonalLexicon, removePersonalLexicon, upsertPersonalLexicon, type LexiconEntryDto,
} from "../types/ipc";
import type { RuleEditor } from "./LexiconForm";
import { findRule, sameRule } from "./lexiconFormState";

interface Edit {
  saved: LexiconEntryDto;
  previous?: LexiconEntryDto;
}

export function useLexiconEditor(entries: LexiconEntryDto[], update: (rows: LexiconEntryDto[]) => void,
  enabled: boolean, notify: (message: string) => void) {
  const [busy, setBusy] = useState(false);
  const [edit, setEdit] = useState<Edit | null>(null);

  // Never treat an unreadable store as an empty one or undo over a newer edit.
  async function current(spoken: string, expected?: LexiconEntryDto) {
    const rows = await fetchPersonalLexicon(true);
    if (!sameRule(findRule(rows, spoken), expected)) {
      update(rows);
      setEdit(null);
      throw new Error("The rule changed.");
    }
    return rows;
  }

  const onSave: RuleEditor["onSave"] = async (spoken, replacement, category, previous) => {
    if (!enabled || busy) throw new Error("Rule editor unavailable.");
    setBusy(true);
    try {
      const rows = await current(spoken, previous);
      const saved = await upsertPersonalLexicon(spoken, replacement, category);
      update([saved, ...rows.filter(row => row.id !== saved.id)]);
      setEdit({ saved, previous });
    } finally { setBusy(false); }
  };

  async function undo() {
    if (!edit || busy || !enabled) return;
    setBusy(true);
    const { saved, previous } = edit;
    try {
      const rows = await current(saved.spoken, saved);
      const others = rows.filter(row => row.id !== saved.id);
      if (previous) {
        const restored = await upsertPersonalLexicon(previous.spoken, previous.replacement, previous.category ?? null);
        update([restored, ...others]);
      } else {
        await removePersonalLexicon(saved.id);
        update(others);
      }
      setEdit(null);
      notify("Undid the last lexicon change.");
    } catch {
      notify("Couldn’t undo this change. Check your saved rules.");
    } finally { setBusy(false); }
  }

  async function remove(id: string) {
    const rule = entries.find(entry => entry.id === id);
    if (!enabled || busy || !rule) return;
    setBusy(true);
    try {
      const rows = await current(rule.spoken, rule);
      await removePersonalLexicon(id);
      update(rows.filter(row => row.id !== id));
      setEdit(null);
    } catch {
      notify("Couldn’t delete this rule. Check your saved rules.");
    } finally { setBusy(false); }
  }

  const editor: RuleEditor = { entries, enabled, busy, onSave };
  return { editor, remove, undo, canUndo: enabled && Boolean(edit), dismiss: () => setEdit(null) };
}
