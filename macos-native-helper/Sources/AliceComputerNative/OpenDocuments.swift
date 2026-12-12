import AppKit
import os

/// The broker authorizes and stages files. The window only establishes the
/// recipient's identity. Launch Services opens the copies in the application.
struct OpenDocuments: Decodable, Sendable {
    let pid: pid_t
    let window_id: CGWindowID
    let foreground_pid: pid_t
    let files: [String]

    enum Status: String {
        case dispatched, unavailable, denied, unknown
    }

    private static func isStagedFile(_ path: String) -> Bool {
        guard path.hasPrefix("/"), !path.utf8.contains(0),
              !path.split(separator: "/").contains("..") else { return false }
        var info = stat()
        return lstat(path, &info) == 0 && (info.st_mode & S_IFMT) == S_IFREG
            && info.st_nlink == 1 && info.st_uid == geteuid()
    }

    private func stillOwned(by application: NSRunningApplication) -> Bool {
        guard !application.isTerminated, application.processIdentifier == pid,
              NSRunningApplication(processIdentifier: pid) == application,
              let rows = CGWindowListCopyWindowInfo(.optionIncludingWindow, window_id)
                as? [[String: Any]], rows.count == 1, let row = rows.first else {
            return false
        }
        return row[kCGWindowNumber as String] as? CGWindowID == window_id
            && row[kCGWindowOwnerPID as String] as? pid_t == pid
            && row[kCGWindowLayer as String] as? Int == 0
            && row[kCGWindowIsOnscreen as String] as? Bool == true
    }

    @MainActor
    func deliver() async -> Status {
        guard pid > 0, pid != getpid(), window_id != kCGNullWindowID,
              (1...32).contains(files.count), files.allSatisfy(Self.isStagedFile) else {
            return .denied
        }
        let workspace = NSWorkspace.shared
        let switched = OSAllocatedUnfairLock(initialState: false)
        let observer = workspace.notificationCenter.addObserver(
            forName: NSWorkspace.didActivateApplicationNotification, object: nil, queue: nil
        ) { _ in switched.withLock { $0 = true } }
        defer { workspace.notificationCenter.removeObserver(observer) }
        guard let foreground = workspace.frontmostApplication,
              foreground.processIdentifier == foreground_pid,
              let recipient = NSRunningApplication(processIdentifier: pid),
              recipient != foreground, recipient.isFinishedLaunching, stillOwned(by: recipient) else {
            return .unavailable
        }

        // Launch Services addresses an app by URL. Refuse a second instance
        // rather than allowing the system to choose one for the caller.
        // Even with activation disabled, a document handler can bring itself
        // forward. The desktop file root alone must never enable opening.
        guard let grant = ProcessInfo.processInfo.environment["ALICE_COMPUTER_DESKTOP_OPEN_APP"],
              grant.hasPrefix("/"), let appURL = recipient.bundleURL, appURL.pathExtension == "app",
              appURL.resolvingSymlinksInPath() == URL(fileURLWithPath: grant, isDirectory: true).resolvingSymlinksInPath(),
              let bundleID = recipient.bundleIdentifier,
              let bundle = Bundle(url: appURL), bundle.bundleIdentifier == bundleID,
              let executable = bundle.executableURL, let liveExecutable = recipient.executableURL,
              executable.resolvingSymlinksInPath() == liveExecutable.resolvingSymlinksInPath()
        else { return .unavailable }
        func uniqueRecipient() -> Bool {
            let candidates = workspace.runningApplications.filter {
                $0.bundleIdentifier == bundleID || $0.bundleURL == appURL
            }
            return candidates.count == 1 && candidates.first == recipient
        }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = false
        configuration.promptsUserIfNeeded = false
        configuration.addsToRecentItems = false
        configuration.allowsRunningApplicationSubstitution = false
        configuration.createsNewApplicationInstance = false
        let urls = files.map { URL(fileURLWithPath: $0, isDirectory: false) }
        guard uniqueRecipient(), stillOwned(by: recipient), workspace.frontmostApplication == foreground,
              !switched.withLock({ $0 }) else { return .unavailable }
        do {
            let actual = try await workspace.open(urls, withApplicationAt: appURL, configuration: configuration)
            guard actual == recipient, actual.processIdentifier == pid, uniqueRecipient(),
                  !switched.withLock({ $0 }), workspace.frontmostApplication == foreground,
                  stillOwned(by: recipient) else { return .unknown }
            return .dispatched
        } catch {
            return .unknown
        }
    }
}
