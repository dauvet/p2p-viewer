# p2p-viewer — Technical Specification & Roadmap

## 1. Network & Transport (`_p2pviewer._udp.local.`)
- **Transport:** QUIC (`quinn`) over LAN UDP with TLS 1.3.
- **Pairing:** TOFU (Trust On First Use) with 6-digit PIN (60s TTL). Persist peer cert SHA-256 fingerprint locally.
- **Channels:**
  - `Video`: QUIC Unreliable Datagrams (12-byte header: `[type:u8][frame_id:u32][chunk_idx:u16][total_chunks:u16][flags:u8][reserved:u16]`). Drop incomplete old frames; send `RequestIDR` on loss.
  - `MouseMove`: QUIC Unreliable Datagrams (Absolute & Relative delta).
  - `Key / MouseClick`: QUIC Reliable Uni-Stream (Windows Hardware ScanCodes).
  - `Audio`: QUIC Unreliable Datagrams (Opus 48kHz Stereo, 10ms frame).
  - `Control / Clipboard`: QUIC Reliable Bi-Stream (Capability negotiation, monitor switch, text/image clipboard < 10MB).

## 2. Implementation Phases

### Phase 1: Core Network & Protocol (`crates/protocol`, `crates/core-net`)
- [x] Define packet structs in `crates/protocol`.
- [x] Implement QUIC Server/Client with Datagram Packetizer/Depacketizer.
- [x] Implement mDNS discovery (`_p2pviewer._udp.local.`) and 6-digit PIN pairing.
- [ ] **DoD:** Mac & Windows CLI test binaries discover each other on LAN, pair via PIN, and achieve < 2ms Datagram RTT.

**[Phase 1 LAN test](../crates/core-net/README.md) — 2026-12-12, macOS → Windows over Wi-Fi**

- [x] macOS resolved the Windows host via mDNS. The initial QUIC connection timed out.
- [x] A separate direct IPv4 run completed the QUIC handshake, fingerprint comparison and PIN pairing. Negotiated datagram limit was 1162 B.
- [x] Complete discovery and PIN pairing in the same benchmark run (mdns=true).
- [ ] Confirm the stored fingerprint matched on reconnect. The reports do not record whether the fingerprint was already trusted.
- [x] Implement paired raw UDP and QUIC diagnostics, configurable probe sizes and gaps, host timing, jitter, JSON summaries and CSV samples.
- [x] Compare the paired benchmarks on physical macOS and Windows machines over Wi-Fi.
- [ ] RTT target remains open. Neither transport recorded a sample below 2 ms.

| Probe bytes | Received | Lost/late | Min ms | Mean ms | p50 ms | p95 ms | p99 ms | Max ms | Below 2 ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 54 | 1000/1000 | 0 | 2.642 | 4.190 | 4.098 | 5.435 | 7.249 | 37.696 | 0/1000 |

**Paired Wi-Fi benchmark** — 200 measured probes per transport for each combination of 64, 512 and 1100 bytes and 0, 1, 5, 10 and 16 ms post-reply gaps. Pooled percentiles use the original CSV samples.

| Transport | Received | Min ms | Mean ms | p50 ms | p95 ms | p99 ms | Max ms | Below 2 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Raw UDP | 3000/3000 | 2.487 | 3.696 | 3.389 | 4.917 | 7.095 | 81.756 | 0/3000 |
| QUIC | 3000/3000 | 2.660 | 3.905 | 3.676 | 5.104 | 6.976 | 15.936 | 0/3000 |

The mean difference was 0.209 ms across separate measurement windows. QUIC averaged 3.529 ms with no added gap versus 4.190 ms with a 10 ms gap. Repeat the matrix with Ethernet on the Windows side to isolate the effect of one wireless hop.

### Phase 1.1 — Streaming stress benchmark

- [x] Generate bounded synthetic QUIC video bursts at 10/25/50/100 Mbps and 30/60/120 FPS.
- [x] Track scheduling misses, queue pressure, reassembly, useful bitrate, CPU and peak memory.
- [x] Compare reliable input RTT against an idle baseline and export JSON and CSV [stress reports](../crates/core-net/README.md#phase-11-streaming-stress-test).
- [x] Exercise 50 Mbps at 60 FPS for 10 seconds and all 12 short cases on Windows UDP loopback.
- [ ] Record the physical macOS / Windows Wi-Fi results and evaluate frame loss and input RTT under load. The earlier Wi-Fi baseline is provisionally acceptable for testing. The original datagram RTT goal remains separate.

### Phase 2: Windows Capture & Hardware Encode (`native/win-hwenc`, `native/win-host`)
- [ ] Implement DXGI Desktop Duplication in C++20.
- [ ] Pipe `ID3D11Texture2D` directly to NVENC/AMF/oneVPL (H.265/H.264 Annex-B, 0 B-frames, CBR, Intra-Refresh).
- [ ] Expose C-ABI to `win-host` and stream encoded frames over `core-net`.
- **DoD:** Stable 60/120fps capture & encode with < 5% CPU usage.

### Phase 3: macOS Native Client & Metal Renderer (`crates/core-ffi`, `apple/P2PViewerMac`)
- [ ] Build `core-ffi` static lib (`.a`) and C header (`.h`) via `cbindgen`.
- [ ] Create SwiftUI Xcode project bridging `core-ffi`.
- [ ] Implement `VTDecompressionSession` (RealTime) -> `CVPixelBuffer` -> `CVMetalTextureCache` -> `CAMetalLayer` (YCbCr to RGB Metal shader).
- **DoD:** macOS displays live Windows screen at 60/120fps with < 12ms glass-to-glass latency.

### Phase 4: Full Control Input & Windows Service
- [ ] macOS: Implement `CGEventTap` (intercept system shortcuts, Mac/Win keymap modes, relative mouse lock).
- [ ] Windows: Implement `SendInput` (ScanCodes + Absolute/Relative mouse).
- [ ] Windows: Split into `HostService` (`SYSTEM`) + `HostAgent` (`OpenInputDesktop` / `SetThreadDesktop`) to control UAC & Lock Screen.
- **DoD:** Seamless control across desktop, Task Manager, UAC prompts, and Lock Screen.

### Phase 5: Audio, Clipboard & UX Polish
- [ ] Windows WASAPI Loopback + Opus -> macOS `AVAudioEngine`.
- [ ] Bidirectional Clipboard sync with loop prevention.
- [ ] SwiftUI Discovery Cards, Floating HUD (monitor switch, relative mouse, Ctrl+Alt+Del, live Stats Overlay), and Windows System Tray UI.
- **DoD:** Production-ready `.app` (macOS) and Service installer (Windows).
