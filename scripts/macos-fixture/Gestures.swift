// AppKit-only background gesture fixture. No real menu or input synthesis.
import AppKit

final class MenuButton: NSButton {
    var onShowMenu: (() -> Void)?

    override func accessibilityPerformShowMenu() -> Bool {
        onShowMenu?()
        return true
    }
}

// A provider can acknowledge a write but leave the value unchanged.
final class IgnoringSlider: NSSlider {
    var onWrite: (() -> Void)?

    override func setAccessibilityValue(_ accessibilityValue: Any?) {
        onWrite?()
    }
}

final class Document: NSView {
    override var isFlipped: Bool { true }
}

final class Gestures: NSObject, NSApplicationDelegate {
    private var window: NSWindow!
    private var initialApp: pid_t?
    private var initialMouse = NSPoint.zero
    private var becameActive = false
    private var receivedMouseInput = false

    func applicationDidBecomeActive(_ notification: Notification) {
        becameActive = true
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let screen = NSScreen.main!.visibleFrame
        let rect = NSRect(x: screen.minX + 30, y: screen.minY + 40, width: 380, height: 425)
        window = NSWindow(contentRect: rect, styleMask: [.titled], backing: .buffered, defer: false)
        window.title = "Alice Gesture fixture"
        let button = MenuButton(title: "Alice Menu", target: nil, action: nil)
        button.frame = NSRect(x: 40, y: 100, width: 240, height: 40)
        button.onShowMenu = { [weak self] in self?.report("menu") }
        window.contentView!.addSubview(button)

        let slider = NSSlider(frame: NSRect(x: 20, y: 60, width: 280, height: 25))
        let ignoring = IgnoringSlider(frame: NSRect(x: 20, y: 15, width: 280, height: 25))
        let vertical = NSSlider(frame: NSRect(x: 325, y: 80, width: 25, height: 280))
        vertical.isVertical = true
        for control in [slider, ignoring, vertical] {
            control.minValue = 0
            control.maxValue = 100
            control.doubleValue = 25
            window.contentView!.addSubview(control)
        }
        ignoring.onWrite = { [weak self] in self?.report("ignored") }
        let scroll = NSScrollView(frame: NSRect(x: 35, y: 155, width: 257, height: 257))
        scroll.scrollerStyle = .legacy
        scroll.hasHorizontalScroller = true
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = false
        let viewport = scroll.contentSize
        scroll.documentView = Document(frame: NSRect(x: 0, y: 0,
            width: viewport.width + 720, height: viewport.height + 720))
        window.contentView!.addSubview(scroll)
        scroll.contentView.scroll(to: NSPoint(x: 180, y: 180))
        scroll.reflectScrolledClipView(scroll.contentView)
        window.orderBack(nil)
        window.display()
        initialApp = NSWorkspace.shared.frontmostApplication?.processIdentifier
        initialMouse = NSEvent.mouseLocation
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .leftMouseDragged]) {
            [weak self] event in
            self?.receivedMouseInput = true
            return event
        }

        // Read the actual AppKit control independently of the AX response.
        var lastValue = slider.doubleValue
        var lastVertical = vertical.doubleValue
        var lastOrigin = scroll.contentView.bounds.origin
        Timer.scheduledTimer(withTimeInterval: 0.025, repeats: true) { [weak self] _ in
            if slider.doubleValue != lastValue {
                lastValue = slider.doubleValue
                self?.report("slider \(lastValue)")
            }
            if vertical.doubleValue != lastVertical {
                lastVertical = vertical.doubleValue
                self?.report("vertical \(lastVertical)")
            }
            let origin = scroll.contentView.bounds.origin
            if origin != lastOrigin {
                lastOrigin = origin
                self?.report("scroll \(origin.x) \(origin.y)")
            }
        }
        // Wait for WindowServer to publish this newly ordered window.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { self.report("ready") }
        DispatchQueue.main.asyncAfter(deadline: .now() + 30) { NSApp.terminate(nil) }
    }

    private func report(_ message: String) {
        let sameApp = initialApp == NSWorkspace.shared.frontmostApplication?.processIdentifier
        let safe = sameApp && !becameActive && !NSApp.isActive && !receivedMouseInput
            && initialMouse == NSEvent.mouseLocation
        print("\(message) safe=\(safe)")
        fflush(stdout)
    }
}

let app = NSApplication.shared
let fixture = Gestures()
app.setActivationPolicy(.accessory)
app.delegate = fixture
app.run()
