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
