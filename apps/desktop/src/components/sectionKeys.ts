import type { NavSection, OsSkin } from "../types/ipc";

export const sectionKeys: Record<NavSection, string> = {
  home: "1", lexicon: "2", doctor: "3", conductor: "4", history: "5",
};

// Option can produce a symbol instead of a digit on macOS. Elsewhere,
// AltGr is often reported as Ctrl + Alt or as the AltGraph modifier.
export function sectionKey(e: KeyboardEvent, os: OsSkin): NavSection | "theme" | undefined {
  if (!e.altKey || e.ctrlKey || e.metaKey || e.shiftKey || e.defaultPrevented ||
    e.isComposing || e.repeat || e.key === "Dead" || e.key === "Process") return;
  if (os !== "mac" && e.getModifierState("AltGraph")) return;
  const key = os === "mac" && /^Digit[1-5]$/.test(e.code) ? e.code.slice(-1)
    : os === "mac" && e.code === "KeyT" ? "t" : e.key.toLowerCase();
  if (key === "t") return "theme";
  return (Object.keys(sectionKeys) as NavSection[]).find((section) => sectionKeys[section] === key);
}
