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
- [x] Measure the physical Windows-to-macOS Wi-Fi stream at 50 Mbps / 60 FPS via direct IPv4. The earlier Wi-Fi baseline is provisionally acceptable for testing. The original datagram RTT goal remains separate.
- [x] Compare all 12 bitrate and FPS combinations on the physical Wi-Fi network.
- [ ] Investigate reliable input p95 under load and repeat the 25 and 50 Mbps tests at 60 FPS.

**2026-12-12 · ST01 over Wi-Fi** — 3 s idle, then 10 s of synthetic video. The host missed one scheduling deadline and queued 599 of 600 frames. The client assembled all 599 frames (54,509 chunks, 49.917 useful Mbps, 59.9 FPS). No backpressure skips or incomplete frames after enqueue. Assembly p95 was 12.651 ms from first to last chunk.

| Reliable input | Sent / scheduled | Timeouts | Mean ms | p50 ms | p95 ms | p99 ms | Max ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Idle | 150/150 | 0 | 4.980 | 4.701 | 7.466 | 13.415 | 16.860 |
| 50 Mbps / 60 FPS | 492/500 | 0 | 7.828 | 7.137 | 13.075 | 19.946 | 23.786 |

Under load, input p95 rose by 5.609 ms and 118 of 492 replies took over 10 ms. Eight input slots were skipped before transmission. The test did not measure capture, decoding or display latency.

**ST01 Wi-Fi matrix, direct IPv4** — 3 s idle (input p95 6.068 ms), then 10 s per case. All 5,694 input records matched the CSV. No submitted probe timed out. The loaded cases skipped 455 of 6,000 scheduled input slots. Input percentiles exclude those slots.

| Mbps | FPS | Complete / target | Useful Mbps | Assembly p95 ms | Input p95 ms | Input p99 ms | Missed input slots / 500 | Frames skipped by backpressure |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 30 | 300/300 | 10.000 | 8.749 | 7.850 | 17.182 | 4 | 0 |
| 10 | 60 | 600/600 | 10.000 | 4.947 | 8.648 | 13.748 | 3 | 0 |
| 10 | 120 | 1200/1200 | 10.000 | 3.745 | 10.855 | 19.865 | 7 | 0 |
| 25 | 30 | 299/300 | 24.917 | 13.442 | 12.859 | 18.932 | 7 | 0 |
| 25 | 60 | 600/600 | 25.000 | 7.543 | 11.355 | 17.026 | 3 | 0 |
| 25 | 120 | 1194/1200 | 24.875 | 5.755 | 10.770 | 16.675 | 5 | 0 |
| 50 | 30 | 299/300 | 49.833 | 17.596 | 14.168 | 18.505 | 5 | 0 |
| 50 | 60 | 600/600 | 50.000 | 13.803 | 16.425 | 27.520 | 17 | 0 |
| 50 | 120 | 1195/1200 | 49.792 | 8.840 | 17.299 | 27.260 | 17 | 5 |
| 100 | 30 | 300/300 | 100.000 | 40.530 | 30.129 | 49.771 | 118 | 0 |
| 100 | 60 | 587/600 | 97.833 | 25.140 | 34.223 | 46.336 | 138 | 13 |
| 100 | 120 | 1174/1200 | 97.833 | 14.440 | 30.184 | 44.230 | 131 | 26 |

Only 10 Mbps at 30 and 60 FPS met all proposed screening thresholds (drop <1%, useful throughput at least 95%, input p95 <10 ms, p99 <20 ms, zero timeouts, backpressure skips <1%). Use 10 Mbps at 60 FPS as the responsiveness reference and 25 Mbps at 60 FPS as the next optimization case. Synthetic traffic does not establish image quality. At 50 Mbps / 60 FPS, p95 rose from 13.075 ms in the standalone run to 16.425 ms in the matrix despite full frame delivery.

### Phase 1.2 — Input latency and pacing experiments

- [x] Preserve ST01 and implement the [OP12 comparison](../crates/core-net/README.md#phase-12-ab-benchmark) with shared burst, 32/16/8 packet groups and adaptive pacing.
- [x] Compare shared and secondary QUIC input connections on one UDP port, bound to a single PIN pairing.
- [x] Generate overlapping 125/500/1000 Hz mouse datagrams and 50 Hz reliable key probes. Record RTT, dispatch lag, skipped slots and unreturned probes separately.
- [x] Export event CSV and JSON metrics, apply explicit eligibility criteria and rank results per polling rate.
- [ ] Validate at 50 Mbps / 60 FPS on physical Wi-Fi, repeat at 25 Mbps and verify repeatability before adopting a transport change.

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
