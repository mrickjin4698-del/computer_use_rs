// Two independent local processes. Only a person can choose the front window.
// The front view discards input. Only the broker counts attributed events.
import AppKit

if CommandLine.arguments.dropFirst().first == "preflight" {
    exit(AXIsProcessTrusted() && CGPreflightListenEventAccess() ? 0 : 1)
}

final class InputArea: NSView {
    var onStart: (() -> Void)?
    var headline = "点击蓝色区域准备测试"
    var hint = "看到「测试中」后，交替轻按 A 键并点击蓝色区域。"
    let close = NSButton(title: "我已停止输入，关闭", target: nil, action: nil)
    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) {
        DispatchQueue.main.async { self.onStart?() }
    }
    override func keyDown(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}
    override func draw(_ dirtyRect: NSRect) {
        let text = NSMutableParagraphStyle()
        text.alignment = .center
        func line(_ string: String, _ y: CGFloat, _ size: CGFloat, _ bold: Bool = false) {
            let font = NSFont.systemFont(ofSize: size, weight: bold ? .bold : .regular)
            (string as NSString).draw(in: NSRect(x: 8, y: y, width: bounds.width - 16, height: 46),
                                      withAttributes: [.font: font, .foregroundColor: NSColor.white,
                                                       .paragraphStyle: text])
        }
        line(headline, 38, 28, true)
        line(hint, 100, 17, true)
        line("不要输入密码或任何敏感信息。只统计事件数量。", 155, 15)
    }
    func show(_ title: String, _ detail: String, finished: Bool = false) {
        headline = title
        hint = detail
        needsDisplay = true
        if finished {
            window?.backgroundColor = .systemIndigo
            close.isHidden = false
            close.isEnabled = false
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { self.close.isEnabled = true }
        }
    }
}

final class DelayedButton: NSButton {
    var pressed: (() -> Bool)?

    override func accessibilityPerformPress() -> Bool {
        // Keep the synchronous AX call open while the front app receives input.
        Thread.sleep(forTimeInterval: 0.75)
        return pressed?() ?? false
    }
}

final class Fixture: NSObject, NSApplicationDelegate {
    private let front = CommandLine.arguments[1] == "front"
    private var window: NSWindow!
    private var unsafe = false
    private var calls = 0
    private var selected = false
    private var finished = false

    func applicationDidBecomeActive(_ notification: Notification) {
        if !front { unsafe = true }
    }

    func applicationDidResignActive(_ notification: Notification) {
        if front && selected && !finished {
            unsafe = true
            finish(false)
        }
    }

    @objc private func quit() { NSApp.terminate(nil) }

    private func finish(_ success: Bool) {
        guard !finished else { return }
        finished = true
        (window.contentView as? InputArea)?.show(success ? "测试完成，请停止输入" : "测试已停止，请停止输入",
            "松开按键，停止点击，再按下方按钮关闭测试窗口。", finished: true)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let screen = NSScreen.main!.visibleFrame
        let area = NSRect(x: screen.midX - 280, y: screen.midY - 135, width: 560, height: 270)
        window = NSWindow(contentRect: area, styleMask: [.titled], backing: .buffered, defer: false)
        if front {
            window.title = "Alice  ·  后台并发测试"
            let input = InputArea(frame: NSRect(origin: .zero, size: area.size))
            input.close.frame = NSRect(x: 177, y: 205, width: 206, height: 38)
            input.close.target = self
            input.close.action = #selector(quit)
            input.close.isHidden = true
            input.addSubview(input.close)
            input.onStart = { [weak self, weak input] in
                guard let self, !self.selected, !self.finished, NSApp.isActive, self.window.isKeyWindow else { return }
                self.selected = true
                input?.show("正在准备，请稍候", "看到「测试中」后再开始输入。")
                print("selected")
                fflush(stdout)
            }
            window.contentView = input
            window.initialFirstResponder = window.contentView
            window.backgroundColor = NSColor(srgbRed: 0.04, green: 0.31, blue: 0.72, alpha: 1)
            window.orderFrontRegardless()
        } else {
            let source = pid_t(CommandLine.arguments[2])!
            let button = DelayedButton(title: CommandLine.arguments[3], target: nil, action: nil)
            button.frame = NSRect(x: 60, y: 40, width: 300, height: 50)
            button.pressed = { [weak self] in
                guard let self, !NSApp.isActive,
                      NSWorkspace.shared.frontmostApplication?.processIdentifier == source
                else { return false }
                self.calls += 1
                return true
            }
            window.title = "Inactive AX test"
            window.contentView!.addSubview(button)
            window.orderBack(nil)
        }
        window.display()
        DispatchQueue.global().async {
            while let command = readLine() {
                if command.hasPrefix("progress ") {
                    let counts = command.split(separator: " ")
                    guard counts.count == 3 else { continue }
                    DispatchQueue.main.async {
                        guard self.front && self.selected && !self.finished else { return }
                        let keys = counts[1] == "0" ? "请反复按 A" : "键盘已收到"
                        let pointer = counts[2] == "0" ? "请反复点击蓝色区域" : "鼠标已收到"
                        (self.window.contentView as? InputArea)?.show("测试中", "\(keys)　·　\(pointer)")
                    }
                    continue
                }
                if command == "run" {
                    DispatchQueue.main.async {
                        guard self.front && self.selected && !self.finished else { return }
                        (self.window.contentView as? InputArea)?.show("测试中", "反复轻按 A 键，同时点击蓝色区域或滚动鼠标。")
                    }
                    continue
                }
                DispatchQueue.main.async {
                    let safe = !self.unsafe && self.front == NSApp.isActive
                    let passed = command == "finish" && safe
                    if self.front { self.finish(passed) }
                    print(passed ? "ok \(self.calls)" : "unsafe")
                    fflush(stdout)
                    if !self.front { NSApp.terminate(nil) }
                }
                return
            }
            DispatchQueue.main.async {
                if self.front && self.selected { self.finish(false) }
                else { NSApp.terminate(nil) }
            }
        }
    }
}

let app = NSApplication.shared
let fixture = Fixture()
app.setActivationPolicy(.accessory)
app.delegate = fixture
app.run()
