import AppKit

@MainActor
func isFileDropTarget(_ view: NSView, at point: NSPoint) -> Bool {
    guard point.x.isFinite, point.y.isFinite, let window = view.window,
          NSApp?.isActive == false, !window.isKeyWindow, window.isOnActiveSpace,
          window.isVisible, !window.isMiniaturized, window.alphaValue > 0,
          !window.ignoresMouseEvents, let root = window.contentView,
          !view.isHiddenOrHasHiddenAncestor, view.visibleRect.contains(point),
          view.registeredDraggedTypes.contains(.fileURL) else { return false }
    var ancestor: NSView? = view
    while let current = ancestor {
        guard current.alphaValue > 0, !(current is NSSecureTextField),
              (current as? NSControl)?.isEnabled != false else { return false }
        ancestor = current.superview
    }
    // hitTest expects the receiver's superview coordinates. Starting at
    // the content root catches an overlapping sibling or nested control.
    return root.hitTest(view.convert(point, to: root.superview)) === view
}

/// Delivers authorized local file URLs to an opt-in view in this process.
/// `point` is in the view's local coordinates. This calls the destination
/// synchronously without starting a system drag session or moving the mouse.
///
/// The host owns authorization and file lifetime. The view must consume the
/// pasteboard during the callbacks. A true result means the view accepted
/// the operation. Asynchronous imports may still be in progress. A false
/// result must not trigger an automatic retry, as callbacks can have effects.
@MainActor
public func deliverFileDrop(_ urls: [URL], to view: NSView, at point: NSPoint) -> Bool {
    guard !urls.isEmpty, urls.allSatisfy({ $0.isFileURL && ($0.host ?? "").isEmpty }),
          isFileDropTarget(view, at: point), let window = view.window,
          let foreground = NSWorkspace.shared.frontmostApplication else { return false }
    let frame = window.frame
    let location = view.convert(point, to: nil)

    let board = NSPasteboard.withUniqueName()
    defer { board.releaseGlobally() }
    guard board.writeObjects(urls.map { $0 as NSURL }),
          board.pasteboardItems?.count == urls.count else { return false }
    let revision = board.changeCount
    let info = FileDropInfo(window: window, location: location, board: board, count: urls.count)
    func canContinue() -> Bool {
        NSWorkspace.shared.frontmostApplication == foreground
            && view.window === window && window.frame == frame && view.convert(point, to: nil) == location
            && isFileDropTarget(view, at: point) && board.changeCount == revision
            && info.numberOfValidItemsForDrop == urls.count
    }

    guard canContinue() else { return false }
    // Even though Swift exposes the selectors on NSView, Objective-C
    // destinations need not implement every optional lifecycle callback.
    let destination: any NSDraggingDestination = view
    defer { destination.draggingEnded?(info) }
    guard let entered = destination.draggingEntered?(info), entered == .copy, canContinue(),
          (destination.draggingUpdated?(info) ?? entered) == .copy, canContinue(),
          destination.prepareForDragOperation?(info) != false, canContinue() else {
        destination.draggingExited?(info)
        return false
    }
    // An import may replace the view's contents. Only ownership and
    // background state must persist through the final callback.
    guard destination.performDragOperation?(info) == true, view.window === window,
          NSApp?.isActive == false else { return false }
    destination.concludeDragOperation?(info)
    return true
}

/// File URLs only. There are no promised files, screen images or spring loading.
@MainActor
private final class FileDropInfo: NSObject, NSDraggingInfo {
    private static var sequence = 0
    let draggingSequenceNumber: Int
    weak var draggingDestinationWindow: NSWindow?
    let draggingLocation: NSPoint
    let draggingPasteboard: NSPasteboard
    let draggingSourceOperationMask: NSDragOperation = .copy
    var draggingSource: Any? { nil }
    var numberOfValidItemsForDrop: Int
    var draggingFormation: NSDraggingFormation = .none
    var animatesToDestination = false
    var draggedImageLocation: NSPoint { draggingLocation }
    nonisolated var draggedImage: NSImage? { nil }
    var springLoadingHighlight: NSSpringLoadingHighlight { .none }

    init(window: NSWindow, location: NSPoint, board: NSPasteboard, count: Int) {
        Self.sequence += 1
        draggingSequenceNumber = Self.sequence
        draggingDestinationWindow = window
        draggingLocation = location
        draggingPasteboard = board
        numberOfValidItemsForDrop = count
    }

    func slideDraggedImage(to screenPoint: NSPoint) {}
    func resetSpringLoading() {}
    nonisolated override func namesOfPromisedFilesDropped(atDestination destination: URL) -> [String]? { nil }

    func enumerateDraggingItems(
        options: NSDraggingItemEnumerationOptions, for view: NSView?,
        classes: [AnyClass], searchOptions: [NSPasteboard.ReadingOptionKey: Any],
        using block: @escaping (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
    ) {
        guard let window = draggingDestinationWindow,
              let objects = draggingPasteboard.readObjects(forClasses: classes, options: searchOptions)
        else { return }
        let screenPoint = window.convertPoint(toScreen: draggingLocation)
        let origin: NSPoint
        if let view, let owner = view.window {
            origin = view.convert(owner.convertPoint(fromScreen: screenPoint), from: nil)
        } else {
            origin = screenPoint
        }
        var stop: ObjCBool = false
        for (index, object) in objects.enumerated() {
            guard let writer = object as? any NSPasteboardWriting else { continue }
            let item = NSDraggingItem(pasteboardWriter: writer)
            item.draggingFrame = NSRect(origin: origin, size: .zero)
            block(item, index, &stop)
            if stop.boolValue { break }
        }
    }
}
