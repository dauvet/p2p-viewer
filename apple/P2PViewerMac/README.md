# Phase 3 · macOS viewer

Use a native Rust toolchain, macOS 14 or newer and full Xcode 16 or newer with the macOS SDK selected. Run from the repository root.

1. On Mac, run `bash scripts/run-mac.sh`. The first build installs cbindgen under target/tools, builds the Rust archive and header, builds the Xcode app and launches it. For Xcode development, run `bash scripts/build-mac-ffi.sh` first and rebuild it after Rust changes.
2. On Windows, run `cargo build --release --locked -p win-host` and then `.\target\release\win-host.exe serve 60 h264 600`. Keep the desktop moving during FPS tests. The host serves one session per invocation.
3. Allow local network access on the Mac. Refresh or enter the Windows LAN IPv4 address (default UDP port 45321). Compare the entire SHA-256 value on first use. Enter the six-digit Windows PIN within 60 seconds. A previous CLI pairing shares the same ~/.p2p-viewer/peer.sha256 pin. Stop if the identity changed unexpectedly.
4. Use the green window control for full screen, Command-I for statistics and Command-D to disconnect. Restart the host for another trial. Use `test-stream 120 hevc 60` for a synthetic GPU load independent of the capture monitor. Use `serve 60 hevc 600` for real HEVC capture.

For a controlled comparison run test-stream 60 h264 120. Keep the window visible and unchanged. Observe 30 seconds with VSync on, press Command-Y and observe 30 seconds with VSync off. Ignore the first two seconds after switching. Off may tear. Each new session starts synchronized.

The HUD starts counting at the first compressed sample. FPS shows samples reaching the decoder after IDR recovery filtering, successful decodes, submissions to Metal and confirmed presentations. ID gaps count missing sequence numbers at decoder input, including frames skipped during recovery. Render skips count local skips. Both are cumulative. The timing row gives mean decode time, time waiting for a drawable, time from submission to presentation and total Mac callback-to-presentation time, in milliseconds. The intervals use separate sample populations and exclude some CPU setup work. These metrics omit capture, encoding, network transit and assembly. A static desktop can produce fewer updates.

For glass-to-glass testing, record both displays together with a high-speed camera, using a changing frame counter on Windows. Compare the same transitions at the same screen height across many frames. Record camera rate, display refresh rates, codec, resolution, median and p95. A 60 Hz source cannot verify 120 distinct desktop frames per second. A synthetic stream cannot establish glass-to-glass latency.

The native bridge runs QUIC and synchronous low-delay hardware decoding off the UI thread. CoreMedia releases each Rust-owned compressed buffer through the custom block source. Metal samples NV12 planes directly from the decoder surface. Input injection, audio and clipboard are outside this phase.
