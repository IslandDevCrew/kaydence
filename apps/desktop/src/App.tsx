import { useCallback, useEffect, useMemo, useState } from "react";
import { CapsuleHud } from "./components/CapsuleHud";
import { NavRail } from "./components/NavRail";
import { ConductorGateView } from "./views/ConductorGateView";
import { DoctorView } from "./views/DoctorView";
import { HistorySettingsView } from "./views/HistorySettingsView";
import { HomeView } from "./views/HomeView";
import { LexiconView } from "./views/LexiconView";
import {
  detectRuntimeOs,
  discardHeldUtterance,
  evaluateConductorProposal,
  exportHistoryItem,
  exportRedactedDiagnostics,
  fetchAppSnapshot,
  fetchCapsuleState,
  fetchConductorAuditLog,
  fetchHeldUtterances,
  fetchPersonalLexicon,
  fetchRecentHistory,
  fetchSystemDoctorReport,
  isTauriRuntime,
  loadHistoryAudio,
  openOsPermissionSettings,
  pickAndInstallModelArtifact,
  purgeAllHistory,
  recordConductorDecision,
  recoverHeldUtterance,
  removeHistorySession,
  removePersonalLexicon,
  selectLocalAsrModel,
  subscribeSessionState,
  updateCleanupDial,
  updateHotkeyBinding,
  updateHotkeyMode,
  upsertPersonalLexicon,
  type AppSnapshot,
  type CapsuleStateKind,
  type CapsuleStateSnapshot,
  type CleanupDial,
  type ConductorAuditEntry,
  type ConductorTier,
  type HeldUtteranceDto,
  type HistoryAudioAsset,
  type HistorySession,
  type HotkeyMode,
  type LexiconEntryDto,
  type NavSection,
  type OsSkin,
  type SystemDoctorReport,
  type ThemePreference,
} from "./types/ipc";

function formatHotkeyForOs(binding: string, osSkin: OsSkin): string {
  if (osSkin === "linux" && binding === "RightAlt") return "F10";
  if (binding === "RightAlt") return osSkin === "mac" ? "Right ⌥" : "Right Alt";
  return binding;
}

export function App(): JSX.Element {
  const detectedOs = useMemo(detectRuntimeOs, []);
  const [osSkin, setOsSkin] = useState<OsSkin>(detectedOs);
  const [themePref, setThemePref] = useState<ThemePreference>(() => {
    try {
      const saved = window.localStorage.getItem("kd-theme");
      if (saved === "dark" || saved === "light" || saved === "system") return saved;
    } catch {
      // Ignore storage access errors in locked webviews
    }
    return "dark";
  });
  const [activeSection, setActiveSection] = useState<NavSection>("home");

  const [snapshot, setSnapshot] = useState<AppSnapshot | null>(null);
  const [capsule, setCapsule] = useState<CapsuleStateSnapshot>({ state: "idle" });
  const [heldUtterances, setHeldUtterances] = useState<HeldUtteranceDto[]>([]);
  const [lexicon, setLexicon] = useState<LexiconEntryDto[]>([]);
  const [doctor, setDoctor] = useState<SystemDoctorReport | null>(null);
  const [historySessions, setHistorySessions] = useState<HistorySession[]>([]);
  const [auditLog, setAuditLog] = useState<ConductorAuditEntry[]>([]);
  const [activeAudio, setActiveAudio] = useState<HistoryAudioAsset | null>(null);
  const [historyNote, setHistoryNote] = useState<string | null>(null);
  const [cleanupPending, setCleanupPending] = useState(false);

  // Sync data-theme on <html>
  useEffect(() => {
    const root = document.documentElement;
    if (themePref === "system") {
      root.removeAttribute("data-theme");
    } else {
      root.setAttribute("data-theme", themePref);
    }
    try {
      window.localStorage.setItem("kd-theme", themePref);
    } catch {
      // Ignore storage errors
    }
  }, [themePref]);

  const refreshAll = useCallback(async (skin: OsSkin) => {
    const [snap, cap, held, lex, doc, hist, audit] = await Promise.all([
      fetchAppSnapshot(),
      fetchCapsuleState(),
      fetchHeldUtterances(),
      fetchPersonalLexicon(),
      fetchSystemDoctorReport(skin),
      fetchRecentHistory(8),
      fetchConductorAuditLog(),
    ]);
    setSnapshot(snap);
    setCapsule(cap);
    setHeldUtterances(held);
    setLexicon(lex);
    setDoctor(doc);
    setHistorySessions(hist);
    setAuditLog(audit);
  }, []);

  useEffect(() => {
    void refreshAll(osSkin);
  }, [osSkin, refreshAll]);

  // Subscribe to live Tauri session-state stream + auto-poll doctor on window focus
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    void subscribeSessionState((next) => {
      setCapsule(next);
      if (next.state === "delivered" || next.state === "held" || next.state === "refused") {
        void fetchHeldUtterances().then(setHeldUtterances);
        void fetchRecentHistory(8).then(setHistorySessions);
      }
    }).then((fn) => {
      unlisten = fn;
    });

    const onWindowFocus = () => {
      void fetchSystemDoctorReport(osSkin).then(setDoctor);
    };
    window.addEventListener("focus", onWindowFocus);
    return () => {
      unlisten?.();
      window.removeEventListener("focus", onWindowFocus);
    };
  }, [osSkin]);

  // Keyboard navigation: Alt+1..5 switches views, Alt+T cycles Dark/Light
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (!e.altKey) return;
      if (e.key === "1") { e.preventDefault(); setActiveSection("home"); }
      if (e.key === "2") { e.preventDefault(); setActiveSection("lexicon"); }
      if (e.key === "3") { e.preventDefault(); setActiveSection("doctor"); }
      if (e.key === "4") { e.preventDefault(); setActiveSection("conductor"); }
      if (e.key === "5") { e.preventDefault(); setActiveSection("history"); }
      if (e.key === "t" || e.key === "T") {
        e.preventDefault();
        setThemePref((cur) => (cur === "dark" ? "light" : "dark"));
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  function handleSimulateCapsule(kind: CapsuleStateKind): void {
    if (kind === "refused") {
      setCapsule({
        state: "refused",
        reason: "secure_field",
        expiresAtMs: Date.now() + 15_000,
        utteranceId: "refused_transient",
      });
      return;
    }
    if (kind === "held") {
      const sample = heldUtterances[0] ?? {
        id: "held_sim_01",
        text: "Run cargo test across the workspace before tagging the release candidate.",
        reason: "focus_changed",
        targetApp: "Cursor",
      };
      if (heldUtterances.length === 0) {
        setHeldUtterances([sample]);
      }
      setCapsule({
        state: "held",
        text: sample.text,
        reason: sample.reason,
        utteranceId: sample.id,
      });
      return;
    }
    if (kind === "delivered") {
      setCapsule({
        state: "delivered",
        text: "Ship the verified three-OS release train, and keep held recovery one click away.",
        latencyMs: osSkin === "mac" ? 46 : osSkin === "windows" ? 622 : 742,
      });
      return;
    }
    setCapsule({ state: kind, rms: 0.68 });
  }

  async function handleRecoverHeld(id: string, copyOnly: boolean): Promise<void> {
    const recovered = await recoverHeldUtterance(id, copyOnly);
    const updatedHeld = await fetchHeldUtterances();
    setHeldUtterances(updatedHeld);
    if (!copyOnly) {
      setCapsule({
        state: "delivered",
        text: recovered || "Recovered held dictation into focused target.",
        latencyMs: 36,
      });
    }
  }

  async function handleDiscardHeld(id: string): Promise<void> {
    await discardHeldUtterance(id);
    const updatedHeld = await fetchHeldUtterances();
    setHeldUtterances(updatedHeld);
    setCapsule({ state: "idle" });
  }

  async function handleKeepRefused(): Promise<void> {
    if (isTauriRuntime() && capsule.utteranceId) {
      const keptText = await recoverHeldUtterance(capsule.utteranceId, false);
      const updatedHeld = await fetchHeldUtterances();
      setHeldUtterances(updatedHeld);
      setCapsule({
        state: "held",
        text: keptText || capsule.text,
        reason: capsule.reason ?? "secure_field_kept",
        utteranceId: capsule.utteranceId,
      });
      return;
    }
    const kept: HeldUtteranceDto = {
      id: capsule.utteranceId ?? `held_kept_${Date.now()}`,
      text:
        capsule.text ?? "Held explicitly by operator after secure-field warning.",
      reason: capsule.reason ?? "secure_field_kept",
      targetApp: "Protected input",
    };
    setHeldUtterances((prev) => [kept, ...prev.filter((item) => item.id !== kept.id)]);
    setCapsule({
      state: "held",
      text: kept.text,
      reason: kept.reason,
      utteranceId: kept.id,
    });
  }

  async function handleDiscardRefused(): Promise<void> {
    if (capsule.utteranceId) {
      await discardHeldUtterance(capsule.utteranceId);
      const updatedHeld = await fetchHeldUtterances();
      setHeldUtterances(updatedHeld);
    }
    setCapsule({ state: "idle" });
  }

  async function handleCleanupChange(dial: CleanupDial): Promise<void> {
    setCleanupPending(true);
    try {
      const next = await updateCleanupDial(dial);
      setSnapshot(next);
    } finally {
      setCleanupPending(false);
    }
  }

  async function handleCycleHotkey(): Promise<void> {
    if (!snapshot) return;
    const opts = snapshot.settings.hotkey.primary_binding_options;
    if (!opts.length) return;
    const idx = opts.findIndex((o) => o.id === snapshot.settings.hotkey.primary_binding);
    const nextOpt = opts[(idx + 1) % opts.length];
    const nextSnap = await updateHotkeyBinding(nextOpt.id);
    setSnapshot(nextSnap);
  }

  if (!snapshot) {
    return (
      <main className="kd-shell" data-os={osSkin}>
        <div className="kd-content">
          <div className="kd-card" role="status">
            Loading local desktop state…
          </div>
        </div>
      </main>
    );
  }

  const appName = snapshot.app_name;
  const engineLabel =
    snapshot.settings.first_run.selected_asr_model_id ?? "whisper-base-en-q5_1";
  const hotkeyDisplay = formatHotkeyForOs(snapshot.settings.hotkey.primary_binding, osSkin);
  const hotkeyModeLabel =
    snapshot.settings.hotkey.mode === "push_to_talk" ? "Push-to-talk" : "Toggle mode";

  return (
    <div className="kd-shell" data-os={osSkin}>
      <NavRail
        activeSection={activeSection}
        appName={appName}
        engineLabel={engineLabel}
        heldCount={heldUtterances.length}
        osSkin={osSkin}
        themePref={themePref}
        onSelectSection={setActiveSection}
        onChangeOsSkin={setOsSkin}
        onChangeTheme={setThemePref}
      />

      <div className="kd-stage">
        <CapsuleHud
          capsule={capsule}
          hotkeyLabel={hotkeyDisplay}
          latestHeld={heldUtterances[0] ?? null}
          onSimulateState={handleSimulateCapsule}
          onRecoverHeld={(id, copyOnly) => void handleRecoverHeld(id, copyOnly)}
          onDiscardHeld={(id) => void handleDiscardHeld(id)}
          onKeepRefused={() => void handleKeepRefused()}
          onDiscardRefused={() => void handleDiscardRefused()}
          onNavigate={setActiveSection}
        />

        <main className="kd-content">
          {activeSection === "home" && (
            <HomeView
              cleanupDial={snapshot.settings.cleanup.default_dial}
              cleanupPending={cleanupPending}
              doctor={doctor}
              engineLabel={engineLabel}
              heldUtterances={heldUtterances}
              historySessions={historySessions}
              hotkeyDisplay={hotkeyDisplay}
              hotkeyModeLabel={hotkeyModeLabel}
              lexiconCount={lexicon.length}
              osSkin={osSkin}
              onCycleHotkey={() => void handleCycleHotkey()}
              onCleanupChange={(dial) => void handleCleanupChange(dial)}
              onRecoverHeld={(id, copyOnly) => void handleRecoverHeld(id, copyOnly)}
              onDiscardHeld={(id) => void handleDiscardHeld(id)}
              onNavigate={setActiveSection}
            />
          )}

          {activeSection === "lexicon" && (
            <LexiconView
              entries={lexicon}
              onUpsert={async (spoken, replacement, category) => {
                await upsertPersonalLexicon(spoken, replacement, category);
                setLexicon(await fetchPersonalLexicon());
              }}
              onDelete={async (id) => {
                await removePersonalLexicon(id);
                setLexicon(await fetchPersonalLexicon());
              }}
            />
          )}

          {activeSection === "doctor" && (
            <DoctorView
              doctor={doctor}
              osSkin={osSkin}
              onRefreshDoctor={async () => {
                setDoctor(await fetchSystemDoctorReport(osSkin));
              }}
              onOpenOsSettings={openOsPermissionSettings}
              onExportDiagnostics={() =>
                exportRedactedDiagnostics(osSkin, snapshot.settings.cleanup.default_dial)
              }
            />
          )}

          {activeSection === "conductor" && (
            <ConductorGateView
              auditLog={auditLog}
              hotkeyDisplay={hotkeyDisplay}
              onEvaluate={evaluateConductorProposal}
              onRecordDecision={async (params: {
                proposalId: string;
                canonicalHash: string;
                tier: ConductorTier;
                approved: boolean;
                summary: string;
                targetHost: string;
              }) => {
                await recordConductorDecision(params);
                setAuditLog(await fetchConductorAuditLog());
              }}
            />
          )}

          {activeSection === "history" && (
            <HistorySettingsView
              activeAudio={activeAudio}
              historyNote={historyNote}
              sessions={historySessions}
              snapshot={snapshot}
              onSelectModel={async (modelId) => {
                setSnapshot(await selectLocalAsrModel(modelId));
              }}
              onInstallLocalModel={async (modelId) => {
                const next = await pickAndInstallModelArtifact(modelId);
                if (next) setSnapshot(next);
              }}
              onChangeHotkeyBinding={async (binding) => {
                setSnapshot(await updateHotkeyBinding(binding));
              }}
              onChangeHotkeyMode={async (mode: HotkeyMode) => {
                setSnapshot(await updateHotkeyMode(mode));
              }}
              onPlayAudio={async (sessionId) => {
                const asset = await loadHistoryAudio(sessionId);
                if (!asset) {
                  setHistoryNote("Ephemeral WAL audio was already unlinked after safe delivery.");
                } else {
                  setActiveAudio(asset);
                }
              }}
              onExportSession={async (sessionId) => {
                setHistoryNote(await exportHistoryItem(sessionId));
              }}
              onDeleteSession={async (sessionId) => {
                setHistorySessions(await removeHistorySession(sessionId));
              }}
              onPurgeHistory={async () => {
                setHistoryNote(await purgeAllHistory());
                setHistorySessions([]);
              }}
              onRefreshHistory={async () => {
                setHistorySessions(await fetchRecentHistory(8));
              }}
            />
          )}
        </main>
      </div>
    </div>
  );
}
