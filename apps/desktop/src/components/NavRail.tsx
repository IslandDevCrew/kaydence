import { sectionKeys } from "./sectionKeys";
import { BrandMarkV3, UiIcon, type UiIconName } from "./BrandMark";
import { isTauriRuntime } from "../types/ipc";
import type { NavSection, OsSkin, ThemePreference } from "../types/ipc";

const NAV_ITEMS: ReadonlyArray<{
  id: NavSection;
  label: string;
  icon: UiIconName;
}> = [
  { id: "home", label: "Dictate", icon: "home" },
  { id: "lexicon", label: "Personal Lexicon", icon: "lexicon" },
  { id: "doctor", label: "System Doctor", icon: "doctor" },
  { id: "conductor", label: "Conductor", icon: "conductor" },
  { id: "history", label: "History & Settings", icon: "history" },
];

export interface NavRailProps {
  activeSection: NavSection;
  appName: string;
  engineLabel: string;
  heldCount: number;
  osSkin: OsSkin;
  themePref: ThemePreference;
  onSelectSection: (section: NavSection) => void;
  onChangeOsSkin: (skin: OsSkin) => void;
  onChangeTheme: (theme: ThemePreference) => void;
}

export function NavRail({
  activeSection,
  appName,
  engineLabel,
  heldCount,
  osSkin,
  themePref,
  onSelectSection,
  onChangeOsSkin,
  onChangeTheme,
}: NavRailProps): JSX.Element {
  return (
    <aside className="kd-rail" aria-label={`${appName} primary navigation`}>
      <div className="kd-brand">
        <BrandMarkV3 className="kd-brand-icon" />
        <div className="kd-brand-text">
          <strong>{appName}</strong>
          <span>{engineLabel === "whisper-base-en-q5_1" ? "Whisper · Base EN" : engineLabel}</span>
        </div>
      </div>

      <nav className="kd-nav-list" aria-label="Sections">
        {NAV_ITEMS.map((item) => {
          const active = item.id === activeSection;
          return (
            <button
              key={item.id}
              type="button"
              aria-current={active ? "page" : undefined}
              aria-keyshortcuts={`Alt+${sectionKeys[item.id]}`}
              title={`${item.label} (${osSkin === "mac" ? "⌥" : "Alt+"}${sectionKeys[item.id]})`}
              className={active ? "kd-nav-btn is-active" : "kd-nav-btn"}
              onClick={() => onSelectSection(item.id)}
            >
              <span className="kd-nav-main">
                <UiIcon name={item.icon} className="kd-nav-icon" />
                <span>{item.label}</span>
              </span>
              {item.id === "home" && heldCount > 0 ? (
                <span className="kd-nav-count" title="Held utterances ready for 1-click recovery">
                  {heldCount}
                </span>
              ) : (
                <span className="kd-nav-shortcut" aria-hidden="true">
                  {osSkin === "mac" ? "⌥" : "Alt+"}{sectionKeys[item.id]}
                </span>
              )}
            </button>
          );
        })}
      </nav>

      <div className="kd-rail-controls">
        <div>
          <div className="kd-control-group-label">Theme</div>
          <div className="kd-mini-seg" role="group" aria-label="Color theme">
            {(
              [
                ["dark", "Dark"],
                ["light", "Light"],
                ["system", "Auto"],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                aria-pressed={themePref === id}
                onClick={() => onChangeTheme(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>

        {!isTauriRuntime() && <div>
          <div className="kd-control-group-label">Preview platform</div>
          <div className="kd-mini-seg" role="group" aria-label="Desktop OS skin">
            {(
              [
                ["mac", "macOS"],
                ["windows", "Win 11"],
                ["linux", "Linux"],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                aria-pressed={osSkin === id}
                onClick={() => onChangeOsSkin(id)}
              >
                {label}
              </button>
            ))}
          </div>
        </div>}

        <div className="kd-rail-trust">
          <span className="kd-status-dot" aria-hidden="true" />
          <span>{isTauriRuntime() ? "Local model · no account" : "Design preview"}</span>
        </div>
      </div>
    </aside>
  );
}
