export function BrandMarkV3({ className }: { className?: string }): JSX.Element {
  return (
    <svg viewBox="0 0 512 512" aria-hidden="true" className={className}>
      <defs>
        <linearGradient id="kdm-ground" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0" stopColor="var(--mark-ground-a)" />
          <stop offset="1" stopColor="var(--mark-ground-b)" />
        </linearGradient>
        <linearGradient id="kdm-wave" x1="75" y1="256" x2="229" y2="256" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor="var(--mark-wave-a)" />
          <stop offset="1" stopColor="var(--mark-wave-b)" />
        </linearGradient>
        <linearGradient id="kdm-up" x1="292" y1="256" x2="430" y2="144" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor="var(--mark-up-a)" />
          <stop offset="1" stopColor="var(--mark-up-b)" />
        </linearGradient>
        <linearGradient id="kdm-down" x1="292" y1="256" x2="430" y2="368" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor="var(--mark-down-a)" />
          <stop offset="1" stopColor="var(--mark-down-b)" />
        </linearGradient>
      </defs>
      <rect x="16" y="16" width="480" height="480" rx="108" fill="url(#kdm-ground)" />
      <g stroke="url(#kdm-wave)" strokeWidth="18" strokeLinecap="round" fill="none">
        <path d="M84 256v.01" />
        <path d="M118 220v72" />
        <path d="M152 170v172" />
        <path d="M186 196v120" />
        <path d="M220 226v60" />
      </g>
      <g stroke="var(--mark-caret)" strokeLinecap="round" fill="none">
        <path strokeWidth="14" d="M260 166v180" />
        <path strokeWidth="12" d="M244 162h32M244 350h32" />
      </g>
      <path d="M292 256 376 144q4-5 10-5h46q10 0 4 8L354 256z" fill="url(#kdm-up)" />
      <path d="M292 256h62l82 109q6 8-4 8h-46q-6 0-10-5z" fill="url(#kdm-down)" />
      <path d="M292 256h62l-16 21h-30z" fill="var(--mark-fold)" fillOpacity="0.3" />
    </svg>
  );
}

export function BrandGlyphMonoV3({
  size = 16,
  className,
}: {
  size?: number;
  className?: string;
}): JSX.Element {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 512 512"
      aria-hidden="true"
      className={className}
      style={{ flex: "none" }}
    >
      <g fill="none" stroke="currentColor" strokeLinecap="round">
        <path strokeWidth="44" d="M64 202v108M136 124v264" />
        <path strokeWidth="32" d="M216 96v320" />
        <path strokeWidth="28" d="M188 86h56M188 426h56" />
      </g>
      <path fill="currentColor" d="M268 256 376 64h92L360 256l108 192h-92z" />
    </svg>
  );
}

export type UiIconName = "home" | "lexicon" | "doctor" | "conductor" | "history" | "lock";

export function UiIcon({ name, className }: { name: UiIconName; className?: string }): JSX.Element {
  if (name === "home") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true" className={className} fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
        <path d="M4 11l8-7 8 7v9H4z" />
      </svg>
    );
  }
  if (name === "lexicon") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true" className={className} fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
        <path d="M4 5h16v14H4z" />
        <path d="M8 9h8M8 13h5" />
      </svg>
    );
  }
  if (name === "doctor") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true" className={className} fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
        <path d="M12 3l8 3v6c0 5-3.5 7.5-8 9-4.5-1.5-8-4-8-9V6z" />
        <path d="M9 12l2 2 4-4" />
      </svg>
    );
  }
  if (name === "conductor") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true" className={className} fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
        <rect x="4" y="4" width="16" height="16" rx="2" />
        <path d="M8 10l3 2-3 2M13 14h3" />
      </svg>
    );
  }
  if (name === "lock") {
    return (
      <svg viewBox="0 0 24 24" aria-hidden="true" className={className} width="15" height="15" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" style={{ flex: "none" }}>
        <rect x="5" y="11" width="14" height="9" rx="2" />
        <path d="M8 11V8a4 4 0 0 1 8 0v3" />
      </svg>
    );
  }
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true" className={className} fill="none" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" strokeLinejoin="round">
      <circle cx="12" cy="12" r="8" />
      <path d="M12 8v4l3 2" />
    </svg>
  );
}
