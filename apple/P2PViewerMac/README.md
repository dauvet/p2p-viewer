# Phase 3 · macOS viewer

Use a native Rust toolchain, macOS 14 or newer and full Xcode 16 or newer with the macOS SDK selected. Run from the repository root.

1. On Mac, run `bash scripts/run-mac.sh`. The first build installs cbindgen under target/tools, builds the Rust archive and header, builds the Xcode app and launches it. For Xcode development, run `bash scripts/build-mac-ffi.sh` first and rebuild it after Rust changes.
2. On Windows, run `cargo build --release --locked -p win-host` and then `.\target\release\win-host.exe serve 60 h264 600`. Keep the desktop moving during FPS tests. The host serves one session per invocation.
3. Allow local network access on the Mac. Refresh or enter the Windows LAN IPv4 address (default UDP port 45321). Compare the entire SHA-256 value on first use. Enter the six-digit Windows PIN within 60 seconds. When win-host explicitly shows TEST PIN 1 for this Mac, enter just 1. A previous CLI pairing shares the same ~/.p2p-viewer/peer.sha256 pin. Stop if the identity changed unexpectedly.
4. Use the green window control for full screen, Command-I for statistics and Command-D to disconnect. Restart the host for another trial. Use `test-stream 120 hevc 60` for a synthetic GPU load independent of the capture monitor. Use `serve 60 hevc 600` for real HEVC capture.

On a Mac with ProMotion, start a 120-second pattern stream and press Compare (Command-B) soon after pairing. Keep the window visible on the same display for 58 seconds. The test cycles through VSync on/Auto, off/Auto, off/High and on/High. Each mode warms up for 2 seconds and measures 12 seconds of confirmed presentations with a 300 ms callback grace period. The report shows FPS, nearest-rank median and p95 Mac latency, sample count and High-mode display-link callbacks per second. Callback rate does not measure panel scanout. Auto leaves refresh scheduling to the system. High requests up to 120 callbacks per second and may increase power use. The test restores the original settings. Select the text to copy the report. Repeat with real desktop capture before choosing a mode.

For a controlled comparison run test-stream 60 h264 120. Keep the window visible and unchanged. Select Auto and enable VSync. Observe 30 seconds with VSync on, press Command-Y and observe 30 seconds with VSync off. Ignore the first two seconds after switching. Off may tear. At pairing, a display advertising at least 120 Hz starts in Off/High based on the M5 pattern results. Other displays start in On/Auto. The two controls override this for the session.

The HUD starts counting at the first compressed sample. FPS shows samples reaching the decoder after IDR recovery filtering, successful decodes, submissions to Metal and confirmed presentations. ID gaps count missing sequence numbers at decoder input, including frames skipped during recovery. Render skips count local skips. Both are cumulative. The timing row gives mean decode time, time waiting for a drawable, time from submission to presentation and total Mac callback-to-presentation time, in milliseconds. The intervals use separate sample populations and exclude some CPU setup work. These metrics omit capture, encoding, network transit and assembly. A static desktop can produce fewer updates.

After disconnect or stream end, the connection screen shows a selectable summary until the next connection. It includes all modes used in that session, even with the HUD hidden. FPS uses the intervals between the earliest and latest confirmed Metal presentations, including pauses between updates. A single presentation has no rate. The snapshot excludes callbacks still in flight at disconnect. Mac p50 and p95 use 0.1 ms bins rounded down, with a final >=100 ms bin. Compare remains a separate per-mode report.

For glass-to-glass testing, record both displays together with a high-speed camera, using the [offline optical target and analyzer](../../scripts/latency/README.md) on Windows. Compare the same transitions at the same screen height across many frames. Record camera rate, display refresh rates, codec, resolution, median and p95. A 60 Hz source cannot verify 120 distinct desktop frames per second. A synthetic stream cannot establish glass-to-glass latency.

The native bridge runs QUIC and synchronous low-delay hardware decoding off the UI thread. CoreMedia releases each Rust-owned compressed buffer through the custom block source. Metal samples NV12 planes directly from the decoder surface. The default serve command remains view-only.

## Rebuilds and Accessibility

Use `bash scripts/run-mac.sh` for local launches. It first checks signing, asks running copies of com.dauvet.P2PViewerMac to quit, then forces any remaining viewer processes to terminate after two seconds. It refuses to rebuild if a copy remains. The existing `--build-only` path skips process management, Keychain selection, local re-signing, privacy resets and launch.

With one valid Apple Development identity, the launcher automatically re-signs the built app and verifies it. For multiple identities, run `security find-identity -v -p codesigning` and choose a personal development certificate. Supply its 40-character hash once with `P2P_VIEWER_SIGN_IDENTITY=YOUR_HASH bash scripts/run-mac.sh`. The launcher remembers only that hash under `~/Library/Application Support/com.dauvet.P2PViewerMac/signing-identity`. To replace an expired identity, use the same override with a new hash. If no Apple Development identity is available on first use, the viewer can still run ad hoc, but a changed build may need fresh approval. Create an Apple Development certificate in Xcode Settings under Accounts or Apple Accounts, then Manage Certificates.

After a successful local build the launcher checks the final bundle identifier and remembers its signing identity or ad hoc CDHash. It resets only P2PViewerMac's Accessibility entry on the first upgrade of an existing app, when the certificate changes, or when an ad hoc build changes. Reopening the same build or rebuilding with the same certificate preserves the grant. For a stale entry use `bash scripts/run-mac.sh --reset-accessibility` to force the same cleanup.

The launcher starts the exact built app with `--request-accessibility`. The viewer checks its own trust before connecting. When permission is missing it requests access and opens System Settings > Privacy & Security > Accessibility. Approve P2PViewerMac there. This does not turn on shortcut forwarding. Direct Finder launches keep the on-demand request when you enable that feature.

## Desktop control

On a trusted LAN, start `.\target\release\win-host.exe control 60 h264 600` as the normal Windows user. Only this mode grants the paired viewer keyboard and pointer access. Use a random PIN for normal sessions. With P2P_VIEWER_TEST_PEER set, verify the Mac IP before starting control. Pairing with PIN 1 immediately grants control to that address. Do not run the host elevated.

Once video is visible, release all modifiers and click the keyboard icon. The viewer hides its controls and displays a banner. Escape or switching away returns control to the Mac. Click the icon to re-enable it. Command maps to Ctrl, Control to the Windows key and Option to Alt. Keyboard positions follow the Windows layout. IME text, elevated apps and the secure desktop are outside this milestone. Pointer coordinates refer to the shared output. Keyboard events go to the foreground Windows application, which may be on a different monitor.

Switching away or pressing Escape releases control and discards unsent actions. During control a silent connection ends after about three seconds without new QUIC acknowledgements, including when the desktop is static. Restore the network and pair again. See the [Phase 4 checklist](../../docs/PHASE4.md).

The yellow control banner identifies the actions Windows has declined. Each warning clears after Windows accepts that kind of input again. A separate message appears during display recovery or while the host is trying to release a held key or button. Press Esc to leave control. A successful Windows input call does not guarantee that the foreground application uses it.

For a hardware check, use a blank Notepad document. Type, select with Command-A, drag across text, scroll and click near each edge. Switch away while holding Shift and check that typing locally on Windows is normal. Repeat during a network interruption. A missing heartbeat closes the interactive session after two seconds. The host attempts to release held buttons and keys on exit. Windows can reject injection across privilege levels.

### Control settings

Open the sliders menu before clicking the keyboard icon. Settings are remembered on the Mac. The defaults remain absolute pointing, Mac shortcuts and local system shortcuts.

- **Lock pointer** hides and disconnects the local pointer from mouse motion. Use it for applications driven by relative motion. Escape or loss of focus restores the pointer. With both ends updated, Metal draws the separate Windows cursor over the video even on a static desktop. A cursor already drawn into the video stays in the picture. If an application hides its pointer, the viewer does not invent one. If the cursor stream is unavailable, turn off Lock pointer to use the Mac cursor.

  Check on a stationary Windows desktop first. Move over text, window edges and each corner, then resize the viewer and switch away. Press Escape and verify the Mac cursor returns. In absolute mode the viewer disables the extra overlay.
- **Windows** maps Command to Win and Control to Ctrl. Mac mode swaps those roles. Option remains Alt.
- **Forward shortcuts** requests a session event tap only during focused control. It redirects Command with Tab, Space or grave using the selected mapping. Other system shortcuts remain local. If macOS denies access, allow Accessibility for the viewer or disable this option. Escape stays local. Use both updated binaries for relative mode.
