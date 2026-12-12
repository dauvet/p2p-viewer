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
