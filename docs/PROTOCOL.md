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

Each later control message occupies a fresh bidirectional stream terminated by FIN. Opcodes are 0x04 for RequestIDR, 0x05 plus monitor u16, 0x06 plus text bytes and 0x07 plus image bytes. Clipboard payloads must be smaller than 10,000,000 bytes.

Each reliable input event occupies one unidirectional stream terminated by FIN. Opcodes 1 and 2 carry a u16 scan code for key down and up. Opcodes 3 and 4 carry a u8 button for down and up. Opcode 5 carries a signed i32 wheel delta. Process streams in opening order.

## 5. Optional paired diagnostics (BM01)

After successful PIN pairing the client opens a new bidirectional stream. It sends ASCII `BM01`, its raw UDP source port as a big-endian u16 and FIN. The host returns 16 random bytes and FIN. The host accepts raw probes only for this session, its peer IPv4 address, the declared port and matching token. The token is visible on raw probes. It confers no application privileges. Disconnecting revokes the registration.

Both paths use 36 to the negotiated maximum application bytes. QUIC uses the normal PingPong header. Raw UDP uses 00 50 56 31, a big-endian u32 sequence and four zero bytes on the same host port. Bytes 12–27 carry the session token. Bytes 28–35 start at zero and return the host handler duration in nanoseconds as a nonzero big-endian u64. Remaining bytes are zero padding. Only BM01 changes the echo semantics. Legacy probes are echoed unchanged.
