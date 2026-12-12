# macOS file delivery

Use the helper on macOS 14 or later. Build from the repository root with Swift 6.

```sh
cargo build --release -p alice-computer -p alice-computer-mcp
sh scripts/build-macos-native-app.sh release
```

Before starting the SDK, set `ALICE_COMPUTER_DESKTOP_FILE_ROOT` to an existing
directory containing only files the host authorizes. Pass 1–32 absolute paths
to regular files under that root. Symlinks and multiply linked files are refused.
The sidecar stages private copies, with a session limit of 128 files and 64 MiB.
Keep the session open until the receiver has read them. Save persistent imports
in storage owned by the receiving app.

Select a current on-screen window of a background app. See the
[Python](../sdk/python/README.md#send-file-copies-to-a-running-macos-app) and
[TypeScript](../sdk/typescript/README.md#send-file-copies-to-a-running-macos-app)
examples for the two operations.

## Open documents in an app

Leave `ALICE_COMPUTER_DESKTOP_OPEN_APP` unset if a focus change would be
disruptive. To allow opening, set it to the absolute path of one trusted
application bundle, for example `/Applications/Example.app`. The grant is
independent of view drops.

`open_files` uses the window to identify an already running `.app` that handles
the file type. The helper requires a single running instance matching the bundle
ID or URL. It uses `NSWorkspace.OpenConfiguration` with activation, prompts,
recent items and application substitution disabled. The app chooses which window
to use. No `AliceFileDrop` integration is required.

Launch Services addresses the app by URL. The helper checks the returned
process against the original recipient and checks for foreground changes.
The app can still activate itself or exit during the request. Success confirms
dispatch only (`verification.verified = false`).
During testing an AppKit document handler became the foreground app even
with activation disabled. This yields an unknown outcome. The broker keeps
normal input interference checks for document opening.

## Register a drop view

`drop_files` works only with a cooperating AppKit view. In Xcode, add this
directory as a local Swift package and link its `AliceFileDrop` library product
to the receiving app. For SwiftPM, use `.package(path: "../macos-native-helper")`
with the path adjusted to your checkout, then add
`.product(name: "AliceFileDrop", package: "macos-native-helper")` to the app
target's dependencies.

Create a short, private directory owned by the current user with mode `0700`.
Choose an unused absolute socket path inside it. The receiver creates the
socket with mode `0600`. Give the app the same path through trusted configuration.
For example, set these variables in the environment that starts the driver.

```sh
export ALICE_COMPUTER_DESKTOP_FILE_ROOT="$HOME/Approved"
drop_dir=$(mktemp -d /private/tmp/alice-drop.XXXXXX)
export ALICE_COMPUTER_DESKTOP_DROP_SOCKET="$drop_dir/drop.sock"
```

Use the installed **`alice-computer` sidecar executable** as `trustedExecutable`,
for example `/opt/alice/bin/alice-computer`. Configure this path in the receiving
app independently of incoming messages. The listener checks the peer's user ID
and resolved executable path. The sidecar checks the receiver's process ID.

```swift
import AppKit
import AliceFileDrop

@MainActor
final class ImportView: NSView {
    private var receiver: FileDropReceiver?
    var accept: (([URL]) -> Bool)?

    // Call after adding this view to a window.
    func start(socketPath: String, sidecar: URL) throws {
        registerForDraggedTypes([.fileURL])
        receiver = try FileDropReceiver(view: self, socketPath: socketPath,
                                        trustedExecutable: sidecar)
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation { .copy }
    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation { .copy }
    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool { true }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        guard let urls = sender.draggingPasteboard.readObjects(
            forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]
        ) as? [URL], !urls.isEmpty else { return false }
        return accept?(urls) ?? false
    }

    func stop() {
        receiver?.stop()
        receiver = nil
        unregisterDraggedTypes()
    }
}
```

Set `accept` to your import handler. Keep the receiver alive and call `stop()`
to revoke registration and remove its socket. Read URLs during the callback.
The receiver releases the private named drag pasteboard when delivery ends.
It never starts a system drag, moves the pointer or changes the general clipboard.

Supply `x` and `y` in macOS points measured right and down from the top-left of
the whole window, including its title bar. The point must hit the registered
view in that window. A successful drop confirms the view accepted the copy
(`verification.verified = true`). Asynchronous import can still be pending.
If either operation reports `outcome_unknown`, inspect the receiver before
trying again. A callback may already have run.

See the [AppKit fixture](../scripts/macos-fixture/FileDelivery.swift) and
[opt-in acceptance test](../scripts/test-macos-files.py) for a complete example.
The test exercises registered drops by default. Add `--include-open` only when
the fixture may safely take focus.
