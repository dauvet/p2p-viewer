# p2p-viewer — Binary Protocol & Framing

## 1. QUIC Datagram Header (12 bytes, Big-Endian)
| Offset | Size | Field | Description |
| :--- | :--- | :--- | :--- |
| 0 | 1 | `packet_type` | `0x01` Video, `0x02` Audio, `0x03` MouseMove, `0x04` Ping/Pong |
| 1 | 4 | `frame_id` | Monotonically increasing frame/packet ID |
| 5 | 2 | `chunk_idx` | 0-based index of this chunk |
| 7 | 2 | `total_chunks` | Total chunks in this frame |
| 9 | 1 | `flags` | Bit 0: Keyframe (IDR), Bit 1: H.265 (0=H.264) |
| 10 | 2 | `reserved` | Reserved (0x0000) |

## 2. MTU Budget
- Max QUIC Datagram payload target: **1200 bytes** (safe across Ethernet & Wi-Fi without IP fragmentation).
- Max video payload per datagram: `1200 - 12 = 1188 bytes`.

## 3. Reliable Streams
- **Uni-Stream (Client -> Host):** `InputEvent` (KeyDown, KeyUp with Hardware ScanCode; MouseButtonDown/Up; MouseWheel).
- **Bi-Stream (Control):** Handshake `Capabilities`, PIN Pairing, `RequestIDR`, Monitor Switch, Clipboard Sync.

## 4. Phase 1 wire format (version 1)

All integers are big-endian. The maximum application datagram is the smaller of 1200 bytes and the two advertised Quinn limits. Subtract the 12-byte header before splitting a video frame. A receiver accepts at most 8192 nonempty chunks per frame. Frame identifiers advance modulo 2^32. A newer frame replaces an incomplete one. A gap or incomplete predecessor triggers RequestIDR.

Ping and pong use type 0x04, chunk 0 of 1, zero flags and reserved bytes. The host echoes the entire probe unchanged. The client matches the complete payload and sequence ID against its one outstanding probe.

The client opens the first bidirectional stream. Both peers exchange capabilities before pairing. Each row below has a fixed length including its opcode.

| Direction | Bytes | Encoding |
| --- | ---: | --- |
| Client then host | 4 | 0x01, version u8, maximum datagram u16 |
| Client to host | 7 | 0x02, six ASCII digits, FIN |
| Host to client | 2 | 0x03, result u8 (0 rejected, 1 accepted), FIN |

For explicit win-host LAN tests restricted by P2P_VIEWER_TEST_PEER, the client shortcut 1 encodes as the six ASCII digits 000001. The host never falls back to a fixed PIN during normal pairing.

Each later control message occupies a fresh bidirectional stream terminated by FIN. Opcodes are 0x04 for RequestIDR, 0x05 plus monitor u16, 0x06 plus text bytes and 0x07 plus image bytes. Clipboard payloads must be smaller than 10,000,000 bytes.

Each reliable input event occupies one unidirectional stream terminated by FIN. Opcodes 1 and 2 carry a u16 scan code for key down and up. Opcodes 3 and 4 carry a u8 button for down and up. Opcode 5 carries a signed i32 wheel delta. Process streams in opening order.

## 5. Optional paired diagnostics (BM01)

After successful PIN pairing the client opens a new bidirectional stream. It sends ASCII `BM01`, its raw UDP source port as a big-endian u16 and FIN. The host returns 16 random bytes and FIN. The host accepts raw probes only for this session, its peer IPv4 address, the declared port and matching token. The token is visible on raw probes. It confers no application privileges. Disconnecting revokes the registration.

Both paths use 36 to the negotiated maximum application bytes. QUIC uses the normal PingPong header. Raw UDP uses 00 50 56 31, a big-endian u32 sequence and four zero bytes on the same host port. Bytes 12–27 carry the session token. Bytes 28–35 start at zero and return the host handler duration in nanoseconds as a nonzero big-endian u64. Remaining bytes are zero padding. Only BM01 changes the echo semantics. Legacy probes are echoed unchanged.

## 6. Streaming stress diagnostics (ST01)

After PIN pairing the client opens one bidirectional stream per case and sends eight bytes followed by FIN. The first four are ASCII ST01. Each subsequent field uses one byte in this order.

| Field | Range |
| --- | --- |
| Case ID | 1–127, unique across the run |
| Mbps | 0 for idle, otherwise 10, 25, 50 or 100 |
| FPS | 30, 60 or 120 |
| Seconds | 1–60 |

The host writes ST01 as an acknowledgement and starts the case. It sends only synthetic bytes using the standard video datagram header. The frame ID is the case ID in the high byte and the zero-based frame index in the low 24 bits. Flags are zero. Payload bytes equal the case ID. The per-frame byte count is the difference between cumulative integer byte budgets at adjacent frame boundaries. The sender skips expired frame slots and declines a frame if free queue capacity is insufficient or the observed backlog exceeds one frame.

Input probes use the existing reliable wheel encoding with case ID in the high byte of the signed delta and sequence number in the low 24 bits. The diagnostic host echoes them on fresh unidirectional streams without acting on them. No synthetic frame depends on earlier frames. Gap events are counted without requesting an encoder refresh.

At the end of the case the host appends bounded JSON sender counters and process metrics to the same control stream, then FIN. Frame payloads stay binary. A 300 ms drain allows outstanding input and trailing datagrams to finish. The next case uses a new ID to isolate late arrivals.

## 7. OP12 comparison mode

LK12 is available only after primary PIN pairing. The client sends ASCII LK12 and FIN on a new bidirectional stream and waits for LK12 and FIN. The host reserves one secondary connection from the same IP for up to eight seconds on its existing endpoint. The client checks that both peer certificates have identical SHA-256 fingerprints. Both sides derive 32 context bytes from the secondary TLS exporter with label `EXPORTER-p2pv-side` and empty context. The primary TLS exporter with label `EXPORTER-p2pv-bind` and that context produces a 32-byte proof. The client sends the proof and FIN on the secondary connection. The host replies LK12 and FIN only on a match. The secondary connection is scoped to its paired primary.

Each case uses a fresh primary bidirectional stream. Request bytes are ASCII OP12, case ID, Mbps, seconds, pacing index and dual flag (five u8 fields), then FIN. The host replies OP12, followed at completion by ST01 sender metrics and FIN. Pacing indices 0–4 are burst, 32, 16, 8 and adaptive. FPS is fixed at 60. Video always uses the primary connection. Input uses primary when the flag is 0 and secondary when it is 1.

A mouse request is a 20-byte MouseMove datagram with two signed big-endian i32 deltas. The frame ID carries the probe ID. A keyboard request is a reliable uni-stream with a big-endian u32 probe ID and the existing 3-byte key event, followed by FIN. Replies echo the same bytes on the corresponding transport. Each channel uses a separate sequence with the case ID in the top byte. Duplicate and unrelated replies are ignored. Probes are only echoed and never delivered to an OS input API.

## 8. Paired desktop video

For H.264 at 60 FPS, serve and test-stream pace IDR chunks in groups of 32 across a 6 ms window. A paired client may request one LK12 input connection using the binding from section 7. This is optional for video-only peers. The secondary handles synthetic wheel echoes only. RequestIDR remains on the primary before and after binding. No OS input is injected.

The dedicated win-host sends video only after the standard successful pairing. No diagnostic opcode is required. Each ID identifies one encoded Annex B access unit. The first ID is zero. Sender drops consume an ID. IDR frames carry codec headers. Bit 0 marks H.264 NAL type 5 or HEVC type 19 or 20. Bit 1 selects HEVC. Receivers request refresh using control opcode 0x04. On a gap, the native viewer reuses an incoming IDR. If that IDR remains incomplete when a delta frame arrives or the decoder rejects it, the viewer requests a refresh. This mode has no audio, input injection or clipboard handling.

## 9. Paired real video diagnostics (RV21)

After PIN acceptance the live client opens a bidirectional stream and writes RV21. The host replies with RV21, seconds per codec (big-endian u16, 1 to 3600) and a u8 pattern flag (0 desktop, 1 synthetic). Each encoder is initialized before its start byte (0 AVC then 1 HEVC). The frame ID high bit identifies the case, and the low 31 bits count encoded frames from zero. Normal Annex B and RequestIDR framing applies.

The client sends wheel probes at 20 ms intervals with the same high bit and a separate sequence. The host echoes the events on reliable uni-streams without injecting them. The client skips missed ticks, counts unanswered probes after 250 ms as timeouts and excludes them from RTT percentiles. A probe after complete frame 30 requests an extra IDR if no gap recovery is active.

After each case the host sends a big-endian u32 byte count followed by up to 4096 bytes of JSON sender metrics on the original stream. The client drains datagrams for 300 ms and writes 0x01 after persisting the case. After both cases the client finishes its write side. The host sends 0x02 and FIN. Datagrams from a different case are ignored. Neither side records video.

## 10. Paired H.264 tuning trials (RV22)

The tune, verify and isolate suites use RV22. After PIN pairing the client opens the RV21-style stream with RV22 as both signatures. Duration is seconds per loaded trial. On a second stream the client performs the LK12 handshake described above. Both connections stay paired for the entire comparison. Only synthetic wheel probes and echoes in dual cases use the secondary connection.

The host sends a zero-based trial byte in this order: baseline, paced, gop, priority, rate, dual, combined, combined-dual. The client measures idle echoes for 3 seconds on the selected connection, drains replies for 300 ms and sends byte 3. The host initializes AMF and sends byte 0 (AVC). Loaded traffic follows RV21. Frame IDs and wheel IDs reserve the high byte for the trial number. Idle wheel IDs also set bit 31. Low 24 bits count frames or probes independently. Ignore previous trial IDs. The host sends the RV21 summary, the client drains and replies with byte 1 after writing reports. The final byte 2 and FIN close the suite as in RV21. No input is injected.

The client records nearest-rank RTT p95 and p99 for timely replies, counts timeouts separately and subtracts each idle p95 from the loaded p95. This delta is a comparison statistic, not per-probe latency. Experiment selection is local to the host command and does not change the defaults for RV21 or normal streaming.

### RV22 focused verification

In the RV22 response flags byte, bit 0 indicates a synthetic pattern. Bits 1 and 2 select full (00), verify (01) or isolate (10). Reject other values. The full suite retains flags 0 and 1. With flags 2 or 3 use trial IDs 0, 1 and 5 in order, keeping their original high-byte tags for video and probes. The client command remains tune. Older clients reject the new flags. RV21 is unchanged.

### RV22 isolation suite

Flags 4 and 5 select IDs 5 (dual) then 8 (paced-dual). Both use LK12 for input. Before ID 5, the no-video interval equals the negotiated trial duration. Before ID 8 it is 3 seconds. The ready timeout includes this interval. Both video trials use the negotiated duration. ID 8 adds only the 32-datagram IDR pacing schedule to ID 5. Existing suite flags and wire IDs are unchanged.

## 11. Focused desktop control (RC04)

The control and agent commands offer RC04 on the paired primary video connection. Only agent mode with a fixed test PIN requires additional local confirmation. The host sends ASCII RC04 and FIN on a uni-stream after opening capture. No offer means view-only. LK12 diagnostics remain independent and never feed OS input.

Client sequence numbers start at 1 and increase across both transports. All integers use network byte order. Absolute moves use a single MouseMove datagram with sequence as frame ID and two u16 coordinates from top left (0,0) to bottom right (65535,65535) inside the video. Discard moves while inactive and stale moves at or below the latest accepted sequence.

Each reliable action occupies one client uni-stream in opening order, terminated by FIN. Prefix the event with the u32 sequence. Opcodes 1/2 carry a set-1 scan code (E0 prefix in high byte for extended keys). Opcodes 3/4 carry button 1/2/3 (left/right/middle) followed by absolute x and y so a lost move cannot misplace a click. Opcode 5 carries vertical wheel i32. Opcode 7 activates or renews control every 400 ms. Opcode 6 releases held input and disables control. Both have no payload. After two seconds without renewal during control the host closes the session and attempts to release held keys and buttons.

On focus loss the Mac drops unsent actions and enqueues a reliable Release before any subsequent lease. During active control only, three seconds without progress in incoming QUIC acknowledgements ends the viewer session. This covers a silent network failure on a static desktop. The host still expires its own lease independently after two seconds. A Windows console or service revocation can close the paired connection with application error code 4 and a generic local-action message.

### Input feedback (IE01)

After RC04 and RM01, the host may open a third unidirectional stream prefixed with ASCII IE01. Each following byte is a complete status snapshot. Bits 0 through 3 indicate outstanding Windows refusals for movement, buttons, keyboard and wheel. Bit 4 means display recovery paused input. Bit 5 means a held release is pending. Bits 6 and 7 must be zero. The initial snapshot is followed by changes. Losing this optional stream does not stop input. No key values, positions or application names are included.

The viewer may replace consecutive unsent positions of the same kind with their latest value before sequence assignment. No coalescing across reliable actions. The final eight queue slots are reserved for reliable records. A full reliable queue disables input and the host lease protects against stuck keys.

### Relative pointer extension (RM01)

A capable host sends a second uni-stream containing RM01 and FIN after RC04. The client uses relative mode only after seeing this offer. Absolute mode still works with RC04 alone. Switching modes requires releasing control first.

Relative movement uses MouseMove with a five-byte payload. Two big-endian wrapping u16 counters (right and down) are followed by marker byte 1. Reliable opcode 8 carries the two counters to start or renew the relative lease. Opcodes 9 and 10 carry button down and up with the same layout as 3 and 4 but with counters instead of coordinates. The host starts from the first lease, applies signed differences modulo 65536 for newer sequences, and applies a button after any missing motion. A newer lease also repairs a lost final movement. Assume fewer than 32768 counts per axis between accepted samples. Windows pointer acceleration may affect the resulting cursor distance.

### Remote desktop pointer (CU01)

A paired control host opens one dedicated bidirectional QUIC stream and sends CU01. After RM01 the viewer echoes CU01 and finishes its sending half. Older viewers need not reply. The host waits for this acknowledgement before sending any cursor records. Capture publishes only the latest state without waiting for the stream. Cursor traffic is independent of the video datagram reader and reliable input streams.

Each record has a 25-byte header in network byte order. Byte 0 is 0 for hidden, 1 for reuse, 2 for BGRA color and 3 for masked BGRA. The remaining fields are signed i32 x and y of the bitmap origin relative to the captured output, u32 output width and height and u32 bitmap width and height. Hidden records ignore the other fields. Reuse and hidden records carry no pixels and retain the last transmitted shape. Types 2 and 3 carry width × height × 4 tightly packed bytes, at most 512 × 512 pixels. Masked alpha 0 replaces RGB, 255 XORs RGB. Monochrome AND and XOR planes are converted to masked BGRA before transmission.

Only the relative control lease enables the overlay. A hidden DXGI pointer may already be part of the video. The receiver clips to the video viewport, suppresses mismatched resolutions and clears cached display state on release. Cursor-only redraws do not contribute to video FPS or latency samples.
