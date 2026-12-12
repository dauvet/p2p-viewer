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

**Verification pending** — use the [Phase 1 LAN test](../crates/core-net/README.md) on physical machines. Simulated QUIC tests do not establish LAN RTT or multicast reachability.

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
