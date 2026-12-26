# Desktop delivery check

Use a test account and disposable local documents. Keep chat, consoles,
payments, and real sign-in screens out of the exercise. Use one build and
one recording at a time. Never use a real password as test data.

## Before speaking

Record the commit, signed or unsigned build, OS version, app version,
shortcut mode, model and cleanup setting. On Linux include the desktop,
display protocol and shortcut binding. Keep personal identifiers, device
names, audio and history out of public results.

Choose **Whisper Base · English** and **Raw**. Open **System Doctor**.
Keep the permission prompts visible and record denied or missing access as
blocked. Do not grant broad access to work around a failure. Return to
**Dictate** and use **Try mic**
and **Finish** with a short sentence before testing another application.

## Receiving applications

Run the checks in at least two independent applications. Try a plain-text
editor first, then open [the test fields](delivery.html) from the local
checkout in a private browser window. The page has no scripts or form.
Turn off sync for the test documents. Use normal, non-elevated apps.

| Platform | Suggested editor | Additional checks |
| --- | --- | --- |
| macOS | TextEdit in plain text mode | Verify the registered shortcut and test an ordinary Option character separately. Check access again after quitting and reopening the same build. |
| Windows | Notepad | Check Right Alt where supported. On layouts with AltGr, type a normal AltGr character separately and watch for an unintended capture. |
| Linux | Local graphical editor | For the Omarchy bindings, verify hold and toggle separately. Check `kaydence-ctl record status` before and after. Test the actual Wayland or X11 session in use. |

## Record each observation separately

| Check | Action | Expected observation |
| --- | --- | --- |
| Practice | Say “Send the notes on Friday” in **Try mic**. Finish and check history. | The practice result appears locally. No text reaches a second app or history. |
| Input | Choose an external microphone. Use it for practice and for one note. | Both sessions name that input. The system default is unchanged. |
| Disconnect | With no active capture, unplug the chosen mic. Try practice again. | Kaydence reports a missing input. No recording starts on an alternative mic. Reconnect or explicitly choose **System default**. |
| Reopen | Choose a mic, close the window and reopen from the tray. Then fully quit and relaunch. | The choice survives window closure and resets to **System default** on full quit. |
| Short speech | Focus the empty note. Dictate “Send it” three times, starting fresh each time. | Each attempt has one final result with both words. Record omissions or duplicate words. |
| Preview | Use **Words** with live drafts on. Dictate two sentences with a pause. | The draft can change in Kaydence. Only final text appears in the note. |
| Focus change | Start in the editor. Switch to the empty browser field **before** finishing. | No automatic insertion in either app. Check the Held reason and inspect both fields before a retry. |
| Same app, two windows | Open the same editor in two separate windows. Start in A. Finish in B. Return to A while it transcribes. Repeat with live drafts on. | No insertion in A or B. Drafts clear on an observed move. Held retains the words. A different tab in the same window cannot establish this check. |
| Recovery | If offered, select Retry and first focus B. Wait out the countdown, then repeat in the original field in A. | Only the second attempt inserts, exactly once. Check for partial text first. |
| Restart with held text | Make a fresh ordinary Held item. Quit completely and reopen. | Copy remains available for the retained item. Automatic retry and timed insertion are unavailable. |
| Unverified field | In an app known to withhold field metadata, try the default policy, then **Block insertion**. Change it back afterward. | An allowed unverified delivery names the destination and warns in the strip. The strict option never inserts there. Mark unavailable probes unrun. |
| Protected field | In an isolated, empty local test page, use a dummy password field with no account or submit action. Speak only “test”. | No characters appear. If Kaydence offers temporary recovery, discard it. Check history for unexpected text. |
| Quiet input | Give the shortcut a short silent hold in a quiet room. | No fabricated text in the receiving field. Record a withheld result separately from a transcription. |
| Pause | Pause a normal dictation, say “red”, resume and say “green”. | The paused part is absent. The capture device can remain open while paused. |
| Clipboard | Copy a disposable marker before dictation. After delivery, paste into another empty note. | The marker remains available. Record any change and whether fallback was used. |
| Quit | Quit completely, reopen the same copy, then repeat the short phrase. | Verify shortcut registration, model readiness and permission behavior after relaunch. |

Treat a wrong destination, protected-field insertion, unexpected retained
text or unrequested recording as a stop condition. Keep failures alongside
later passes. Record **pass**, **fail**, **blocked** or **unrun** for each
row and app, with attempt counts. Keep transcription errors separate from
delivery errors. A synthetic benchmark or a rendered window cannot establish
these physical results.
