# Phase 1 LAN test

Run from the workspace root with the same source and Cargo.lock on both computers. Use a trusted IPv4 LAN. The CLI accepts one active client and stores one trusted host per profile.

## Windows host

```powershell
cargo run --locked --release -p core-net --example host_cli
```

The host registers `_p2pviewer._udp.local.` and listens on UDP 45321. To choose a different port append `-- 45322`. Leave the terminal open. A fresh PIN appears **after** a client connects.

## macOS client

```sh
cargo run --locked --release -p core-net --example client_cli
```

1. Select the Windows LAN address if multiple entries appear.
2. On first use compare the full SHA-256 fingerprint with the Windows console. Enter `yes` only if they match.
3. Enter the six digits on Windows within 60 seconds, including leading zeroes. Each connection allows one attempt. Restart the client to get another PIN.
4. Run the client again. The fingerprint should match automatically. This benchmark still requires a new PIN on each connection.
5. Try a wrong PIN and an expired PIN. Neither should permit probes. Restart the host and check that the stored fingerprint still matches.

If discovery fails, check multicast UDP 5353, local network permissions, host UDP 45321, and whether guest Wi-Fi isolates clients. A direct IPv4 test separates discovery problems from QUIC transport problems. Substitute the host address below.

```sh
cargo run --locked --release -p core-net --example client_cli -- 192.168.1.20:45321 500 64
cargo run --locked --release -p core-net --example client_cli -- auto 1000 1100
```

## Reading results

The arguments are target, measured probe count and total datagram bytes (including header). The default is `auto 500 64`. The negotiated ceiling can be lower than 1200. The client excludes 10 warm-up probes, waits up to 250 ms per reply and sleeps 10 ms between probes. Only one probe is outstanding. Replies must match the current packet. Late replies count as loss. Percentiles use the nearest rank among received probes.

Record connection type, datagram size, sample count, losses, p50, p95, p99, maximum and fraction below 2 ms. Compare Ethernet and Wi-Fi separately. The specification does not define a pass percentile. A successful direct IP run leaves mDNS unverified. RTT includes client and host scheduling and excludes pairing, capture, encoding, decoding and display.

## Identity and local tests

The default profile is `.p2p-viewer` under the current user's home directory. Windows stores `host.der` and private `host.pk8`. The client records `peer.sha256` only after successful pairing. A changed certificate fails before PIN entry. For another host set `P2P_VIEWER_DIR` to a separate private directory outside the repository and verify the fingerprint again.

```sh
cargo test --locked -p protocol -p core-net --all-targets
cargo test --locked -p core-net --test loopback udp_loopback -- --ignored --nocapture
```

The default integration test carries real Quinn/TLS messages over an in-memory datagram link. The second command exercises OS UDP loopback. Only a two-machine run can verify the LAN milestone.

## Paired UDP and QUIC benchmark

Use the updated host and client together. The host banner must include `benchmark v1`. If the existing Windows firewall rule names `host_diag.exe`, stop that process with Ctrl+C before refreshing it from the workspace root.

```powershell
cargo build --locked --release -p core-net --example host_cli
if ($LASTEXITCODE -eq 0) {
    Copy-Item .\target\release\examples\host_cli.exe .\target\release\examples\host_diag.exe -Force -ErrorAction Stop
    .\target\release\examples\host_diag.exe
}
```

On macOS, run one of the following. The first command discovers the host and runs the complete matrix. The second reproduces the original 54-byte test with both transports. The third is a short connectivity check.

```sh
cargo run --locked --release -p core-net --example client_cli -- benchmark
cargo run --locked --release -p core-net --example client_cli -- benchmark auto 1000 54 10
cargo run --locked --release -p core-net --example client_cli -- benchmark auto 20 64 0
```

Arguments after `benchmark` are target (auto or IPv4:port), samples per transport (1–100000), comma-separated sizes (36 through negotiated maximum), and comma-separated post-response gaps in ms (0–1000). One PIN covers the full run. The default combines 64, 512 and 1100 bytes with 0, 1, 5, 10 and 16 ms. Each of the 30 rows has 10 warm-ups and 200 measured probes. There is one outstanding probe at a time. Zero requests the next send immediately. Scheduler delays can extend the requested gap.

The client writes `summary.json` after each pair and `samples.csv` after each row under `~/.p2p-viewer/benchmarks/<unix-ms>/` or the configured profile. If a whole row has no replies, the pair is recorded with null metrics and the run stops. Share only the two report files.

- RTT uses the local monotonic clock. Lost or late means no matching response within 250 ms. Percentiles use received probes. Jitter is the mean absolute difference between consecutive RTTs in send order, skipping gaps caused by loss.
- Host time covers validation and preparing the reply, from the UDP handler or decrypted QUIC handler to immediately before enqueueing the response. It excludes socket queues, encryption and OS scheduling before dispatch.
- The mean difference is QUIC minus raw UDP for equal application bytes, alternating the first transport per pair. It includes scheduling, transport framing and network variation. It cannot isolate the CPU cost of QUIC. The raw probes carry synthetic padding only.
- For a fair comparison use the same devices and network, repeat the run and compare loss, p95 and p99 alongside the mean. The 2 ms goal applies to QUIC. Loopback cannot establish the LAN goal.

## Phase 1.1 streaming stress test

Use the same checkout on both machines. Restart the release host and confirm its banner includes **stress ST01**. If you use the existing Windows rule for host_diag.exe, follow the copy step above. The service, identity, pairing and UDP port stay the same. The host can also serve the original ping and paired UDP benchmark commands.

On the Mac, choose one of these commands from the workspace root.

```sh
# 3 seconds idle, then 50 Mbps at 60 FPS for 10 seconds
cargo run --release --locked -p core-net --example client_cli -- stress

# All 12 combinations, 10 seconds per case, one pairing
cargo run --release --locked -p core-net --example client_cli -- stress auto all

# A single 30-second case using direct IPv4
cargo run --release --locked -p core-net --example client_cli -- stress 192.168.88.102:45321 50 60 30
```

Arguments after `stress` are target (auto or IPv4:port), Mbps (10, 25, 50 or 100), FPS (30, 60 or 120) and duration (1–60 seconds). With `all`, only duration follows. Both modes begin with an unloaded 3-second input baseline. The full default matrix takes about 2 minutes and transfers about 694 MB of synthetic payload if every frame is sent. Use a trusted LAN and avoid metered networks.

The Windows host generates a burst of QUIC datagrams per synthetic frame. The receiver verifies chunk sizes and contents, reassembles only the latest frame and waits 300 ms for trailing packets. There is no screen capture or OS input injection. During each case, reliable unidirectional streams echo synthetic wheel sequence numbers at a nominal 50 Hz with one outstanding event. A slow reply can cause skipped slots. This measures application input round trips and excludes rendering and physical input devices.

The CLI prints the exact report directory under `~/.p2p-viewer/benchmarks/stress-<unix-ms>/`. Share only **stress.json** and **input.csv**. Reports are updated after every case. The first row is idle.

| Metric | Interpretation |
| --- | --- |
| frame_drop_pct | Target frames missing at final assembly, including host skips and partial frames |
| skipped_late / skipped_backpressure | Host missed the frame deadline or could not admit the burst within its queue budget |
| partial_frames | Host ran out of time while enqueueing a frame |
| incomplete_after_enqueue | Fully enqueued frames missing at the receiver. Includes transport loss, late arrival and superseded frames |
| received_mbps / useful_mbps | Valid chunk payload vs payload of complete frames, divided by scheduled duration |
| assembly_p95_ms | First received chunk through last chunk for complete frames on the client |
| input_p95_delta_ms | Change in reliable input p95 versus the idle baseline in the same session |
| input_timeouts / input_missed_slots | No reply within 250 ms vs unsent slots. Percentiles include timely replies only |
| peak_queue_bytes | Largest observed Quinn send queue occupancy sampled at burst boundaries |
| cpu_pct_one_core / process_peak_rss_mib | Process CPU relative to one logical core and lifetime peak resident memory in MiB. Peak memory can carry over between cases |

Compare complete FPS and input tails together. Large bursts may deliver full throughput while delaying control. Reliable input RTT is a different measurement from the Phase 1 datagram RTT target. Repeat on the physical machines before selecting a bitrate.

## Phase 1.2 A/B benchmark

Build the two release examples from the same source. Stop the previous host with Ctrl+C, then launch the updated Windows host using the existing firewall path.

```powershell
cargo build --release --locked -p core-net --example host_cli
if ($LASTEXITCODE -eq 0) {
    Copy-Item .\target\release\examples\host_cli.exe .\target\release\examples\host_diag.exe -Force -ErrorAction Stop
    .\target\release\examples\host_diag.exe
}
```

Check for **optimize OP12** in the banner. Choose a Mac command from the workspace root. Replace the example IP with the Windows address or use `auto` for mDNS.

```sh
# Full matrix, 50 Mbps at 60 FPS
cargo run --release --locked -p core-net --example client_cli -- optimize 192.168.88.102:45321

# Short connectivity check, two seconds per case and 125 Hz mouse
cargo run --release --locked -p core-net --example client_cli -- optimize 192.168.88.102:45321 2 125 50

# Comparison at 25 Mbps
cargo run --release --locked -p core-net --example client_cli -- optimize 192.168.88.102:45321 5 all 25
```

Arguments after `optimize` are target, seconds per case (1–30, default 5), mouse Hz (125/500/1000 or all), and Mbps (10/25/50/100, default 50). Each rate includes one unloaded shared case and five pairs of loaded cases. Each pair changes only the input connection and alternates test order between pairs. Both connections stay open throughout the run. Only one PIN and one host UDP port are used. The default run takes about three minutes and attempts 937.5 MB of synthetic payload before protocol overhead.

The shared burst case at each rate is the reference. Compare OP12 runs with the same rate and bitrate. ST01 uses a different input model and remains available through `stress`. The client sends independent synthetic keyboard and mouse events without waiting for replies. Neither endpoint injects OS events. The keyboard uses 50 reliable streams per second in each direction. Mouse movement uses QUIC datagrams. The sender records actual dispatch lag and skips expired slots.

| Strategy | Packet scheduling |
| --- | --- |
| Burst | Original ST01 video scheduling |
| Group32, Group16, Group8 | Spread groups of at most 32, 16 or 8 packets over 40% of the remaining frame time |
| Adaptive | At frame admission choose 32 packets over 25% when the queue is empty, 16 over 40% with some backlog, or 8 over 55% above half a frame of backlog |

Scheduling uses absolute targets. Timer resolution can merge adjacent groups. Adaptive changes pacing only. The requested bitrate and FPS remain fixed for a fair comparison.

### Reading OP12 results

The client writes `events.csv` and `optimize.json` to the printed `~/.p2p-viewer/benchmarks/optimize-<timestamp>/` directory. Send only these two files. JSON is checkpointed after each case and contains the final selection after all cases finish.

- Each event in the CSV has one status. **skipped** means the client missed its send slot, **missing** means no matching response before the end of the 300 ms drain, **late** means RTT at least 250 ms and **ok** is a timely reply. A missing reply does not establish where loss occurred. RTT percentiles include all observed replies. Schedule lag is measured separately.
- A loaded case qualifies with at least 59.4 complete FPS, 95% useful payload, assembly p95 below 10 ms and no corrupt chunks. Both input channels must have p95 below 10 ms, p99 below 20 ms, no missing or late responses and less than 1% skipped slots.
- At each polling rate, minimize the higher of mouse and keyboard p95 among qualifying cases. Break ties with assembly p95. A null selection means none passed. A positive improvement is a reduction versus the same-rate shared burst. No production settings are changed.
- Repeat promising configurations on physical machines. Short runs and sequential Wi-Fi tests can fluctuate. These diagnostics exclude capture, encoding, decoding and display.
