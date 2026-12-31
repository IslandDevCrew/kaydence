import { ListeningPanel, savedView, type ListeningView } from "./components/Listening";
import { useCallback, useEffect, useMemo, useState, useRef } from "react";
import { HeldCards } from "./components/HeldCards";
import { CapsuleHud } from "./components/CapsuleHud";
import { NavRail } from "./components/NavRail";
import { sectionKey } from "./components/sectionKeys";
import { ConductorGateView } from "./views/ConductorGateView";
import { DoctorView } from "./views/DoctorView";
import { HistorySettingsView } from "./views/HistorySettingsView";
import { MicrophoneBar } from "./components/MicrophoneBar";
import { SpeechModel, type ModelAction } from "./components/SpeechModel";
import { draftsAvailable, modelReady } from "./components/modelSetup";
import { HomeView } from "./views/HomeView";
import { useLexiconEditor } from "./components/useLexiconEditor";
import { LexiconView } from "./views/LexiconView";
import {
  detectRuntimeOs,
  discardHeldUtterance,
  downloadModel,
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
  recheckModel,
  recordConductorDecision,
  recoverHeldUtterance,
  removeHistorySession,
  selectLocalAsrModel,
  subscribeSessionState,
  updateCleanupDial,
  updateFocusPolicy,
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
  const [heldUnavailable, setHeldUnavailable] = useState(false);
  const [review, setReview] = useState(false);
  const [connected, setConnected] = useState(false);
  const heldVersion = useRef(0);
  const [changingLayout, setChangingLayout] = useState(false);
  const [lexicon, setLexicon] = useState<LexiconEntryDto[]>([]);
  const [doctor, setDoctor] = useState<SystemDoctorReport | null>(null);
  const [historySessions, setHistorySessions] = useState<HistorySession[]>([]);
  const [auditLog, setAuditLog] = useState<ConductorAuditEntry[]>([]);
  const [activeAudio, setActiveAudio] = useState<HistoryAudioAsset | null>(null);
  const [historyNote, setHistoryNote] = useState<string | null>(null);
  const [pending, setPending] = useState<ModelAction | "settings" | null>(null);
  const settingsLock = useRef(false);
  const doctorRequest = useRef(0);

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

  // All reads share one generation. Even a successful old read cannot bring
  // back a discarded draft or clear a newer failure.
  const refreshHeld = useCallback(async () => {
    const version = ++heldVersion.current;
    try {
      const entries = await fetchHeldUtterances();
      if (version !== heldVersion.current) return;
      setHeldUtterances(entries);
      setHeldUnavailable(false);
      if (!entries.length) setReview(false);
      return entries.length > 0 ? version : undefined;
    } catch {
      if (version !== heldVersion.current) return;
      setHeldUnavailable(true);
      setReview(false);
    }
  }, []);

  const reviewing = review && connected && !heldUnavailable && !!doctor && !doctor.secureInputActive &&
    !["arming", "listening", "processing", "refused", "model_loading"].includes(capsule.state);

  // Serialize resize requests. Review may close while a compositor is still
  // applying the previous resize. Never overwrite the original restore size.
  const layout = useRef(Promise.resolve());
  const lastLayout = useRef(false);
  async function pin(): Promise<void> {
    if (changingLayout) return;
    setChangingLayout(true);
    try {
      await layout.current;
      const size = await pinListeningView(!restore, restore);
      setRestore(restore ? null : size);
    } catch { setNotice("This desktop could not change the window layout."); }
    finally { setChangingLayout(false); }
  }

  useEffect(() => {
    if (!reviewing) setReview(false);
    if (lastLayout.current === reviewing) return;
    lastLayout.current = reviewing;
    if (restore) {
      layout.current = layout.current.then(async () => {
        try { await pinListeningView(true, null, reviewing); }
        catch { setNotice("Couldn’t resize the strip. Resize this window manually."); }
      });
    }
    if (!reviewing && document.hasFocus()) {
      document.querySelector<HTMLButtonElement>(".voice-review, .ls-pin")?.focus({ preventScroll: true });
    }
  }, [reviewing, restore]);

  async function openReview() {
    if (heldUnavailable) { await refreshHeld(); return; }
    if (!connected || changingLayout) return;
    // A click is permission to review the current receipt only. A newly
    // started capture, a newer read or a failed check supersedes the click.
    const sequence = lastEvent.current;
    const [version, latest, report] = await Promise.all([
      refreshHeld(), fetchCapsuleState(), refreshDoctor(),
    ]);
    if (!version || version !== heldVersion.current || sequence !== lastEvent.current) return;
    if (!latest || !report) {
      setNotice("Couldn’t verify the desktop state. Try Review again.");
      return;
    }
    setCapsule(latest);
    if (report.secureInputActive) {
      setNotice("Switch away from protected input before reviewing drafts.");
      return;
    }
    setNotice("");
    setReview(true);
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

  const refreshDoctor = useCallback(async () => {
    // The native report refreshes both permission and hotkey evidence. A
    // slower response must not undo a successful practice check or rebind.
    const request = ++doctorRequest.current;
    const report = await fetchSystemDoctorReport(osSkin);
    if (request !== doctorRequest.current) return null;
    setDoctor(report);
    return report;
  }, [osSkin]);

  const refreshAll = useCallback(async () => {
    const sequence = lastEvent.current;
    const [snap, cap, lex, hist, audit] = await Promise.all([
      fetchAppSnapshot(),
      fetchCapsuleState(),
      fetchPersonalLexicon(),
      fetchRecentHistory(8),
      fetchConductorAuditLog(),
    ]);
    setSnapshot(current => current ?? snap);
    if (cap && sequence === lastEvent.current) setCapsule(cap);
    setLexicon(lex);
    setHistorySessions(hist);
    setAuditLog(audit);
  }, []);

  useEffect(() => {
    void refreshHeld();
    void refreshAll().catch(() => setNotice("Could not load local desktop data."));
  }, [refreshAll, refreshHeld]);

  // Subscribe to live Tauri session-state stream + auto-poll doctor on window focus
  useEffect(() => {
    let disposed = false;
    void refreshDoctor();
    let unlisten: (() => void) | null = null;
    let retry: number | undefined;
    const connect = () => {
      void subscribeSessionState((next) => {
        if (disposed) return;
        lastEvent.current++;
        if (["arming","listening","processing","refused","model_loading"].includes(next.state)) setReview(false);
        setCapsule(next);
        if (next.state === "delivered" || next.state === "held" || next.state === "refused" || next.state === "error") {
          void refreshDoctor();
          void refreshHeld();
          void fetchRecentHistory(8).then(setHistorySessions);
        }
      }).then((fn) => {
        if (disposed) fn();
        else {
          unlisten = fn;
          setConnected(true);
          // Reconcile anything that changed between startup and subscription.
          const sequence = ++lastEvent.current;
          void fetchCapsuleState().then(next => {
            if (next && !disposed && sequence === lastEvent.current) setCapsule(next);
          });
          void refreshHeld();
        }
      }).catch(() => {
        if (disposed) return;
        setConnected(false);
        retry = window.setTimeout(connect, 3000);
      });
    };
    connect();

    const onWindowFocus = () => {
      if (!settingsLock.current) void refreshDoctor();
    };
    window.addEventListener("focus", onWindowFocus);
    return () => {
      disposed = true;
      window.clearTimeout(retry);
      doctorRequest.current++;
      unlisten?.();
      window.removeEventListener("focus", onWindowFocus);
    };
  }, [refreshDoctor, refreshHeld]);

  // Keyboard navigation: Alt+1..5 switches views, Alt+T cycles Dark/Light
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = sectionKey(e, detectedOs);
      if (!target || reviewing || restore || document.querySelector("dialog[open]")) return;
      if (e.target instanceof Element && e.target.closest(
        "input, textarea, select, [contenteditable], [role=textbox], [role=combobox]",
      )) return;
      e.preventDefault();
      if (target === "theme") {
        setThemePref((cur) => (cur === "dark" ? "light" : "dark"));
      } else {
        setActiveSection(target);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [detectedOs, reviewing, restore]);

  async function handleRecoverHeld(id: string, action: "keep" | "copy" | "insert"): Promise<void> {
    try {
      await recoverHeldUtterance(id, action);
      setNotice(action === "copy" ? "Copied to the clipboard." :
        action === "keep" ? "Kept in memory until you discard it or quit." : "");
    } catch {
      setNotice(action === "keep" ? "This protected recording is no longer available." :
        action === "copy" ? "Couldn’t copy. Check clipboard access." :
          "Check the original app for the text before trying again. Review Held or History.");
    } finally {
      await refreshRecovery(action === "insert" ? id : null);
    }
  }

  async function refreshRecovery(changed: string | null) {
    const sequence = lastEvent.current;
    const [, latest, history] = await Promise.all([
      refreshHeld(), fetchCapsuleState(), changed ? fetchRecentHistory(8) : null,
    ]);
    if (latest && sequence === lastEvent.current) setCapsule(latest);
    if (history) {
      setHistorySessions(history);
      setActiveAudio(current => current?.sessionId === changed ? null : current);
    }
  }

  async function handleDiscardHeld(id: string): Promise<void> {
    try {
      await discardHeldUtterance(id);
      setNotice("");
    } catch {
      setNotice("Couldn’t discard this dictation. Check Held and try again.");
    } finally {
      await refreshRecovery(id);
    }
  }

  async function handleKeepRefused(): Promise<void> {
    if (capsule.utteranceId) await handleRecoverHeld(capsule.utteranceId, "keep");
  }

  async function handleDiscardRefused(): Promise<void> {
    if (capsule.utteranceId) await handleDiscardHeld(capsule.utteranceId);
  }

  async function changeSetting(action: ModelAction | "settings",
    update: () => Promise<AppSnapshot | null>, failure: string): Promise<void> {
    if (settingsLock.current) return;
    settingsLock.current = true;
    setPending(action);
    setNotice("");
    try {
      const next = await update();
      if (next) {
        setSnapshot(next);
        if (action !== "settings" && modelReady(next.settings.first_run)) {
          setNotice("Speech model ready. Open Dictate and select Try mic.");
        }
      }
    } catch {
      setNotice(failure);
    } finally {
      settingsLock.current = false;
      setPending(null);
      void refreshDoctor();
    }
  }

  async function changeModel(action: ModelAction, id: string) {
    if (!isTauriRuntime() || switching) return;
    if ((action === "download" || action === "import") && id !== snapshot?.settings.first_run.selected_asr_model_id) return;
    const stopDrafts = async () => !enabled || await enable(false);
    const failure = {
      select: "Couldn’t switch models. Finish dictation and choose an available model.",
      import: "Import failed. Finish recording and choose a file that matches the listed checksum.",
      download: "Download or verification failed. Check your connection, retry or import a local copy.",
      check: "Couldn’t recheck the model. Finish recording and try again.",
    };
    await changeSetting(action, async () => {
      if (action === "import") return pickAndInstallModelArtifact(id, stopDrafts);
      if (!await stopDrafts()) return null;
      if (action === "download") return downloadModel(id);
      if (action === "select") return selectLocalAsrModel(id);
      return recheckModel();
    }, failure[action]);
  }

  function changeBinding(binding: string) {
    return changeSetting("settings", () => updateHotkeyBinding(binding),
      "Couldn’t register that shortcut. Finish recording or try another key in Settings.");
  }

  async function handleCycleHotkey(): Promise<void> {
    if (!snapshot) return;
    const opts = snapshot.settings.hotkey.primary_binding_options;
    if (!opts.length) return;
    const idx = opts.findIndex((o) => o.id === snapshot.settings.hotkey.primary_binding);
    const nextOpt = opts[(idx + 1) % opts.length];
    await changeBinding(nextOpt.id);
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
  const speechReady = modelReady(firstRun);
  const activeDoctor = isTauriRuntime() ? doctor : null;
  const hotkeyDisplay = (activeDoctor?.hotkeyRegistered ?? firstRun.hotkey_registered)
    ? formatHotkeyForOs(activeDoctor?.defaultHotkey || snapshot.settings.hotkey.primary_binding, osSkin)
    : "Check shortcut";
  const toggle = snapshot.settings.hotkey.mode === "toggle";
  const modelSetup = <SpeechModel setup={firstRun} home={activeSection === "home"}
    busy={pending === "settings" ? null : pending} onAction={changeModel}
    disabled={switching || !!pending || ["arming", "listening", "processing", "model_loading"].includes(capsule.state)} />;

  return (
    <div className="kd-shell" data-os={osSkin} data-pinned={Boolean(restore)} data-review={reviewing}>
      {!restore && !reviewing && <NavRail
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
        {!reviewing && <CapsuleHud
          os={osSkin} heldCount={heldUtterances.length} onReview={openReview}
          changingLayout={changingLayout || !connected} heldUnavailable={heldUnavailable}
          capsule={capsule}
          hotkeyLabel={speechReady ? hotkeyDisplay : "Check shortcut"}
          view={view} enabled={enabled} pinned={Boolean(restore)} toggle={toggle}
          onPin={() => void pin()}
          onDismiss={() => setCapsule({ state: "idle" })}
          onKeepRefused={() => void handleKeepRefused()}
          onDiscardRefused={() => void handleDiscardRefused()}
          onNavigate={setActiveSection}
        />}
        {!connected && <div role="status" className="ls-notice">Connecting to dictation status…</div>}

        {notice && <div role="status" className="ls-notice">{notice} <button className="ls-link" onClick={() => setNotice("")}>Dismiss</button></div>}
        <HeldCards appName={appName} os={osSkin} pinned={Boolean(restore)}
          open={reviewing} onOpenChange={setReview} entries={heldUtterances}
          allowRetry={connected && ["idle", "delivered", "held"].includes(capsule.state) && !pending}
          onRecover={handleRecoverHeld} onDiscard={handleDiscardHeld} />
        {!reviewing && !restore && rules.canUndo && <div className="ls-undo" role="status">
          <span>Lexicon rule saved</span>
          <button className="ls-link" disabled={rules.editor.busy} onClick={() => void rules.undo()}>Undo</button>
          <button className="ls-link" onClick={rules.dismiss}>Dismiss</button>
        </div>}
        {!reviewing && !restore && <main className="kd-content">
          {activeSection === "home" && (
            <HomeView
              toolbar={<MicrophoneBar capsule={capsule} ready={speechReady} onSuccess={() => void refreshDoctor()} />}
              modelSetup={modelSetup}
              cleanupDial={snapshot.settings.cleanup.default_dial}
              cleanupPending={!!pending}
              doctor={doctor}
              modelReady={speechReady}
              shortcutError={activeDoctor?.hotkeyRegistered ? null : firstRun.hotkey_registration_error}
              historySessions={historySessions}
              hotkeyDisplay={hotkeyDisplay}
              toggle={toggle}
              editor={rules.editor}
              allowTeaching={["idle", "delivered", "held"].includes(capsule.state) && !doctor?.secureInputActive}
              onCycleHotkey={() => void handleCycleHotkey()}
              onCleanupChange={(dial: CleanupDial) => void changeSetting("settings", () => updateCleanupDial(dial),
                "Couldn’t change cleanup. Finish recording and try again.")}
              onNavigate={setActiveSection}
            >
              <ListeningPanel view={view} change={v => void changeView(v)}
                canPreview={draftsAvailable(firstRun)}
                enabled={enabled} enable={v => void enable(v)} capsule={capsule} busy={switching || !!pending} />
            </HomeView>
          )}

          {activeSection === "lexicon" && (
            <LexiconView editor={rules.editor} onDelete={id => void rules.remove(id)} />
          )}

          {activeSection === "doctor" && (
            <DoctorView
              doctor={doctor}
              osSkin={osSkin}
              onRefreshDoctor={async () => { await refreshDoctor(); }}
              onOpenOsSettings={openOsPermissionSettings}
              onExportDiagnostics={() =>
                exportRedactedDiagnostics(osSkin, snapshot.settings.cleanup.default_dial)
              }
            />
          )}

          {activeSection === "conductor" && (
            <ConductorGateView
              auditLog={auditLog}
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
              modelSetup={modelSetup}
              compositorShortcut={doctor?.hotkeyBackend === "linux_wayland_compositor_ctl_socket"}
              activeShortcut={hotkeyDisplay}
              optionFallback={osSkin === "mac" && !!activeDoctor?.hotkeyRegistered &&
                snapshot.settings.hotkey.primary_binding === "RightAlt" && activeDoctor.defaultHotkey !== "RightAlt"}
              settingsBusy={!!pending || ["arming", "listening", "processing", "model_loading"].includes(capsule.state)}
              onChangeFocusPolicy={policy => changeSetting("settings", () => updateFocusPolicy(policy),
                "Couldn’t change text delivery. Finish recording and try again.")}
              onChangeHotkeyBinding={changeBinding}
              onChangeHotkeyMode={(mode: HotkeyMode) => changeSetting("settings", () => updateHotkeyMode(mode),
                "Couldn’t change the shortcut mode. Finish recording and try again.")}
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
                  await refreshHeld();
                  setCapsule(c => c.utteranceId === sessionId ? { state: "idle" } : c);
                  setHistoryNote("Session deleted.");
                } catch { setHistoryNote("Could not delete this session. Finish dictating and retry."); }
              }}
              onPurgeHistory={async () => {
                try {
                  const result = await purgeAllHistory();
                  setHistorySessions([]);
                  heldVersion.current++;
                  setHeldUnavailable(false);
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
