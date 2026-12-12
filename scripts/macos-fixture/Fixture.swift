// Opt-in local acceptance test. The two windows deliberately share a title.
import AppKit

final class Fixture: NSObject, NSApplicationDelegate {
    var windows: [NSWindow] = []
    var initialApp: pid_t?
    var initialMouse = NSPoint.zero

    func applicationDidFinishLaunching(_ notification: Notification) {
        let screen = NSScreen.main!.visibleFrame
        for i in 0...1 {
            let rect = NSRect(x: screen.minX + 20 + CGFloat(i) * 250, y: screen.minY + 20,
                              width: 230, height: 80)
            let window = NSWindow(contentRect: rect, styleMask: [.titled], backing: .buffered, defer: false)
            window.title = "Alice AX fixture"
            let button = NSButton(title: i == 0 ? "Alice Left" : "Alice Right",
                                  target: self, action: #selector(pressed(_:)))
            button.frame = NSRect(x: 15, y: 20, width: 200, height: 40)
            button.tag = i
            window.contentView!.addSubview(button)
            windows.append(window)
            window.orderBack(nil)
        }
        initialApp = NSWorkspace.shared.frontmostApplication?.processIdentifier
        initialMouse = NSEvent.mouseLocation
        print("ready")
        fflush(stdout)
        DispatchQueue.main.asyncAfter(deadline: .now() + 30) { NSApp.terminate(nil) }
    }

    @objc func pressed(_ sender: NSButton) {
        let sameApp = initialApp == NSWorkspace.shared.frontmostApplication?.processIdentifier
        let sameMouse = initialMouse == NSEvent.mouseLocation
        print("pressed \(sender.tag) background=\(sameApp && !NSApp.isActive) cursor=\(sameMouse)")
        fflush(stdout)
        sender.title = "Alice Updated"
    }
}

let app = NSApplication.shared
let fixture = Fixture()
app.setActivationPolicy(.accessory)
app.delegate = fixture
app.run()
