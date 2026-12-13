import AppKit

// Resolve by bundle ID and executable, never by a substring of a process name.
let bundleID = CommandLine.arguments[1]
let running = NSRunningApplication.runningApplications(withBundleIdentifier: bundleID)
    .filter { $0.executableURL?.lastPathComponent == "P2PViewerMac" }

func waitForExit(_ seconds: TimeInterval) -> Bool {
    let end = Date().addingTimeInterval(seconds)
    while running.contains(where: { !$0.isTerminated }) {
        if Date() >= end { return false }
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
    }
    return true
}

if !running.isEmpty {
    print("Stopping P2P Viewer…")
    // Give the viewer time to release held keys and restore the Mac pointer.
    for app in running { app.terminate() }
    if !waitForExit(2) {
        for app in running where !app.isTerminated { app.forceTerminate() }
        if !waitForExit(2) {
            fputs("Unable to stop P2P Viewer. Build cancelled.\n", stderr)
            exit(1)
        }
    }
}
