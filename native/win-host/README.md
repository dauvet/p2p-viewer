# Phase 2 · Windows AMF host

Run in an unlocked interactive Windows session with an active unrotated AMD display, the AMD driver, Rust MSVC x64, Visual C++ and the Windows SDK. Cargo compiles the C++20 static library. The AMF headers under ../win-hwenc/vendor/amf are the required subset of [AMD AMF](https://github.com/GPUOpen-LibrariesAndSDKs/AMF/tree/57ee0cfb0e1a08d9041f77435653794c1b012be0/amf/public/include), including the original license. The runtime is loaded from System32. There is no CPU fallback.

## Optional managed desktop session

The existing `control 60 h264 600` command remains standalone. The `agent` command adds an SCM service gate and an unlocked-console check. Both commands require a new pairing for every session. Standalone control grants access immediately after PIN pairing. Only agent mode with a test PIN requires typing "allow" within 60 seconds on Windows.

Build from the repository root with `cargo build --release --locked -p win-host`. This builds both programs. Only install the optional service on a machine you administer. The service runs on demand as LocalService. It has no network listener, capture, keyboard access, account credentials or process launcher. The agent runs in the foreground as the signed-in non-elevated user and owns the QUIC connection.

For a first install, use an elevated PowerShell window in the repository root. Use a new administrator-owned directory under Program Files. Do not register the agent as a service.

~~~powershell
$ErrorActionPreference = "Stop"
$folder = Join-Path $env:ProgramFiles "P2PViewerHost"
New-Item -ItemType Directory -Path $folder
$serviceExe = Join-Path $folder "host-service.exe"
Copy-Item -LiteralPath .\target\release\host-service.exe -Destination $serviceExe
$account = [pscredential]::new("NT AUTHORITY\LocalService", [System.Security.SecureString]::new())
New-Service -Name P2PViewerHost -DisplayName "P2P Viewer session control" -BinaryPathName ('"' + $serviceExe + '"') -StartupType Manual -Credential $account
Start-Service -Name P2PViewerHost
~~~

From a **normal** PowerShell window on the unlocked Windows console, run the read-only check first. It does not pair, listen on a port or start the service.

~~~powershell
.\target\release\win-host.exe doctor
.\target\release\win-host.exe doctor agent
~~~

The first command checks standalone control. The second also requires an installed and running P2PViewerHost, service notifications and unlocked WTS session information. Use only the first check for standalone control. Neither check opens DXGI or tests GPU encoding.

For managed mode, launch `.\target\release\win-host.exe agent 60 h264 600` as the signed-in non-elevated user. Standalone control and managed mode both verify the current desktop and local console every 100 ms, and check the sending thread's own desktop before SendInput. The managed agent also checks the service PID and WTS state, and latches stop and pause notifications even across a quick resume. These checks include the time waiting for pairing. On loss of permission, the host ends sharing and requires fresh pairing. A transition entirely between console observations can go unnoticed.

An administrator can pause the managed service with `Suspend-Service P2PViewerHost` and later run `Resume-Service P2PViewerHost`. Resuming never reconnects the previous peer. Start a fresh agent. Secure desktop prompts and Windows sign-in require local interaction. See the [Phase 4 checks](../../docs/PHASE4.md).

For removal in elevated PowerShell, stop the service if running, then run `sc.exe delete P2PViewerHost`. After Windows removes the registration the copied service executable can be removed. No service is installed during a build or a normal viewer session.

## Temporary LAN test PIN

In the Windows PowerShell session used to launch win-host, set $env:P2P_VIEWER_TEST_PEER to the Mac's current private IPv4 address in quotes. Enter 1 in the updated Mac viewer or client_cli. The host rejects other addresses before pairing. Only use on a trusted test network and verify the address before each session. A fixed PIN is public and the address can be reassigned. Fingerprint checks and the 60 s deadline remain active.

Stop the host, run Remove-Item Env:P2P_VIEWER_TEST_PEER or close that PowerShell session, then restart win-host for random PINs. Invalid or non-private addresses fail startup. Loopback is allowed for local tests.

## Input diagnostics

Set `$env:P2P_VIEWER_INPUT_LOG="1"` before starting control. After pairing and capture startup the console prints the input log path under `%USERPROFILE%\.p2p-viewer` or P2P_VIEWER_DIR. Each session creates a separate input-*.log. Run `Remove-Item Env:P2P_VIEWER_INPUT_LOG` before the next launch to disable logging.

Every five seconds the host reports the last lease mode, renewals, releases and counts for movement, button transitions, key transitions and wheel events. Each group shows received/accepted/denied/skipped actions after protocol validation. Skipped includes capture pauses, backoff and unmatched releases. A button action can include positioning. Accepted means the required SendInput calls succeeded. It cannot confirm application delivery. Cleanup attempts are separate from action counts. Win32 shows the last refusal code in the interval, including 0 if Windows supplied no detail.

Compare ten seconds on the desktop, in the affected app and back on the desktop. Press Esc on the Mac to release the hidden pointer before changing modes. Share only the input log, never the full state directory.

## Windows input refusal

If SendInput declines an event, the host drops it and waits 250 ms before accepting a new action of that kind. Motion, buttons, keys and scrolling recover independently. Absolute button presses require successful positioning. A held button can still be released during a positioning failure. Failed releases temporarily suspend new actions until cleanup succeeds. Only pending releases are retried.

In the log, refused shows outstanding refusals and cooling shows active cooldowns. Bits 1, 2, 4 and 8 (hex masks) indicate movement, buttons, keyboard and wheel respectively. The errors array lists the last Win32 refusal in this interval in that order. positionDenied and positionSkipped count the positioning step of absolute button actions. If positioning fails, the down action counts as skipped, not as a button refusal. pending is the number of releases still outstanding. cleanupDenied counts failed cleanup attempts.

Return to the normal desktop and move the mouse to check recovery. Re-press any needed keys. A Win32 code of 0 means no error detail was supplied. Session expiry and protocol errors still stop control.

## Fullscreen and display transitions

If AcquireNextFrame or ReleaseFrame returns DXGI_ERROR_ACCESS_LOST (0x887A0026) or DXGI_ERROR_INVALID_CALL (0x887A0001), serve, control and agent keep the paired session open during recovery. Input pauses and held keys/buttons are released. The host retries the original adapter LUID and DXGI output name every 200 ms within an eight-second recovery budget. A successful reopen rebuilds AMF, updates display bounds and frame timing, and forces codec headers and a keyframe. Input resumes after the host sends that frame. Press held keys again if needed. Other failures such as access denied remain terminal.

The host checks ReleaseFrame even for pointer-only updates. A failed release discards the pending frame. Check the operation name and HRESULT in the host log to distinguish acquisition failures from release failures.

To check recovery, switch into and out of fullscreen, including a resolution change. If DXGI loses access, look for “DXGI recovered” in the same session. Confirm the image and pointer alignment on the Mac. On an unlocked AMD desktop, run the local reopen check with `cargo test --locked -p win-host --bin win-host reopen_desktop_and_force_clean_frame -- --ignored --nocapture`. It recreates capture without changing display settings or saving desktop images.

## Local verification

From the repository root in PowerShell, run the following while a high-motion video or animation fills the first active AMD output. Use a 120 Hz or faster display and source for the 120 FPS run. When DXGI reports a refresh rate, capture and AMF use the lower of requested FPS and rounded Hz. Cursor-only events are counted and released without encoding. For desktop serve at effective H.264 60 FPS, the host polls again for desktop changes using only the whole milliseconds remaining in the original acquisition window. Multiple cursor events can share one slot. Pending IDR requests survive these events. Benchmarks retain the single-poll policy.

The DXGI cursor slots line counts affected slots and breaks them down into an encoded desktop update, a timeout or an exhausted acquisition budget. Timeout after cursor is already included in DXGI timeouts. For completed runs, account for slots with encoded frames + all timeouts + budget exhausted + scheduler skips. Do not add pointer-only events or sender drops. A static desktop generates fewer DXGI events. The host does not repeat old frames to inflate FPS.

~~~powershell
.\scripts\build-win.ps1
.\target\release\win-host.exe bench 60 h264 30
.\target\release\win-host.exe bench 120 hevc 30
~~~

Benchmark mode never listens on the network or records the desktop. A failure at DuplicateOutput with 0x80070005 means the process lacks access to the current desktop. Run directly from a local user terminal on the unlocked desktop. Restart after a display mode change or lost duplication session.

To isolate the driver and codec, substitute pattern1440 for bench at 2560x1440, or pattern for 1920x1080. Each uses a changing GPU color surface with low spatial complexity. The encoded rate can be far below the target. To check the stream with ffprobe on PATH run the following.

~~~powershell
cargo test --locked -p win-host amf_bitstreams -- --ignored
~~~

## Paired LAN test

Stop the previous diagnostic listener on UDP 45321 or select another port as the final host argument. The old host_diag.exe firewall rule does not cover win-host.exe. If necessary, run the following in an elevated terminal after checking the Mac IP, network interface and program path. Remove the test rule when done.

~~~powershell
New-NetFirewallRule -Name P2PViewer-AMF-Test -DisplayName "P2P Viewer AMF test" -Direction Inbound -Action Allow -Protocol UDP -LocalPort 45321 -InterfaceAlias "Wi-Fi" -RemoteAddress 192.168.88.111 -Program (Resolve-Path .\target\release\win-host.exe).Path -Profile Public,Private
~~~

Start one session from an ordinary Windows terminal. Use test-stream instead of serve for a GPU pattern without desktop access. Only share a desktop you intend the paired peer to see. Ctrl+C stops the host.

~~~powershell
.\target\release\win-host.exe serve 60 h264 35
~~~

From the same source revision on macOS run:

~~~sh
cargo run --release --locked -p core-net --example client_cli -- receive 192.168.88.102:45321 30
~~~

Compare fingerprints before accepting and enter the one-use PIN. The client discards assembled frames after checking Annex B prefixes and counting bytes, IDRs and missing IDs. Gaps exclude any missing tail after the last complete frame. The client does not decode, display or save the desktop. Use auto instead of the address to test mDNS.

~~~powershell
Remove-NetFirewallRule -Name P2PViewer-AMF-Test
~~~

## Metrics and limits

Capture holds one DXGI surface through AMF output. Encode timing begins after acquisition and ends when compressed bytes are ready. Process CPU includes all threads, normalized by available logical CPUs, with the one-core figure also printed. Compare local and paired results separately. Neither measures glass-to-glass latency.

Video uses one paired QUIC connection, starting at 25 Mbps CBR. The queue threshold is one average frame at the current target bitrate. For H.264 at 60 FPS, serve and test-stream recheck excess backlog at four absolute offsets within a window of up to 1 ms, subtracting that time from the send timeout. The retry allowance excludes measured encode time and reserves 7 ms for an IDR or 1 ms for a delta frame. Other modes reject excess backlog immediately. Only the over-budget path spins briefly, sampling at 1/8, 3/8, 5/8 and 7/8 of the window. Missed offsets are skipped. A late sample rejects the frame even if the queue drained. The one-frame send timeout also bounds partial sends.

Attempts equal admitted plus late plus still queued. No slack counts frames without time to retry. The timing line distinguishes deadlines missed before a queue read from deadlines crossed during a read, including thread preemption. Total wait is elapsed wall time, not CPU time. An admission can still time out during submission. Counts reflect local queue pressure, not delivery at the receiver.

Local drops force a fresh IDR. For serve and test-stream at H.264 60 FPS, three drops within one second trigger a 10% cut rounded down to whole Mbps (500 ms cooldown, 10 Mbps floor). The target rises by 1 Mbps after three seconds without drops or rate changes, up to 25 Mbps. Other default modes retain the 20% cut on a drop outside the cooldown. RV21 and RV22 controls are unchanged. A client RequestIDR takes effect on the next available frame. This controller observes sender pressure only. For serve and test-stream requested at H.264 60 FPS the periodic IDR interval grows from 60 to 120 to 240 encoded frames during clean runs. A sender retry or a peer refresh forces the next frame to be an IDR and resets the interval to 60. Other default modes keep the fixed interval.

For serve and test-stream requested at H.264 60 FPS the host asks AMF for a maximum access unit size of 192 KiB (1,572,864 bits). This is a trial target for both IDR and delta frames, roughly four average frames at 25 Mbps. The driver may exceed it. The sender never truncates compressed frames. If the property is rejected, the host logs a warning and continues with driver defaults. Watch for reduced detail on refreshes. The over-target counts include local drops, while IDR size percentiles count only admitted frames.

Run cargo test --release --locked -p win-host detailed_idr -- --ignored --nocapture to compare the same detailed synthetic texture with and without the hint. This requires AMD AMF and ffprobe. It checks decodability and frame types. Wi-Fi and visual quality need a desktop run.

Next frame drops reports dropped versus observed successors of admitted IDRs. Startup and periodic IDRs are grouped together. Recovery covers both sender and peer triggers. Dropped IDRs and the final IDR without a successor do not contribute to the denominators. Sent IDR sizes measure compressed bytes admitted by the sender, without packet headers.

For desktop runs, DXGI mode shows the reported output refresh rate when available. Acquired includes pointer-only events. Merged updates count additional accumulated frames per acquisition. Timeouts mean no frame was returned within the wait interval. Total wait includes timeouts. Late starts and skipped slots measure scheduling delays and can overlap with slow acquisition or encoding. Sender drops only concern network transmission and are always zero in bench mode.

## Phase 2.1 paired comparison

Use the same firewall setup as above. On Windows, run the following in an unlocked interactive desktop. Leave the same looping high-motion scene visible throughout both cases. The first active AMD display is captured at its native size. Confirm the CLI reports 2560x1440 and 60 Hz.

~~~powershell
.\target\release\win-host.exe live 300
~~~

Use live-pattern instead of live to exercise the transport with generated 1440p colors. The default duration is 300 seconds per codec. A short smoke test can use live 15. A second optional number sets the UDP port.

On Mac, run from the matching source tree and pair once.

~~~sh
cargo run --locked --release -p core-net --example client_cli -- live 192.168.88.102:45321
~~~

The client prints its report directory under ~/.p2p-viewer (or P2P_VIEWER_DIR). Each completed case updates live.json and saves CODEC-frames.csv and CODEC-input.csv. A full run has two JSON entries and four CSVs. A missing second entry means the run is incomplete.

- Complete percentage divides reassembled frames by all encoded frames, including sender drops and missing tail frames.
- Datagram loss compares application chunks admitted to Quinn with chunks received by the drain deadline. It includes late or locally discarded chunks. It does not isolate radio loss.
- Jitter is the p95 absolute difference between consecutive complete-frame arrival intervals and the nominal frame period, including gaps.
- IDR probe time and gap recovery measure time from request to the next complete IDR. Periodic or already in-flight IDRs can also satisfy a request. An empty recovery list means no completed gap recovery was observed.
- Input CSV blank RTT indicates a timeout. Compare sent counts with 50 probes per second to detect skipped ticks. RTT measures synthetic reliable wheel echoes, excluding OS input and rendering.
- The automated verdict also requires no timed-out probes, an IDR and no pending recovery. Synthetic and short cases are diagnostic only. Neither the verdict nor the CLI validates picture quality or glass-to-glass latency.

## Phase 2.2 H.264 input latency comparison

Use the same Wi-Fi firewall rule, same unlocked display, and identical looping high-motion content across the eight trials. Stop any earlier listener. In PowerShell run the following.

~~~powershell
.\scripts\build-win.ps1
.\target\release\win-host.exe tune 30
~~~

From the matching checkout on macOS run the following.

~~~sh
git pull --ff-only
cargo run --release --locked -p core-net --example client_cli -- tune 192.168.88.102:45321
~~~

Check the fingerprint and pair once. Each trial has a 3-second idle measurement, then 30 seconds of desktop capture. Allow roughly 4.5 minutes for all eight. Both peers must support RV22. For a smoke test without desktop access, replace tune on Windows with tune-pattern. It generates simple 1440p colors with much smaller frames than a busy desktop.

| Trial | Change from the H.264 baseline |
| --- | --- |
| baseline | RV21 sender, one-second GOP, shared QUIC, 25 Mbps initial target |
| paced | Schedule IDR packets in groups of 32 across a 6 ms window, inside the existing one-frame deadline |
| gop | Extend stable keyframe intervals from 1 to 2 to 4 seconds. Reset after forced refresh or sender drop |
| priority | Check every 16 chunks and defer video briefly for a recent echo, using a 750 microsecond deadline. OS timing can overshoot |
| rate | Require 3 drops within one second before reducing the target by about 10%, with a 500 ms cooldown. Restore 1 Mbps after 3 clean seconds, within 10 to 25 Mbps |
| dual | Use a second TLS-bound QUIC connection for wheel probes on the same UDP endpoint |
| combined | Apply pacing, GOP, priority and rate changes together |
| combined-dual | Combined settings plus the separate input connection |

Find tune.json, comparison.csv, and per-trial idle input, loaded input and frame CSVs in the printed tune-* folder. The JSON and comparison table are sufficient for a first review. Check for eight completed rows. A short or synthetic run cannot qualify for the five-minute verdict. Use tune 300 for a full run (about 41 minutes). Also check for missing probe samples against 50 Hz. A low RTT with falling FPS, many skipped probes or reduced bitrate is a tradeoff. Repeat before selecting a default. No decoded quality or presentation latency is measured.

### Focused validation after the first Wi-Fi run

Update both checkouts. Run the following in the unlocked Windows session using the same 1440p60 motion loop throughout.

~~~powershell
.\scripts\build-win.ps1
.\target\release\win-host.exe verify
~~~

On the Mac use the existing client command after pulling the matching version.

~~~sh
cargo run --release --locked -p core-net --example client_cli -- tune 192.168.88.102:45321
~~~

One PIN covers baseline, paced and dual, each with 3 seconds idle plus 300 seconds of capture. Allow about 15.5 minutes. Check the printed tune-* directory for three entries in tune.json and comparison.csv. Use verify-pattern 3 for a short GPU-only smoke test. Use tune on Windows for the original eight trials.

### Isolate periodic latency spikes

Update both peers. Run the Windows host from an interactive session.

~~~powershell
.\scripts\build-win.ps1
.\target\release\win-host.exe isolate
~~~

Use the same Mac client command as for verify.

~~~sh
cargo run --release --locked -p core-net --example client_cli -- tune 192.168.88.102:45321
~~~

Keep the same moving desktop visible from the beginning. After PIN pairing the host waits five minutes without capturing or sending video while the client probes the second QUIC connection. Capture starts automatically. The next five minutes use dual with burst video. After a three-second idle reference the final five minutes use dual with paced IDRs. Both video cases use the same rate and GOP policy. Ctrl+C stops the run. Use isolate-pattern 4 for a short synthetic smoke test.

Share timeline.csv, comparison.csv and tune.json from the printed tune-* folder. The first idle reference is much longer than the second. Compare absolute loaded RTT and inspect the timeline before interpreting idle deltas. Each second is relative to its own case and phase. The timeline counts sent probes, timeouts, replies of at least 20 ms and nearest-rank p95/p99 of replies within 250 ms. Empty percentiles indicate no timely replies. Seconds without probes are absent. Neither endpoint stores desktop images.

### Selected 60 FPS H.264 profile

The default serve and test-stream paths pace IDRs when the effective H.264 frame rate is 60 FPS. Video-only client_cli receive remains compatible and opens one connection. Input-capable peers can bind a secondary QUIC connection via LK12. It currently supports diagnostic wheel echoes only. The isolate suite continues to compare burst and paced video with actual concurrent echo traffic. HEVC, 120 FPS and benchmark controls retain their previous policies.
