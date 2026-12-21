import type { LexiconEntryDto } from "../types/ipc";

// Mirror the store's ASCII-only trigger identity for edit and undo prompts.
// Matching and applying a rule to dictation belong exclusively to the engine.
function key(phrase: string): string {
  return phrase.trim().replace(/[A-Z]/g, c => c.toLowerCase());
}

export function findRule(entries: LexiconEntryDto[], spoken: string): LexiconEntryDto | undefined {
  return entries.find(entry => key(entry.spoken) === key(spoken));
}

export function sameRule(a?: LexiconEntryDto, b?: LexiconEntryDto): boolean {
  return a === b || Boolean(a && b && a.id === b.id && a.spoken === b.spoken &&
    a.replacement === b.replacement && a.category === b.category && a.updatedAt === b.updatedAt);
}
