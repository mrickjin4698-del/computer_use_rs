// Independent check of both PNG contents and actual AppKit callbacks.
import AppKit

// Decode in memory, without saving screenshots or adding Python dependencies.
if CommandLine.arguments.dropFirst().first == "sample" {
    let data = FileHandle.standardInput.readDataToEndOfFile()
    guard let image = NSBitmapImageRep(data: data),
          let color = image.colorAt(x: image.pixelsWide / 8, y: image.pixelsHigh / 2)?
            .usingColorSpace(.sRGB) else { exit(1) }
    // Compare dominant channels to tolerate different display color spaces.
    if color.greenComponent - max(color.redComponent, color.blueComponent) > 0.3 { print("green") }
    else if color.redComponent - max(color.greenComponent, color.blueComponent) > 0.3 { print("red") }
    else { print("unexpected RGB", color.redComponent, color.greenComponent, color.blueComponent, color.alphaComponent) }
    exit(0)
}

final class WindowFixture: NSObject, NSApplicationDelegate {
    private var windows: [NSWindow] = []
    private var initialApp: pid_t?
    private var initialMouse = NSPoint.zero
    private var active = false
    private var receivedClick = false

    func applicationDidBecomeActive(_ notification: Notification) { active = true }

    func applicationDidFinishLaunching(_ notification: Notification) {
        initialApp = NSWorkspace.shared.frontmostApplication?.processIdentifier
        initialMouse = NSEvent.mouseLocation
        let screen = NSScreen.main!.visibleFrame
        let target = NSRect(x: screen.minX + 75, y: screen.minY + 75, width: 260, height: 140)
        for i in 0...1 {
            let rect = i == 0 ? target : target.insetBy(dx: -32, dy: -32)
            let window = NSWindow(contentRect: rect, styleMask: [.titled], backing: .buffered, defer: false)
            window.title = "Alice window fixture"
            window.backgroundColor = NSColor(srgbRed: i == 0 ? 0 : 1, green: i == 0 ? 1 : 0, blue: 0, alpha: 1)
            let button = NSButton(title: i == 0 ? "Under" : "Cover", target: self, action: #selector(pressed(_:)))
            button.frame = NSRect(x: rect.width / 2 - 55, y: rect.height / 2 - 20, width: 110, height: 40)
            button.tag = i
            window.contentView!.addSubview(button)
            windows.append(window)
            window.orderBack(nil)
            window.display()
        }
        windows[0].order(.below, relativeTo: windows[1].windowNumber)
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] event in
            self?.receivedClick = true
            return event
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { self.report("ready") }
        DispatchQueue.global().async {
            if readLine() == "move" {
                DispatchQueue.main.async {
                    let point = self.windows[0].frame.origin
                    self.windows[0].setFrameOrigin(NSPoint(x: point.x + 12, y: point.y))
                    self.report("moved")
                }
            }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 45) { NSApp.terminate(nil) }
    }

    @objc private func pressed(_ sender: NSButton) {
        sender.title = "Clicked"
        report("pressed \(sender.tag)")
    }

    private func report(_ event: String) {
        let safe = !active && !NSApp.isActive && !receivedClick && initialMouse == NSEvent.mouseLocation
            && initialApp == NSWorkspace.shared.frontmostApplication?.processIdentifier
        print("\(event) safe=\(safe)")
        fflush(stdout)
    }
}

let app = NSApplication.shared
let fixture = WindowFixture()
app.setActivationPolicy(.accessory)
app.delegate = fixture
app.run()
