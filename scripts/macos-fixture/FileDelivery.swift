// An inactive app with independent document-open and view-drop callbacks.
import AppKit
import AliceFileDrop

final class DropZone: NSView {
    var report: ((String, [URL]) -> Void)?
    var sequence = [String]()

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        sequence = ["enter"]
        return .copy
    }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        sequence.append("over")
        return .copy
    }
    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool {
        sequence.append("prepare")
        return sender.draggingDestinationWindow === window && sender.draggingSourceOperationMask == .copy
    }
    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard sequence == ["enter", "over", "prepare"],
              bounds.contains(convert(sender.draggingLocation, from: nil)),
              let urls = sender.draggingPasteboard.readObjects(forClasses: [NSURL.self],
                  options: [.urlReadingFileURLsOnly: true]) as? [URL] else { return false }
        sequence.append("perform")
        report?("drop", urls)
        return urls.first?.lastPathComponent != "refuse.txt"
    }
    override func concludeDragOperation(_ sender: NSDraggingInfo?) {
        if sequence == ["enter", "over", "prepare", "perform"] { report?("conclude", []) }
    }
}

final class FileFixture: NSObject, NSApplicationDelegate {
    var window: NSWindow!
    var receiver: FileDropReceiver?
    let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
    let mouse = NSEvent.mouseLocation
    let board = NSPasteboard.general.changeCount
    var unsafe = false
    var seen = [URL]()
    var opens = 0
    var drops = 0
    var conclusions = 0

    func applicationDidBecomeActive(_ notification: Notification) { unsafe = true }

    func report(_ result: String) {
        let sameApp = front != nil && NSWorkspace.shared.frontmostApplication?.processIdentifier == front
        let samePointer = NSEvent.mouseLocation == mouse
        let sameBoard = NSPasteboard.general.changeCount == board
        var changed = [String]()
        if unsafe || NSApp.isActive { changed.append("activated") }
        if !sameApp {
            let frontApp = NSWorkspace.shared.frontmostApplication
            if frontApp == nil { changed.append("no-foreground") }
            else if frontApp == NSRunningApplication.current { changed.append("recipient-front") }
            else if frontApp?.bundleIdentifier == "com.alice.computer.native" { changed.append("helper-front") }
            else { changed.append("foreground") }
        }
        if !samePointer { changed.append("pointer") }
        if !sameBoard { changed.append("clipboard") }
        print(result, changed.isEmpty ? "safe" : changed.joined(separator: ","))
        fflush(stdout)
    }

    func receive(_ kind: String, _ urls: [URL]) {
        if kind == "conclude" { conclusions += 1; return }
        if kind == "open" { opens += 1 } else { drops += 1 }
        seen += urls
        let expected = ["原稿.txt", "second.txt"]
        let token = CommandLine.arguments[3]
        if urls.map(\.lastPathComponent) == ["refuse.txt"] {
            report("refuse")
            return
        }
        guard urls.map(\.lastPathComponent) == expected,
              urls.allSatisfy({ $0.path.contains("/alice-transfer-") }),
              urls.enumerated().allSatisfy({ index, url in
                  (try? String(contentsOf: url, encoding: .utf8)) == token + String(index)
              }) else {
            report("wrong-content")
            return
        }
        report(kind)
    }

    func application(_ sender: NSApplication, open urls: [URL]) { receive("open", urls) }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let screen = NSScreen.main!.visibleFrame
        let rect = NSRect(x: screen.midX - 180, y: screen.midY - 120, width: 360, height: 240)
        window = NSWindow(contentRect: rect, styleMask: [.titled], backing: .buffered, defer: false)
        window.title = "Alice File Fixture"
        let zone = DropZone(frame: NSRect(x: 60, y: 40, width: 240, height: 160))
        zone.registerForDraggedTypes([.fileURL])
        zone.report = { [weak self] kind, urls in self?.receive(kind, urls) }
        window.contentView!.addSubview(zone)
        window.orderBack(nil)
        window.display()
        if CommandLine.arguments[1] != "-" {
            do {
                receiver = try FileDropReceiver(view: zone, socketPath: CommandLine.arguments[1],
                    trustedExecutable: URL(fileURLWithPath: CommandLine.arguments[2]))
            } catch { report("registration-failed"); NSApp.terminate(nil); return }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { self.report("ready") }
        DispatchQueue.global().async {
            while let command = readLine() {
                DispatchQueue.main.async {
                    switch command {
                    case "binding":
                        let size = self.window.frame.size
                        self.report("\(self.window.windowNumber) \(self.front ?? 0) \(size.width) \(size.height)")
                    case "pause":
                        self.report("paused")
                        Thread.sleep(forTimeInterval: 2.5)
                    case "counts": self.report("\(self.opens) \(self.drops) \(self.conclusions)")
                    case "released":
                        self.report(self.seen.allSatisfy { !FileManager.default.fileExists(atPath: $0.path) }
                            ? "released" : "retained")
                    case "stop": self.receiver?.stop(); self.report("stopped")
                    default: NSApp.terminate(nil)
                    }
                }
            }
            DispatchQueue.main.async { NSApp.terminate(nil) }
        }
    }
}

guard CommandLine.arguments.count == 4 else { exit(1) }
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let fixture = FileFixture()
app.delegate = fixture
app.run()
