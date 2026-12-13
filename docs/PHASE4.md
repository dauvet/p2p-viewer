# Phase 4 acceptance checks

The Mac viewer controls the currently signed-in Windows user's normal desktop. Local Windows approval remains necessary for secure prompts. The original secure-desktop and lock-screen control target in SPEC is unmet. The host does not change desktops, run the viewer as SYSTEM, or capture credentials.

## Quick check

1. In a standard PowerShell window run `cargo build --release --locked -p win-host` and `.\target\release\win-host.exe doctor`. The standalone check requires neither administrator privileges nor an installed service.
2. Set `$env:P2P_VIEWER_INPUT_LOG="1"` and run `.\target\release\win-host.exe control 60 h264 600`. Use the random PIN for normal sessions. Fixed PIN testing is limited to the configured peer on a trusted LAN.
3. On the Mac run `bash scripts/run-mac.sh`. Verify the host identity and pair. Click the keyboard icon to start control. Use a blank Notepad document.

| Check | Expected result |
| --- | --- |
| Move to all four video corners, resize the viewer and move across text and window edges | Clicks align with the visible content. Letterbox bars are outside the input area. |
| Lock pointer on a static screen, then press Escape | Windows cursor updates when provided separately. Mac cursor returns on release. |
| Hold Shift or drag, switch away from the Mac viewer and return | Control remains off. Typing locally on Windows has no stuck Shift or held button. |
| Select Mac mapping then Windows mapping | Command-A selects all in Mac mode. Control-A selects all in Windows mode. |
| Enable shortcut forwarding with Accessibility granted | Verify the opt-in Command shortcuts in the selected mapping. Escape remains local. |
| Disconnect Wi-Fi during active control, then restore it | Windows expires the lease after about two seconds without renewal. The Mac returns local control after about three seconds without ACK progress. Pair again. |
| Enter and leave ordinary fullscreen, change resolution on the original output | After recoverable DXGI loss, check the recovered IDR and pointer alignment. The session may end if the display is unavailable for more than eight seconds. |
| Open Task Manager normally and compare with Notepad | Check ordinary input separately. Elevated processes may refuse input. Complete UAC or unlock locally before restarting and pairing. |
| Rebuild twice with a changed binary and the same Apple Development signing identity | Verify Accessibility remains granted. Ad hoc builds may prompt again. |

## Re-pair after Wi-Fi loss

Standalone control normally exits when the session ends. For the interruption check, start
`win-host.exe control 60 h264 600 45321 --relisten`. With control active, disable Wi-Fi
for ten seconds. After lease expiry and successful input cleanup, look for
`Waiting up to` in the Windows console. Restore Wi-Fi on the same Mac IP, connect
again, verify the host and submit the PIN within the window. Enable control manually
and check typing in Notepad. Repeat twice. The original 600-second budget includes
the wait and each new pairing has at most 60 seconds. The existing test peer
restriction still applies. Pairing failure, normal disconnect, Ctrl+C, console
revocation or expiry of the window ends the run. Managed agents remain single-session.

## Managed session

Use the [LocalService setup](../native/win-host/README.md#optional-managed-desktop-session). Run `win-host.exe doctor agent` and start `win-host.exe agent 60 h264 600` as the console user. For each scenario start a fresh paired agent. Pause then continue the service, stop then start it, lock then unlock Windows, and switch Windows users. Verify the old session ends and never silently resumes. Repeat while the host is waiting for pairing. CI checks service transitions in isolation. Physical user switching and protected prompts need confirmation on a real machine.

## Known limitation

During the reported League of Legends session, Windows returned error 87 on pointer motion even with Notepad focused. Notepad accepted keyboard input. On game exit, movement and buttons recovered in the same connection. The logs do not establish which component caused the refusal. In absolute mode a failed position check prevents a new click at the wrong location. Keep this compatibility issue deferred. Share only the input-*.log file if diagnostics are needed.
