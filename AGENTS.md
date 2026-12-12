# AGENTS.md — p2p-viewer

## Project Identity
`p2p-viewer` is a LAN-first, P2P ultra-low-latency (5–10ms glass-to-glass) remote desktop application: **macOS Client -> Windows Host**.

## Architecture Rules (STRICT)
1. **Hybrid Architecture:**
   - `crates/protocol` & `crates/core-net`: Pure Rust. Handles QUIC (Unreliable Datagrams + Reliable Streams), mDNS (`_p2pviewer._udp.local.`), TLS 1.3 TOFU PIN pairing, and MTU packetization.
   - `crates/core-ffi`: C-ABI only (`cbindgen`). Pass raw byte pointers (`*const u8`, `len`) for zero-copy video/audio transfer to Swift/C++. Never serialize video frames as JSON.
   - `native/win-hwenc`: C++20 static library. Zero-copy `ID3D11Texture2D` (DXGI Desktop Duplication) directly into NVENC / AMF / Intel oneVPL. **Zero B-frames**, Ultra-Low Latency tuning, Intra-Refresh enabled.
   - `native/win-host`: Rust (`windows-rs`). Multi-process architecture: Windows Service (`SYSTEM`) spawns Session Agent to bypass UIPI/UAC/Lock Screen.
   - `apple/P2PViewerMac`: Native Swift 6 + SwiftUI + VideoToolbox + Metal (`CAMetalLayer` via `CVMetalTextureCache`). Input via `CGEventTap` (Hardware ScanCodes + Relative Mouse).

2. **Performance Constraints:**
   - NEVER use TCP for video, audio, or mouse movement (avoids Head-of-Line blocking).
   - NEVER copy video textures from GPU to CPU RAM on either Windows or macOS.
   - Keyboard and Mouse Clicks MUST use QUIC Reliable Uni-Streams (prevent stuck keys).

3. **Workflow Rule:**
   - Always read `docs/SPEC.md` and `docs/PROTOCOL.md` before writing code.
   - Implement strictly **one Phase at a time**. Do not jump ahead until the current Phase's Definition of Done (DoD) is verified.
   - Update the checklist in `docs/SPEC.md` after completing each milestone.
