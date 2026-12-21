import { ListeningPanel, savedView, type ListeningView } from "./components/Listening";
import { useCallback, useEffect, useMemo, useState, useRef } from "react";
import { CapsuleHud } from "./components/CapsuleHud";
import { NavRail } from "./components/NavRail";
import { ConductorGateView } from "./views/ConductorGateView";
import { DoctorView } from "./views/DoctorView";
import { HistorySettingsView } from "./views/HistorySettingsView";
import { MicrophoneBar } from "./components/MicrophoneBar";
import { HomeView } from "./views/HomeView";
import { useLexiconEditor } from "./components/useLexiconEditor";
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
  loadHistoryAudio,
  openOsPermissionSettings,
  pickAndInstallModelArtifact,
  purgeAllHistory,
  recordConductorDecision,
  recoverHeldUtterance,
  removeHistorySession,
  selectLocalAsrModel,
  subscribeSessionState,
  updateCleanupDial,
  updateHotkeyBinding,
  updateHotkeyMode,
  type AppSnapshot,
  setLivePreview,
  pinListeningView,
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

  const [view, setView] = useState<ListeningView>(savedView);
  const [enabled, setEnabled] = useState(false);
  const [switching, setSwitching] = useState(false);
  const [restore, setRestore] = useState<[number, number] | null>(null);
  const [notice, setNotice] = useState("");
  const lastEvent = useRef(0);
  const rules = useLexiconEditor(lexicon, setLexicon,
    snapshot?.settings.privacy.personal_lexicon_enabled === true, setNotice);

  async function enable(next: boolean): Promise<boolean> {
    setSwitching(true);
    setNotice("");
    try {
      const result = await setLivePreview(next);
      setEnabled(result);
      if (next && !result) setNotice("Live drafts need the verified base.en Q5_1 model in History & Settings.");
      return result === next;
    } catch {
      setNotice("Draft setting unavailable. Check the local model and try again.");
      return false;
    } finally {
      setSwitching(false);
    }
  }

  async function changeView(next: ListeningView): Promise<void> {
    if (next === "compact" && enabled && !(await enable(false))) return;
    setView(next);
    try { localStorage.setItem("kd-listening-view", next); } catch { /* session only */ }
  }

  async function pin(): Promise<void> {
    try {
      const size = await pinListeningView(!restore, restore);
      setRestore(restore ? null : size);
    } catch { setNotice("This desktop could not change the window layout."); }
  }

  useEffect(() => {
    if (capsule.state !== "refused" || !capsule.expiresAtMs) return;
    const id = window.setTimeout(() => {
      setCapsule(c => c === capsule ? { state: "idle" } : c);
    }, Math.max(0, capsule.expiresAtMs - Date.now()));
    return () => clearTimeout(id);
  }, [capsule]);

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
    const sequence = lastEvent.current;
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
    if (sequence === lastEvent.current) setCapsule(cap);
    setHeldUtterances(held);
    setLexicon(lex);
    setDoctor(doc);
    setHistorySessions(hist);
    setAuditLog(audit);
  }, []);

  useEffect(() => {
    void refreshAll(osSkin).catch(() => setNotice("Could not load local desktop data."));
  }, [osSkin, refreshAll]);

  // Subscribe to live Tauri session-state stream + auto-poll doctor on window focus
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void subscribeSessionState((next) => {
      if (disposed) return;
      lastEvent.current++;
      setCapsule(next);
      if (next.state === "delivered" || next.state === "held" || next.state === "refused" || next.state === "error") {
        void fetchHeldUtterances().then(setHeldUtterances);
        void fetchRecentHistory(8).then(setHistorySessions);
      }
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });

    const onWindowFocus = () => {
      void fetchSystemDoctorReport(osSkin).then(setDoctor);
    };
    window.addEventListener("focus", onWindowFocus);
    return () => {
      disposed = true;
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

  async function handleRecoverHeld(id: string, copyOnly: boolean): Promise<void> {
    try {
      await recoverHeldUtterance(id, copyOnly);
      setHeldUtterances(await fetchHeldUtterances());
      setNotice(copyOnly ? "Copied to the clipboard." : "");
      if (!copyOnly) setCapsule(await fetchCapsuleState());
    } catch { setNotice("Recovery unavailable. Review held text or choose Copy."); }
  }

  async function handleDiscardHeld(id: string): Promise<void> {
    await discardHeldUtterance(id);
    const updatedHeld = await fetchHeldUtterances();
    setHeldUtterances(updatedHeld);
    setCapsule({ state: "idle" });
  }

  async function handleKeepRefused(): Promise<void> {
    if (capsule.utteranceId) await handleRecoverHeld(capsule.utteranceId, false);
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
            {notice || "Loading local desktop state…"}
          </div>
        </div>
      </main>
    );
  }

  const appName = snapshot.app_name;
  const engineLabel =
    snapshot.settings.first_run.selected_asr_model_id ?? "No model selected";
  const firstRun = snapshot.settings.first_run;
  const hotkeyDisplay = firstRun.hotkey_registered
    ? formatHotkeyForOs(snapshot.settings.hotkey.primary_binding, osSkin)
    : "Check shortcut";
  const toggle = snapshot.settings.hotkey.mode === "toggle";

  return (
    <div className="kd-shell" data-os={osSkin} data-pinned={Boolean(restore)}>
      {!restore && <NavRail
        activeSection={activeSection}
        appName={appName}
        engineLabel={engineLabel}
        heldCount={heldUtterances.length}
        osSkin={osSkin}
        themePref={themePref}
        onSelectSection={setActiveSection}
        onChangeOsSkin={setOsSkin}
        onChangeTheme={setThemePref}
      />}

      <div className="kd-stage">
        <CapsuleHud
          capsule={capsule}
          hotkeyLabel={hotkeyDisplay}
          view={view} enabled={enabled} pinned={Boolean(restore)} toggle={toggle}
          onPin={() => void pin()}
          onDismiss={() => setCapsule({ state: "idle" })}
          onKeepRefused={() => void handleKeepRefused()}
          onDiscardRefused={() => void handleDiscardRefused()}
          onNavigate={setActiveSection}
        />

        {notice && <div role="status" className="ls-notice">{notice} <button className="ls-link" onClick={() => setNotice("")}>Dismiss</button></div>}
        {!restore && rules.canUndo && <div className="ls-undo" role="status">
          <span>Lexicon rule saved</span>
          <button className="ls-link" disabled={rules.editor.busy} onClick={() => void rules.undo()}>Undo</button>
          <button className="ls-link" onClick={rules.dismiss}>Dismiss</button>
        </div>}
        {!restore && <main className="kd-content">
          {activeSection === "home" && (
            <HomeView
              toolbar={<MicrophoneBar capsule={capsule} ready={firstRun.asr_runtime?.adapter_ready === true} />}
              cleanupDial={snapshot.settings.cleanup.default_dial}
              cleanupPending={cleanupPending}
              doctor={doctor}
              modelReady={firstRun.asr_runtime?.adapter_ready === true}
              shortcutError={firstRun.hotkey_registration_error}
              heldUtterances={heldUtterances}
              historySessions={historySessions}
              hotkeyDisplay={hotkeyDisplay}
              toggle={toggle}
              editor={rules.editor}
              allowTeaching={["idle", "delivered", "held"].includes(capsule.state) && !doctor?.secureInputActive}
              onCycleHotkey={() => void handleCycleHotkey()}
              onCleanupChange={(dial) => void handleCleanupChange(dial)}
              onRecoverHeld={(id, copyOnly) => void handleRecoverHeld(id, copyOnly)}
              onDiscardHeld={(id) => void handleDiscardHeld(id)}
              onNavigate={setActiveSection}
            >
              <ListeningPanel view={view} change={v => void changeView(v)}
                enabled={enabled} enable={v => void enable(v)} capsule={capsule} busy={switching} />
            </HomeView>
          )}

          {activeSection === "lexicon" && (
            <LexiconView editor={rules.editor} onDelete={id => void rules.remove(id)} />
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
                if (enabled && !(await enable(false))) return;
                try { setSnapshot(await selectLocalAsrModel(modelId)); }
                catch { setNotice("Could not switch model. Finish dictation and check the model file."); }
              }}
              onInstallLocalModel={async (modelId) => {
                if (enabled && !(await enable(false))) return;
                try {
                  const next = await pickAndInstallModelArtifact(modelId);
                  if (next) setSnapshot(next);
                } catch { setNotice("Import failed. Choose the matching verified model file."); }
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
                  setHistoryNote("Audio is no longer available for this dictation.");
                } else {
                  setActiveAudio(asset);
                }
              }}
              onExportSession={async (sessionId) => {
                setHistoryNote(await exportHistoryItem(sessionId));
              }}
              onDeleteSession={async (sessionId) => {
                try {
                  setHistorySessions(await removeHistorySession(sessionId));
                  setActiveAudio(null);
                  setHeldUtterances(await fetchHeldUtterances());
                  setCapsule(c => c.utteranceId === sessionId ? { state: "idle" } : c);
                  setHistoryNote("Session deleted.");
                } catch { setHistoryNote("Could not delete this session. Finish dictating and retry."); }
              }}
              onPurgeHistory={async () => {
                try {
                  const result = await purgeAllHistory();
                  setHistorySessions([]);
                  setHeldUtterances([]);
                  setActiveAudio(null);
                  setHistoryNote(result);
                  setCapsule({ state: "idle" });
                } catch { setHistoryNote("Could not clear history. Finish dictating and retry."); }
              }}
              onRefreshHistory={async () => {
                setHistorySessions(await fetchRecentHistory(8));
              }}
            />
          )}
        </main>}
      </div>
    </div>
  );
}
