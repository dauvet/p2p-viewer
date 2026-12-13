import SwiftUI

@main
struct ViewerApp: App {
    var body: some Scene {
        Window("P2P Viewer", id: "viewer") {
            ViewerScreen()
                .frame(minWidth: 820, minHeight: 520)
                .preferredColorScheme(.dark)
        }
        .defaultSize(width: 1120, height: 700)
        .windowResizability(.contentMinSize)
    }
}

private struct Surface: NSViewRepresentable {
    let viewer: PVViewer
    func makeNSView(context: Context) -> PVViewer { viewer }
    func updateNSView(_ nsView: PVViewer, context: Context) {}
}

private struct ControlBanner: View {
    let viewer: PVViewer
    let relative: Bool
    @State private var flags: UInt8 = 0

    private var warning: String? {
        if flags & 16 != 0 { return "Control paused while Windows restores the display" }
        if flags & 32 != 0 { return "Waiting for Windows to release a held key or button" }
        let names = ["pointer movement", "mouse buttons", "keyboard", "scrolling"]
        let denied = names.indices.filter { flags & (1 << $0) != 0 }.map { names[$0] }
        return denied.isEmpty ? nil : "Windows declined " + denied.joined(separator: ", ")
    }

    var body: some View {
        VStack(spacing: 6) {
            Text("\(relative ? "Pointer locked" : "Controlling Windows")  ·  Esc to release")
                .padding(8).background(.black.opacity(0.8), in: Capsule())
            if let warning {
                Label(warning, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.yellow).font(.callout.weight(.medium))
                    .padding(.horizontal, 12).padding(.vertical, 8)
                    .background(.black.opacity(0.9), in: RoundedRectangle(cornerRadius: 10))
            }
            Spacer()
        }.padding().allowsHitTesting(false)
        .task {
            while !Task.isCancelled {
                let next = viewer.inputStatus
                if next != flags { flags = next }
                try? await Task.sleep(for: .milliseconds(150))
            }
        }
    }
}

private struct ViewerScreen: View {
    @AppStorage("endpoint") private var endpoint = ""
    @State private var hosts: [String] = []
    @State private var scanning = false
    @State private var checkedAccessibility = false
    @State private var viewer: PVViewer?
    @State private var playing = false
    @State private var videoReady = false
    @State private var testPIN = false
    @State private var startupHint = ""
    @State private var controlling = false
    @State private var controlError = ""
    @AppStorage("relativeMouse") private var relativeMouse = false
    @AppStorage("windowsKeys") private var windowsKeys = false
    @AppStorage("forwardShortcuts") private var forwardShortcuts = false
    @State private var fingerprint = ""
    @State private var verified = false
    @State private var pin = ""
    @State private var status = ""
    @State private var vsync = true
    @State private var fast = false
    @State private var trial: Task<Void, Never>?
    @State private var report = ""
    @State private var summary = ""
    @State private var hud = true
    @State private var stats = ""
    @FocusState private var pinFocused: Bool

    private let accent = Color(red: 0.28, green: 0.88, blue: 0.78)

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if let viewer {
                Surface(viewer: viewer).id(ObjectIdentifier(viewer))
            }
            if playing && controlling, let viewer {
                ControlBanner(viewer: viewer, relative: relativeMouse)
            } else if playing && !videoReady {
                VStack(spacing: 16) {
                    ProgressView()
                    Text("Paired · Waiting for the first picture").font(.headline)
                    Text(startupHint).multilineTextAlignment(.center)
                        .foregroundStyle(.secondary).frame(maxWidth: 450)
                    Button("Disconnect") { disconnect() }.keyboardShortcut("d")
                }.padding(30).background(.black.opacity(0.9), in: RoundedRectangle(cornerRadius: 18))
            } else if playing {
                VStack {
                    HStack {
                        if hud {
                            Text(stats).font(.system(.caption, design: .monospaced))
                                .monospacedDigit().fixedSize(horizontal: false, vertical: true)
                                .padding(10).background(.black.opacity(0.85), in: RoundedRectangle(cornerRadius: 10))
                        }
                        Spacer()
                        Button {
                            guard let viewer else { return }
                            viewer.relativeMouse = relativeMouse
                            viewer.windowsKeys = windowsKeys
                            viewer.forwardShortcuts = forwardShortcuts
                            controlling = viewer.beginControl { controlling = false }
                            controlError = controlling ? "" : viewer.controlError
                        } label: {
                            Image(systemName: "keyboard")
                        }.disabled(trial != nil).help("Control Windows · Esc to release")
                        Menu {
                            Toggle("Lock pointer (relative)", isOn: $relativeMouse)
                            Picker("Key mapping", selection: $windowsKeys) {
                                Text("Mac (Command = Ctrl)").tag(false)
                                Text("Windows (Command = Win)").tag(true)
                            }
                            Divider()
                            Toggle("Forward Command + Tab, Space, grave", isOn: $forwardShortcuts)
                        } label: {
                            Image(systemName: "slider.horizontal.3")
                        }.fixedSize().disabled(trial != nil).help("Control settings")
                        Button(trial == nil ? "Compare" : "Stop test") {
                            if trial != nil { trial?.cancel() } else { compare() }
                        }.keyboardShortcut("b")
                        Button(fast ? "High" : "Auto") {
                            fast.toggle()
                            viewer?.highRefresh = fast
                        }.disabled(trial != nil).help("Request up to 120 display callbacks per second")
                        Button(vsync ? "VSync on" : "VSync off") {
                            vsync.toggle()
                            viewer?.synchronizedDisplay = vsync
                        }.disabled(trial != nil).help("Toggle display synchronization. Off may cause tearing.").keyboardShortcut("y")
                        Button { hud.toggle() } label: { Image(systemName: "gauge.with.dots.needle.50percent") }
                            .help("Toggle statistics").keyboardShortcut("i")
                        Button { viewer?.window?.toggleFullScreen(nil) } label: {
                            Image(systemName: "arrow.up.left.and.arrow.down.right")
                        }.help("Full screen")
                        Button("Disconnect") { disconnect() }.keyboardShortcut("d")
                    }
                    if !controlError.isEmpty {
                        Text(controlError)
                            .padding(8).background(.black.opacity(0.85))
                    }
                    if !report.isEmpty {
                        Text(report).font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled).padding(10)
                            .background(.black.opacity(0.85), in: RoundedRectangle(cornerRadius: 10))
                    }
                    Spacer()
                }.padding()
            } else {
                LinearGradient(colors: [Color(red: 0.07, green: 0.13, blue: 0.19),
                                        Color(red: 0.035, green: 0.05, blue: 0.08)],
                               startPoint: .topLeading, endPoint: .bottomTrailing).ignoresSafeArea()
                VStack(alignment: .leading, spacing: 20) {
                    Label("P2P Viewer", systemImage: "display.2")
                        .font(.system(size: 27, weight: .semibold)).foregroundStyle(accent)
                    if viewer == nil { browser } else { pairing }
                    if !summary.isEmpty || !report.isEmpty {
                        ScrollView {
                            Text([summary, report].filter { !$0.isEmpty }.joined(separator: "\n"))
                                .font(.system(.caption, design: .monospaced))
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .frame(height: report.isEmpty ? 42 : 112)
                    }
                    if !status.isEmpty {
                        Text(status).foregroundStyle(status == "Stream ended" ? Color.secondary : Color.orange)
                            .textSelection(.enabled)
                    }
                }
                .padding(30).frame(width: 530, alignment: .leading)
                .background(.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 22))
                .overlay(RoundedRectangle(cornerRadius: 22).stroke(.white.opacity(0.1)))
            }
        }
        .tint(accent)
        .onAppear {
            if !checkedAccessibility && CommandLine.arguments.contains("--request-accessibility") {
                checkedAccessibility = true
                if !PVViewer.requestAccessibility(),
                   let settings = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
                    NSWorkspace.shared.open(settings)
                }
            }
            if viewer == nil { scan() }
        }
        .onDisappear { disconnect() }
        .task(id: playing) {
            guard playing, let surface = viewer else { return }
            var readyTicks = 0
            var ticks = 0
            while !Task.isCancelled && playing && viewer === surface {
                if surface.hasPresentedFrame {
                    videoReady = true
                    return
                }
                if surface.controlReady {
                    readyTicks += 1
                    if [10, 30, 60].contains(readyTicks) { surface.refreshVideo() }
                    startupHint = readyTicks < 10
                        ? "Windows control is ready. Starting video…"
                        : "Windows control is ready. Move a window on the Windows desktop to generate a fresh frame."
                } else if testPIN {
                    startupHint = "Check the Windows host console. If it asks for approval, verify the Mac address and type allow within 60 seconds, then press Enter."
                } else if ticks == 30 {
                    startupHint = "Check the Windows host console for capture errors and move a window on the shared desktop."
                }
                ticks += 1
                do { try await Task.sleep(for: .milliseconds(100)) } catch { return }
            }
        }
    }

    @ViewBuilder private var browser: some View {
        HStack {
            Text("Nearby Windows hosts").font(.headline)
            Spacer()
            if scanning { ProgressView().controlSize(.small) }
            Button("Refresh", systemImage: "arrow.clockwise", action: scan).disabled(scanning)
        }
        if hosts.isEmpty {
            Text(scanning ? "Searching the local network…" : "No hosts found. Enter the Windows IPv4 address below.")
                .foregroundStyle(.secondary)
        } else {
            ScrollView {
                ForEach(hosts, id: \.self) { entry in
                    let parts = entry.components(separatedBy: "\t")
                    Button { connect(parts.last ?? "") } label: {
                        HStack {
                            Image(systemName: "desktopcomputer").foregroundStyle(accent)
                            Text(String(parts[0].prefix(while: { $0 != "." })))
                            Spacer()
                            Text(parts.last ?? "").monospacedDigit().foregroundStyle(.secondary)
                            Image(systemName: "chevron.right")
                        }.padding(12).background(.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 9))
                    }.buttonStyle(.plain)
                }
            }.frame(height: min(144, CGFloat(hosts.count) * 48))
        }
        Divider()
        Text("Direct connection").font(.headline)
        HStack {
            TextField("IPv4 or IPv4:45321", text: $endpoint)
                .textFieldStyle(.roundedBorder).onSubmit { connect(endpoint) }
            Button("Connect") { connect(endpoint) }.buttonStyle(.borderedProminent)
                .disabled(endpoint.isEmpty)
        }.controlSize(.large)
        Label("View only   ·   QUIC   ·   TLS 1.3", systemImage: "lock.shield")
            .font(.caption).foregroundStyle(.secondary)
    }

    @ViewBuilder private var pairing: some View {
        if fingerprint.isEmpty {
            HStack { ProgressView().controlSize(.small); Text("Connecting to \(endpoint)…") }
        } else {
            Text("Pair with \(endpoint)").font(.headline)
            Text("Check the SHA-256 fingerprint on Windows before entering the host PIN.")
            Text(fingerprint).font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
            Toggle("The fingerprints match", isOn: $verified)
            SecureField("6-digit PIN or test PIN 1 · 60 seconds", text: $pin)
                .focused($pinFocused).onSubmit { submit() }
                .textFieldStyle(.roundedBorder).controlSize(.large)
        }
        HStack {
            Button("Cancel") { disconnect() }.keyboardShortcut(.cancelAction)
            Spacer()
            if !fingerprint.isEmpty {
                Button("Start viewing") { submit() }.buttonStyle(.borderedProminent).disabled(!validPIN)
            }
        }
    }

    private var validPIN: Bool {
        verified && (pin == "1" || (pin.utf8.count == 6 && pin.utf8.allSatisfy { (48...57).contains($0) }))
    }

    private func scan() {
        guard !scanning else { return }
        scanning = true
        status = ""
        PVViewer.scan { results, error in
            scanning = false
            hosts = results
            if viewer == nil, let error { status = error }
        }
    }

    private func connect(_ value: String) {
        let address = value.trimmingCharacters(in: .whitespacesAndNewlines)
        guard viewer == nil, !address.isEmpty else { return }
        endpoint = address.contains(":") ? address : address + ":45321"
        status = ""
        report = ""
        summary = ""
        fast = false
        vsync = true
        videoReady = false
        startupHint = "Starting video…"
        stats = "Video connected"
        let surface = PVViewer(frame: .zero)
        viewer = surface
        surface.start(endpoint, challenge: { hash, first in
            fingerprint = hash
            verified = !first
            pinFocused = true
        }, paired: {
            // Select the profile once, on the display hosting this session.
            if let surface = viewer, (surface.window?.screen?.maximumFramesPerSecond ?? 0) >= 120 {
                fast = true
                vsync = false
                surface.synchronizedDisplay = false
                surface.highRefresh = true
            }
            playing = true
        }, stats: { line in
            stats = line
        }, ended: { message in
            disconnect()
            status = message
        })
    }

    private func submit() {
        guard validPIN else { return }
        testPIN = pin == "1" || pin == "000001"
        viewer?.submit(pin == "1" ? "000001" : pin)
        pin = ""
        fingerprint = ""
        verified = false
    }

    private func compare() {
        guard let surface = viewer, playing, trial == nil else { return }
        let original = (vsync, fast)
        trial = Task { @MainActor in
            defer {
                if viewer === surface {
                    (vsync, fast) = original
                    surface.synchronizedDisplay = vsync
                    surface.highRefresh = fast
                    trial = nil
                }
            }
            var rows = "VSync / refresh    Shown       Mac p50 / p95\n"
            for (sync, high) in [(true,false), (false,false), (false,true), (true,true)] {
                guard !Task.isCancelled, viewer === surface else { return }
                vsync = sync
                fast = high
                surface.synchronizedDisplay = sync
                surface.highRefresh = high
                let mode = (sync ? "On  " : "Off ") + (high ? "High" : "Auto")
                report = rows + mode + "   Warming up…"
                do {
                    try await Task.sleep(for: .seconds(2))
                    report = rows + mode + "   Measuring…"
                    surface.beginTrial()
                    // Allow late presentation callbacks to drain after the 12 s window.
                    try await Task.sleep(for: .milliseconds(12300))
                } catch {
                    _ = surface.finishTrial()
                    if viewer === surface { report = rows + "Stopped" }
                    return
                }
                rows += mode + "        " + surface.finishTrial() + "\n"
                report = rows
            }
        }
    }

    private func disconnect() {
        if trial != nil { report += "\nInterrupted" }
        trial?.cancel()
        trial = nil
        if playing, let viewer { summary = viewer.sessionSummary }
        viewer?.stop()
        controlling = false
        controlError = ""
        viewer = nil
        playing = false
        videoReady = false
        testPIN = false
        fingerprint = ""
        verified = false
        pin = ""
    }
}
