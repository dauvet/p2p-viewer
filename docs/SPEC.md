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
- [x] Run the short physical Wi-Fi comparison at 50 Mbps / 60 FPS and 125 Hz.
- [x] Compare 50 and 25 Mbps at 125/500/1000 Hz in the full OP12 matrix.
- [ ] Repeat matched trials with interleaved idle controls before adopting a transport change.

**OP12 short run, direct IPv4** — 2 s per case, 125 Hz mouse and 50 Hz keyboard. All 3,850 scheduled events had timely replies. All ten loaded cases completed 120/120 frames and delivered 50 Mbps each. No case met the proposed thresholds. Even without video, mouse and keyboard p95 exceeded 10 ms.

| Case | Pacing | Input connection | Mouse p95 ms | Key p95 ms | Mouse p99 ms | Key p99 ms | Assembly p95 ms |
| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Idle | Shared | 10.70 | 12.74 | 15.56 | 15.53 | n/a |
| 2 | Burst | Shared | 18.03 | 15.05 | 29.27 | 29.22 | 13.51 |
| 3 | Burst | Dual | 13.44 | 13.89 | 18.52 | 17.36 | 14.08 |
| 4 | Group32 | Dual | 13.92 | 12.38 | 18.90 | 14.91 | 14.38 |
| 5 | Group32 | Shared | 13.48 | 11.77 | 26.98 | 20.76 | 12.82 |
| 6 | Group16 | Shared | 13.66 | 12.47 | 17.70 | 13.57 | 14.54 |
| 7 | Group16 | Dual | 12.81 | 15.43 | 22.55 | 19.95 | 13.31 |
| 8 | Group8 | Dual | 14.97 | 14.91 | 32.45 | 19.41 | 15.20 |
| 9 | Group8 | Shared | 14.20 | 12.65 | 22.20 | 17.04 | 15.27 |
| 10 | Adaptive | Shared | 13.83 | 13.33 | 20.59 | 16.03 | 13.72 |
| 11 | Adaptive | Dual | 14.70 | 13.48 | 23.60 | 17.55 | 12.05 |

Group32 shared had the lowest worst-channel p95 (13.48 ms versus 18.03 ms for shared burst), but both p99 values exceeded 20 ms. Group16 shared kept both p99 values below 20 ms with a similar worst-channel p95 (13.66 ms). Retest both candidates. No default changed.

**OP12 full Wi-Fi matrix — direct IPv4, 60 FPS, 5 seconds per case.** Each run has 3 idle and 30 loaded cases. CSV and JSON agree across 195,250 scheduled events. No loaded case passed both input p95 targets. Reported drops reconcile with sender counters. All fully queued frames were assembled.

| Mbps | Complete frames | Queue skips | Late skips | Partial frames | Assembly p95 <10 ms | Dual wins on input |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 50 | 8880/9000 | 110 | 1 | 9 | 0/30 | 7/15 |
| 25 | 8974/9000 | 21 | 1 | 4 | 6/30 | 9/15 |

The table below minimizes the higher of mouse and key p95 within each rate. These are diagnostic candidates, not passing configurations.

| Mbps | Hz | Case | Pacing | Link | Mouse p95 ms | Key p95 ms | Assembly p95 ms | Complete frames |
| ---: | ---: | ---: | --- | --- | ---: | ---: | ---: | ---: |
| 50 | 125 | 10 | Adaptive | Shared | 22.102 | 20.798 | 15.915 | 299/300 |
| 50 | 500 | 22 | Adaptive | Shared | 17.151 | 17.273 | 14.243 | 300/300 |
| 50 | 1000 | 25 | Burst | Dual | 19.578 | 19.080 | 14.200 | 300/300 |
| 25 | 125 | 4 | Group32 | Dual | 11.641 | 13.369 | 12.266 | 300/300 |
| 25 | 500 | 21 | Adaptive | Dual | 14.981 | 17.109 | 11.249 | 299/300 |
| 25 | 1000 | 24 | Burst | Shared | 14.482 | 14.114 | 7.677 | 300/300 |

At 25 Mbps only burst met the assembly threshold (both connection modes at all three rates). Keep shared burst as the 25 Mbps reference. At 50 Mbps retest shared adaptive alongside burst. The higher idle input p95 varied from 8.74 to 26.33 ms across rounds, so unreplicated differences cannot establish causality. No runtime defaults changed.

### Phase 2: Windows Capture & Hardware Encode (`native/win-hwenc`, `native/win-host`)

- [x] Implement DXGI Desktop Duplication in C++20. Interactive capture confirmed at 2560x1440.
- [x] Pass a D3D11 texture to AMD AMF for H.264 and HEVC Annex B with ultra-low latency, CBR, intra-refresh settings and IDR controls.
- [x] Expose C-ABI to win-host and stream encoded frames over core-net with a paired CLI receiver.
- [ ] Validate live desktop frame rate and LAN receipt on Windows and Mac. NVENC and Intel oneVPL remain unimplemented.
- [ ] **DoD:** Stable 60/120fps capture & encode with < 5% CPU usage.

#### AMD Radeon 780M · 2026-12-12

[Build and test steps](../native/win-host/README.md). Release mode, 1080p GPU color pattern, 10 seconds, target 25 Mbps. CPU is process utilization normalized by available logical processors.

| Codec | Frames | FPS | p95 encode ms | Max ms | CPU | Actual Mbps |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| H.264 | 600 | 60.00 | 2.939 | 27.551 | 0.14% | 1.21 |
| HEVC | 1200 | 120.00 | 3.104 | 20.796 | 0.15% | 1.61 |

Both runs had individual frames above the frame budget. Separate five-second paired Windows loopback tests assembled 301 AVC and 601 HEVC frames with zero observed gaps and zero sender drops. ffprobe decoded 65 frames per codec with only I/P pictures including a forced IDR and a bitrate change. Effective intra-refresh distribution has not been measured.

The execution session returned E_ACCESSDENIED (0x80070005) at DuplicateOutput. Pattern runs bypass desktop acquisition and cannot establish actual desktop FPS, 25 Mbps LAN performance or Phase 2 completion.

#### Interactive DXGI at 2560x1440

| Source | Codec and target | Frames | FPS | Encode p95 ms | Normalized CPU | Mbps |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Desktop, 30.00 s | AVC 60 | 1486 | 49.53 | 6.785 | 0.25% | 18.34 |
| Desktop, 30.01 s | HEVC 120 | 1530 | 50.98 | 6.917 | 0.30% | 10.11 |
| Color pattern, 10 s | AVC 60 | 600 | 60.00 | 4.191 | 0.20% | 2.03 |
| Color pattern, 10 s | HEVC 120 | 1200 | 120.00 | 4.079 | 0.62% | 2.70 |

Local tests only. Both desktop runs meet the CPU target and miss the FPS target. Each pattern run exceeded its encode budget once. The patterns bypass DXGI and are easier to compress. Desktop update cadence and capture wait were not measured in the original runs.

### Phase 2.1 - Paired real video benchmark

- [x] Cap the capture and AMF clocks at the rounded DXGI refresh rate when available. Exclude pointer-only events from encoded frames.
- [x] Compare AVC and HEVC on one paired connection, 60 FPS requested, native display resolution, 25 Mbps initial target, 300 seconds per codec.
- [x] Measure complete frames, application datagram delivery, arrival jitter, IDR recovery and concurrent reliable input echo. Write live.json and per-codec frame and input CSVs.
- [ ] Confirm both cases on a moving 2560x1440 desktop over Windows to Mac Wi-Fi without disconnects. Targets per case are at least 59 encoded FPS, encode p95 below 5 ms, normalized host CPU below 5%, at least 99.5% complete frames and input RTT p95 below 10 ms. Check timeouts and outstanding IDRs separately.

Windows AMF 1440p color pattern over paired loopback, 30 seconds each. This is a transport and reporting check. Pattern rates were only 2.15 and 1.49 Mbps.

| Codec | Complete | Missing datagrams | Encode p95 ms | Input p95 ms | IDR probe ms | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| AVC | 1800/1800 | 0/7453 | 4.213 | 1.470 | 17.264 | 0.60% |
| HEVC | 1800/1800 | 0/5336 | 4.411 | 1.260 | 16.150 | 0.42% |

#### Windows to Mac over Wi-Fi, 2026-12-12

- [x] Complete both 300-second RV21 desktop cases at 2560x1440, 60 Hz, AMD Radeon 780M.
- [x] Meet encoded FPS, encode p95, CPU and complete-frame thresholds for both codecs.
- [ ] Bring reliable input RTT p95 below 10 ms. Phase 2.1 remains open.

| Metric | H.264 | HEVC |
| --- | ---: | ---: |
| Encoded / received FPS | 59.91 / 59.75 | 59.70 / 59.46 |
| Complete / encoded | 17,925 / 17,972 | 17,837 / 17,909 |
| Complete frames | 99.738% | 99.598% |
| Sender drops | 40 | 69 |
| Missing / queued datagrams | 18 / 195,623 | 8 / 189,944 |
| Received Mbps / final target Mbps | 5.71 / 15 | 5.56 / 17 |
| Encode p95 ms | 4.451 | 4.437 |
| Normalized host CPU | 0.506% | 0.534% |
| Frame arrival jitter p95 ms | 13.220 | 16.467 |
| Input RTT p50 / p95 / p99 ms | 4.210 / 12.863 / 33.106 | 4.462 / 17.156 / 36.855 |
| RTT at least 10 ms / probes | 1,109 / 15,000 | 1,681 / 15,000 |
| Input timeouts | 0 | 0 |
| Gap recovery count / p95 ms | 37 / 51.629 | 54 / 34.016 |

Both cases finished with no pending IDR. Application datagram deficits include late arrivals. Sender drops include abandoned partial frames, so these counters cannot be added to infer network loss.

Using client CSV timestamps, group probes sent within 20 ms before or after any complete IDR arrival. Nearest-rank RTT p95 in this group was 18.479 ms for AVC (679 probes) and 24.022 ms for HEVC (713 probes). Outside the windows it was still 11.788 and 16.228 ms. IDRs accounted for 33.4% and 39.5% of received frame bytes respectively. The association does not establish causation.

Use AVC as the next comparison baseline. Repeat with the same motion loop and test IDR pacing separately from input isolation, with an idle RTT baseline for each run. One sequential pair cannot establish codec superiority or sustained 25 Mbps performance. The receiver did not decode or display the frames.

### Phase 2.2 - Input latency optimization trials

- [x] Implement the [RV22 H.264 comparison](../native/win-host/README.md#phase-22-h264-input-latency-comparison) with a 3-second paired idle reference before each trial.
- [x] Isolate IDR pacing, adaptive GOP, input priority, bitrate hysteresis and TLS-bound dual QUIC. Compare combined changes on shared and separate connections.
- [x] Export per-trial RTT p95 and p99, timeouts, delta from idle, video delivery and sender metrics. Keep RV21 defaults unchanged.
- [x] Windows 1440p AMF pattern smoke test, 5 seconds per trial on loopback. All eight trials delivered 300/300 frames each, with zero loaded probe timeouts. Loaded p95 ranged from 0.549 to 0.679 ms. Adaptive GOP trials received four IDRs versus six in the baseline, including the explicit refresh probe.
- [x] Compare all eight profiles for 30 seconds each on Windows to Mac Wi-Fi.
- [x] Run 300 seconds each of baseline, paced and dual on the 1440p60 desktop over Wi-Fi.
- [x] Verify p95 below 10 ms, supplemental p99 below 20 ms and no timeouts alongside the existing Phase 2.1 video and CPU targets. Validate over 300 seconds per trial before selecting defaults. Low-complexity GPU patterns and loopback do not establish Wi-Fi performance.

#### RV22 desktop screening, 2026-12-12

Eight sequential 30-second H.264 runs at 2560x1440, 3 seconds idle before each. All comparison.csv fields agree with tune.json at CSV precision. The 11,999 loaded echoes had no timeouts. Combined sent 1,499 of its 1,500 nominal probes. No pending IDR remained.

| Trial | Idle p95 ms | Loaded p95 ms | Delta ms | Loaded p99 ms | Complete % | Encode p95 ms | Received Mbps |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| baseline | 6.685 | 16.373 | 9.688 | 37.528 | 99.609 | 4.956 | 8.491 |
| paced | 8.197 | 9.988 | 1.791 | 16.570 | 99.722 | 4.981 | 8.161 |
| gop | 6.583 | 14.746 | 8.164 | 32.492 | 99.888 | 4.943 | 11.431 |
| priority | 5.936 | 12.231 | 6.295 | 28.202 | 99.611 | 4.948 | 7.767 |
| rate | 5.789 | 17.122 | 11.333 | 38.885 | 99.165 | 5.039 | 17.199 |
| dual | 9.762 | 10.188 | 0.426 | 19.727 | 99.666 | 4.929 | 8.510 |
| combined | 6.371 | 17.460 | 11.090 | 36.611 | 99.218 | 5.029 | 11.723 |
| combined-dual | 9.566 | 17.251 | 7.685 | 32.110 | 98.833 | 5.004 | 22.071 |

Only paced cleared all numerical thresholds in this short run. Its p95 was just 0.012 ms below the limit and encode p95 was 0.019 ms below the limit. Compared with baseline, observed input p95 was 39.0% lower and p99 was 55.8% lower. Dual had the smallest increase from idle but exceeded the absolute p95 limit. Idle conditions and delivered bitrates varied. This single pass does not establish causality.

#### RV22 focused verification, 2026-12-12

The three sequential 300-second H.264 cases match the CSV at its reported precision. All used a 2560x1440 desktop at 60 Hz with 15,000 reliable wheel probes per loaded case. No outstanding IDR remained. **None qualified for a default change.**

| Metric | Baseline | Paced | Dual |
| --- | ---: | ---: | ---: |
| Idle p95 ms (150 probes) | 74.405 | 11.851 | 6.601 |
| Loaded p95 / p99 ms | 15.711 / 42.314 | 14.247 / 34.734 | 13.129 / 33.886 |
| Loaded timeouts (250 ms) | 58 | 0 | 0 |
| Encoded / complete FPS | 59.81 / 59.27 | 59.85 / 59.68 | 59.91 / 59.75 |
| Complete / encoded frames | 17,782 / 17,944 | 17,904 / 17,956 | 17,925 / 17,972 |
| Complete % | 99.097 | 99.710 | 99.738 |
| Encode p95 ms | 4.276 | 4.240 | 4.291 |
| Host CPU % | 0.486 | 0.487 | 0.526 |
| Sender drops | 160 | 45 | 43 |
| Missing / queued datagrams | 9 / 173,388 | 17 / 158,733 | 10 / 184,988 |
| Received Mbps | 5.032 | 4.576 | 5.383 |

Both paced and dual met the frame, CPU, encode and timeout thresholds but missed both RTT thresholds. The short paced result did not hold over five minutes. Dual had the lowest observed loaded RTT percentiles. Idle p95 varied more than the differences between loaded cases. Each idle window lasted only three seconds. The negative baseline delta cannot establish that streaming reduced RTT. Timed-out echoes are excluded from percentiles.

Keep current defaults. Inspect per-probe and frame timestamps for clustered stalls, IDR overlap and persistent latency before deciding on another transport change. The summary files cannot distinguish these patterns or attribute them to Wi-Fi.

#### RV22 timing analysis, 2026-12-13

All nine client CSVs agree with the three 300 s summaries on nearest-rank input p95/p99 at CSV precision, complete frame and IDR counts and received payload rates. Loaded samples use the client clock from the case start. RTT percentiles exclude timeouts.

All 58 baseline timeouts fall between 250.283 and 251.542 seconds (runs of 37, 1 and 20). Complete frame arrivals paused for 1,118.6 ms between consecutive IDs 14980 and 14981. There were 126 missing frame IDs across arrival gaps ending in [250,254) seconds, out of 162 incomplete or unsent frames. Omitting [250,260) still leaves input p95/p99 at 14.519/32.501 ms.

| Case | p95 near IDR ms | p95 away ms | p95 before small frame ms | p95 before large frame ms |
| --- | ---: | ---: | ---: | ---: |
| baseline | 78.049 | 14.221 | 12.931 | 52.917 |
| paced | 20.056 | 13.403 | 12.288 | 28.101 |
| dual | 17.910 | 12.521 | 11.578 | 30.538 |

Near means the probe was sent within 20 ms either side of a complete IDR arrival. Size groups use the next complete frame after the probe, below 16,000 or at least 100,000 bytes respectively. This is an association with client arrival times, not a measurement of encoder or queue causality.

Count timely replies with RTT at least 20 ms per one-second send bin. In dual, five 3-second intervals starting at 22, 85, 148, 211 and 274 seconds contained 248 of 402 such probes (61.7% in 5% of the run). Outside these intervals p95/p99 were still 10.691/20.960 ms. The same lag appears with pacing (starts near 9, 72, 135, 199 and 262 seconds). Pearson correlation between bin counts 63 seconds apart after excluding near-IDR probes was 0.550, 0.735 and 0.809 respectively. Windows were selected after inspecting this run. This does not identify a source of periodic stalls.

- [x] Add isolate mode and per-second timeline output without changing production defaults.
- [x] Check for recurrence with 300 s of input-only traffic on the bound secondary connection. Compare dual versus paced-dual with no other tuning changes. Preserve all probes for acceptance.

#### RV22 isolation result, 2026-12-13

Both 300-second H.264 2560x1440 Wi-Fi trials passed the Phase 2.2 thresholds. All 903 one-second bins reconcile with the summary counts. The initial 300-second input-only reference had 14,999 probes, zero timeouts, RTT p95/p99 7.481/13.833 ms and 73 replies at or above 20 ms. The second idle window was only 3 seconds.

| Metric | Dual | Paced dual |
| --- | ---: | ---: |
| Input RTT p95 / p99 ms | 9.265 / 19.352 | 8.008 / 15.513 |
| Replies at least 20 ms / probes | 142 / 15,000 | 88 / 15,000 |
| Timeouts / pending recovery | 0 / none | 0 / none |
| Complete / encoded frames | 17,970 / 17,984 | 17,967 / 17,983 |
| Complete % | 99.922 | 99.911 |
| Encoded / received FPS | 59.94 / 59.90 | 59.94 / 59.89 |
| Encode p95 ms / normalized CPU % | 4.589 / 0.520 | 4.530 / 0.519 |
| Arrival jitter p95 ms | 8.953 | 7.276 |
| Missing / queued datagrams | 0 / 233,939 | 0 / 173,331 |
| Sender drops | 14 | 16 |
| Received Mbps | 6.925 | 5.068 |

Lag-63 Pearson correlations of per-second counts of RTT >=20 ms were -0.020 (long idle), -0.061 (dual) and -0.064 (paced dual). The previous periodic pattern did not recur. Its cause remains unknown. Different payload rates and sequential runs limit causal claims. The earlier dual run failed, so the current pass does not guarantee performance on every Wi-Fi session.

- [x] Select paced-dual for H.264 60 FPS with paired input. Use paced video alone for video-only peers. Keep benchmark controls unchanged.
- [x] Close Phase 2.2 for this tested desktop and network. No claim of 120 Hz desktop validation, sustained 25 Mbps, decoded picture quality or glass-to-glass latency.

### Phase 3: macOS Native Client & Metal Renderer (`crates/core-ffi`, `apple/P2PViewerMac`)
- [x] Build `core-ffi` static lib (`.a`) and C header (`.h`) via `cbindgen`.
- [x] Create SwiftUI Xcode project bridging `core-ffi`.
- [x] Implement `VTDecompressionSession` (RealTime) -> `CVPixelBuffer` -> `CVMetalTextureCache` -> `CAMetalLayer` (YCbCr to RGB Metal shader).
- [x] Windows FFI loopback with real AMF H.264 and HEVC, PIN pairing and forced decoder refresh.
- [x] Confirm live Windows desktop on physical Mac with H.264 at 2560x1440 source resolution. One HUD sample showed 32.7 FPS, 2.50 ms decode and 27.00 ms callback-to-display. Sustained FPS remains unverified.
- [x] Record M5 internal ProMotion H.264 pattern snapshots. With VSync on/off, Mac total was 24.67/17.75 ms and presentation was 22.37/15.52 ms at approximately 60 FPS. These individual HUD windows do not establish sustained latency or panel refresh.
- [x] Compare VSync and display-link preference on the M5 internal ProMotion screen. The host encoded 7,198 H.264 1080p pattern frames in 120 s (59.98 FPS, 1.29 Mbps, zero sender drops). Native discovery resolved the Windows host.
- [x] Repeat with 2560x1440 desktop capture. Off/High remains the provisional default for displays advertising at least 120 Hz. The 180 s run encoded 10,365 frames (57.58 FPS, 12.84 Mbps), including 351 IDRs. The sender dropped 97 frames and finished at 11 Mbps. Encode p50/p95/max was 6.465/12.501/89.558 ms.
- [x] Recheck 1440p after suppressing duplicate viewer IDR requests. In 180.01 s the host encoded 10,396 frames (57.75 FPS). All 113 local drops exceeded the queue threshold, including 22 IDRs. No send timed out. Peak backlog was 459,456 bytes, with 113 sender retries and 8 peer refreshes after startup. Final target was 11 Mbps. Encode p95 was 7.680 ms.
- [x] Record 180 s desktop recheck baseline. At 58.42 encoded FPS, 123 attempts admitted 3 frames, 110 exceeded the window, 10 remained queued and one additional frame had no slack. All 121 drops were due to backlog. The final target was 10 Mbps. The 3.073 ms maximum included both sleep and the queue read.
- [x] Record 180 s host results for absolute rechecks. Of 123 attempts, 4 were admitted, 87 remained queued and 32 crossed the deadline during a queue read. No sample was late before the read. All 119 drops were backlog drops. The host encoded 58.64 FPS with 0.71% CPU and a 12 Mbps final target. Mac presentation metrics were unavailable.
- [x] Stable bitrate, Windows 1440p desktop over 180 s. Encoded 10,638 frames (59.10 FPS), 325 IDRs and 140 backlog drops. Of these drops, 117 (83.6%) immediately followed an admitted IDR. Rate changed down 18 and up 21 times, finishing at 12 Mbps. Encode p95/max 7.027/459.808 ms. No simultaneous Mac figures were supplied.
- [x] Adaptive GOP desktop run, 1440p over 180 s. The host encoded 10,695 frames (59.42 FPS, 18.99 Mbps). IDRs fell from 325 to 278 but backlog drops rose from 140 to 163. Drops followed 77/112 startup or periodic and 46/127 recovery IDRs. Admitted IDR size p50/p95/max was 351,322/649,815/900,546 bytes. The final target was 16 Mbps. Mac measurements were unavailable.
- [x] Hardware check on the 780M using the same static 1440p detail pattern at 25 Mbps. Five forced IDRs peaked at 1,351,258 bytes with driver defaults and 204,000 bytes with the 192 KiB AMF hint. Both 121-frame sequences passed ffprobe.
- [x] 1440p desktop with 192 KiB hint, 180 s mixed video and VS Code. IDR p50/p95/max was 214,560/223,906/261,878 B and 56/66 IDRs exceeded the hint. Backlog drops fell from 163/10,695 to 20/9,564. Post-IDR drops were 3/46 startup or periodic and 4/17 recovery. Final target was 25 Mbps. The user reported clear motion and readable code. One Mac HUD sample showed 60 FPS input, 8.30 ms Mac total and zero render skips. Sustained Mac FPS and latency remain open.
- [x] Account for 10,800 nominal host slots before cursor retries. 9,564 encoded + 486 cursor-only + 423 timeouts + 327 skipped. The 20 sender drops were already encoded. Peak encode duration was 443.714 ms.
- [ ] Verify same-slot cursor retries with continuous motion and assess long stalls separately. Separate backlog drops from send timeouts. Partial sends are a subset of timeouts. IDR drops overlap both causes. A pending sender retry takes precedence over a simultaneous peer request.

| Desktop mode | FPS shown | Mac p50 (ms) | Mac p95 (ms) |
| --- | ---: | ---: | ---: |
| On / Auto | 56.9 | 24.74 | 29.89 |
| Off / Auto | 57.6 | 6.42 | 8.35 |
| Off / High | 57.4 | 6.31 | 8.14 |
| On / High | 58.0 | 25.01 | 29.50 |

1080p pattern results from the earlier run

| VSync / refresh | Presented in 12 s | Mac p50 (ms) | Mac p95 (ms) |
| --- | ---: | ---: | ---: |
| On / Auto | 720 | 23.17 | 24.00 |
| Off / Auto | 720 | 7.67 | 12.06 |
| Off / High | 719 | 7.68 | 9.28 |
| On / High | 719 | 26.81 | 28.31 |

The measurements start at the Mac compressed-frame callback. They exclude host and network time.

- [x] Automatically summarize confirmed Metal presentations and Mac-only p50/p95 after each session. Cover 60/120 Hz samples, out-of-order callbacks and overflow in CI.
- [x] Smoke-test the 1080p 120 FPS synthetic sender through QUIC loopback to the compressed FFI callback on Windows. In separate 6 s runs, H.264 delivered 720/720 frames and HEVC 718/718 with zero sender drops and one requested IDR per run. This excludes Wi-Fi, decoding and display.
- [x] Add an [offline camera timing tool](../scripts/latency/README.md) and verify pairing across missing transitions with a known synthetic offset. Physical latency remains unmeasured.
- [ ] Verify [native viewer](../apple/P2PViewerMac/README.md) on Mac hardware, including presentation rate and external latency measurement.
- **DoD:** macOS displays live Windows screen at 60/120fps with < 12ms glass-to-glass latency.

### Phase 4: Full Control Input & Windows Service

Phase 3 physical 120 FPS and glass-to-glass measurements are deferred by owner decision. They remain unverified.

- [x] Phase 4.1 implementation: opt-in control in the focused Mac window, physical key mapping, absolute pointer, drag, three buttons and vertical wheel. Paired Windows control uses the active user desktop and tracks held input. See [usage](../apple/P2PViewerMac/README.md#desktop-control).
- [x] Owner confirmed Phase 4.1 basic live control on the Mac and Windows pair. Specific failure cases remain separate.
- [x] Separate PIN pairing, Windows test approval and first confirmed Metal presentation. Keep Compare and control hidden during startup. Request up to three IDRs after RC04 while waiting for the first presentation.
- [x] Handle DXGI_ERROR_ACCESS_LOST in desktop streaming. Pause input, rebuild DXGI and AMF on the same adapter/output, refresh geometry and resume after sending an IDR. Synthetic QUIC loopback switched 1080p to 1440p at frame 45 following two simulated reopen failures. The FFI received 312/312 H.264 frames and 311/311 HEVC frames across the respective 6 s sessions.
- [x] Check ReleaseFrame and recover from DXGI_ERROR_INVALID_CALL or DXGI_ERROR_ACCESS_LOST during acquisition or release. Verified with simulated failures over paired H.264 and HEVC streams.
- [x] Grant standalone control after pairing with the configured test peer. Keep the agent test prompt. Preserve video on SendInput refusal, discard denied actions and retry pending releases.
- [x] Isolate Windows motion, button, keyboard and wheel refusals. Validate absolute click position, retry only failed releases and report input health to the Mac via IE01. Coalesce adjacent motion without crossing reliable input.
- [x] Owner confirmed same-session recovery after exiting League of Legends. During the recovered interval Windows accepted 1,002 moves, 32 button events, 32 key events and 23 scroll events. See [known limitation and acceptance checks](PHASE4.md).
- [ ] Visually confirm the warning on Mac during a live refusal and check that no stale press is replayed.
- [x] Add opt-in host input logs for lease mode, received actions, SendInput results, skipped input and pending releases. No key values or coordinates are recorded.
- [ ] Verify the fullscreen transition on the physical Windows desktop and Mac. The automated environment denied desktop duplication (0x80070005), so live recovery is still unverified.
- [x] Discard unsent input on focus loss, restore local devices when the application resigns active, and terminate a silent control link after three seconds without QUIC ACK progress. Add tests for queue saturation, link loss, viewport edges and shortcut pairing.
- [x] Add optional bounded same-IP PIN re-pairing after standalone control lease expiry and input cleanup. See [Wi-Fi recovery checks](PHASE4.md#re-pair-after-wi-fi-loss).
- [ ] Validate focus loss, network interruption, display boundaries and shortcuts on the Mac and Windows machines together.
- [x] macOS: Implement `CGEventTap` (intercept system shortcuts, Mac/Win keymap modes, relative mouse lock).
- [x] Windows: Add relative motion to the scan code and absolute mouse implementation.
- [x] Add [stable local signing and app-scoped Accessibility migration](../apple/P2PViewerMac/README.md#rebuilds-and-accessibility) to the Mac launcher.
- [x] Refresh stale P2PViewerMac Accessibility entries on changed ad hoc builds and request access from the launched viewer before pairing. Preserve unchanged signatures.
- [ ] Verify the user grant survives a changed build signed by the same identity on macOS.
- [x] CU01 remote pointer for relative control. Extract DXGI shapes before release, coalesce position updates over QUIC, composite in Metal and redraw the last frame on idle desktops. Suppress the overlay in absolute mode.
- [ ] Check actual Windows cursor visibility, text and resize shapes, hotspot alignment, idle motion, Retina resizing, fullscreen recovery and release on physical Windows and Mac hardware.
- [ ] Verify relative lock, both keymaps and opt-in shortcut forwarding on Mac hardware. Confirm pointer release after Escape and focus loss.
- [x] Add optional [LocalService lifecycle control and a non-elevated interactive agent](../native/win-host/README.md#optional-managed-desktop-session). The agent terminates its managed session on lock, service stop or loss of the local console.
- [x] Add read-only console and service diagnostics, reject elevation, supervise both control modes and latch managed service interruptions. Add a disposable Windows CI lifecycle test.
- [ ] Verify installed service pause, resume, stop, user switching and lock termination on the physical Windows host. Validate standard desktop applications separately from elevated ones.
- [ ] Windows: Split into `HostService` (`SYSTEM`) + `HostAgent` (`OpenInputDesktop` / `SetThreadDesktop`) to control UAC & Lock Screen.
- **DoD:** Seamless control across desktop, Task Manager, UAC prompts, and Lock Screen.

### Phase 5: Audio, Clipboard & UX Polish
- [ ] Windows WASAPI Loopback + Opus -> macOS `AVAudioEngine`.
- [ ] Bidirectional Clipboard sync with loop prevention.
- [ ] SwiftUI Discovery Cards, Floating HUD (monitor switch, relative mouse, Ctrl+Alt+Del, live Stats Overlay), and Windows System Tray UI.
- **DoD:** Production-ready `.app` (macOS) and Service installer (Windows).
