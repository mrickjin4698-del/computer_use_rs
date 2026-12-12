import AppKit
import Darwin

/// Attach a receiver after adding the view to a window and registering
/// `.fileURL` as a dragged type. Retain it for the lifetime of the opt-in.
/// Create the socket's private parent directory (0700) before registration.
/// Pass the installed sidecar executable URL from trusted app configuration.
@MainActor
public final class FileDropReceiver {
    private weak var view: NSView?
    private weak var window: NSWindow?
    private var listener: DropListener?

    public init(view: NSView, socketPath: String, trustedExecutable: URL) throws {
        guard let window = view.window else { throw POSIXError(.EINVAL) }
        self.window = window
        self.view = view
        listener = try DropListener(socketPath, trustedExecutable) { [weak self] request in
            self?.receive(request) ?? .unavailable
        }
    }

    /// Revoke the registration and remove only the socket we created.
    public func stop() { listener = nil }

    private func receive(_ request: DropRequest) -> DropStatus {
        guard listener != nil, let view, let window, view.window === window,
              request.window_id != kCGNullWindowID, window.windowNumber == Int(request.window_id),
              NSApp?.isActive == false,
              let foreground = NSWorkspace.shared.frontmostApplication,
              foreground.processIdentifier == request.foreground_pid,
              foreground.processIdentifier != getpid() else { return .unavailable }

        // CGWindow coordinates include the title bar. Convert from the
        // window's top left, then let AppKit handle flipped and nested views.
        let frame = window.frame
        guard frame.width == request.width, frame.height == request.height,
              request.x >= 0, request.x < frame.width, request.y >= 0, request.y < frame.height
        else { return .unavailable }
        let screen = NSPoint(x: frame.minX + request.x, y: frame.maxY - request.y)
        let point = view.convert(window.convertPoint(fromScreen: screen), from: nil)
        guard isFileDropTarget(view, at: point) else { return .unavailable }

        let urls = request.files.map { URL(fileURLWithPath: $0, isDirectory: false) }
        // Once callbacks can have run, even a refusal may have side effects.
        guard deliverFileDrop(urls, to: view, at: point), NSApp?.isActive == false,
              NSWorkspace.shared.frontmostApplication == foreground else { return .unknown }
        return .accepted
    }
}

private enum DropStatus: String, Sendable {
    case accepted, unavailable, unknown
}

private struct DropRequest: Decodable, Sendable {
    let window_id: CGWindowID
    let foreground_pid: pid_t
    let width, height: Double
    let x, y: Double
    let files: [String]

    static func read(_ fd: Int32, until deadline: DispatchTime) -> Self? {
        // An absolute deadline also bounds clients that trickle bytes.
        var bytes = [UInt8](repeating: 0, count: 64 * 1024)
        var used = 0
        while used < bytes.count {
            let now = DispatchTime.now()
            guard now < deadline else { return nil }
            let ms = (deadline.uptimeNanoseconds - now.uptimeNanoseconds) / 1_000_000
            var event = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            guard poll(&event, 1, Int32(ms)) == 1 else { return nil }
            let count = bytes.withUnsafeMutableBytes {
                recv(fd, $0.baseAddress!.advanced(by: used), $0.count - used, MSG_DONTWAIT)
            }
            guard count > 0 else { return nil }
            let chunk = bytes[used..<(used + count)]
            used += count
            guard let newline = chunk.firstIndex(of: 10) else { continue }
            guard newline == used - 1 else { return nil }
            let data = Data(bytes[..<newline])
            guard !data.contains(0), String(data: data, encoding: .utf8) != nil,
                  let request = try? JSONDecoder().decode(Self.self, from: data),
                  request.x.isFinite, request.y.isFinite, (1...32).contains(request.files.count),
                  request.files.allSatisfy(isStagedFile) else { return nil }
            return request
        }
        return nil
    }

    private static func isStagedFile(_ path: String) -> Bool {
        guard path.hasPrefix("/"), !path.utf8.contains(0),
              !path.split(separator: "/").contains("..") else { return false }
        var info = stat()
        return lstat(path, &info) == 0 && info.st_mode & S_IFMT == S_IFREG
            && info.st_uid == geteuid() && info.st_nlink == 1
    }
}

private final class DropListener {
    private let source: any DispatchSourceRead
    private let path: String
    private let node: stat

    init(_ path: String, _ trusted: URL,
         deliver: @escaping @MainActor @Sendable (DropRequest) -> DropStatus) throws {
        var address = sockaddr_un()
        let name = Array(path.utf8) + [0]
        guard path.hasPrefix("/"), !path.hasSuffix("/"), !path.utf8.contains(0),
              !path.split(separator: "/").contains(".."),
              name.count <= MemoryLayout.size(ofValue: address.sun_path) else {
            throw POSIXError(.EINVAL)
        }
        let parent = URL(fileURLWithPath: path, isDirectory: false).deletingLastPathComponent().path
        var directory = stat()
        guard lstat(parent, &directory) == 0, directory.st_uid == geteuid(),
              directory.st_mode & S_IFMT == S_IFDIR, directory.st_mode & 0o7777 == 0o700,
              trusted.isFileURL, let executable = Self.canonical(trusted.path),
              FileManager.default.isExecutableFile(atPath: executable) else {
            throw POSIXError(.EACCES)
        }

        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { throw Self.failure() }
        var listening = false
        defer { if !listening { close(fd) } }
        guard fcntl(fd, F_SETFD, FD_CLOEXEC) == 0, fcntl(fd, F_SETFL, O_NONBLOCK) == 0
        else { throw Self.failure() }
        address.sun_family = sa_family_t(AF_UNIX)
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        withUnsafeMutableBytes(of: &address.sun_path) { $0.copyBytes(from: name) }
        // bind exclusively creates the node. Never unlink a pre-existing path.
        let bound = withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard bound == 0 else { throw Self.failure() }
        var info = stat()
        guard lstat(path, &info) == 0, info.st_mode & S_IFMT == S_IFSOCK,
              info.st_uid == geteuid() else { throw POSIXError(.EACCES) }
        guard chmod(path, 0o600) == 0, listen(fd, 4) == 0 else {
            let error = Self.failure()
            Self.remove(path, info)
            throw error
        }
        self.path = path
        self.node = info
        let queue = DispatchQueue(label: "AliceFileDrop.receiver", qos: .userInitiated)
        source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
        source.setCancelHandler { close(fd) }
        source.setEventHandler {
            let client = accept(fd, nil, nil)
            guard client >= 0 else { return }
            defer { close(client) }
            var enabled: Int32 = 1
            guard fcntl(client, F_SETFD, FD_CLOEXEC) == 0,
                  setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &enabled,
                             socklen_t(MemoryLayout.size(ofValue: enabled))) == 0 else { return }
            let deadline = DispatchTime.now() + .seconds(2)
            var status = DropStatus.unavailable
            if Self.authorized(client, executable), let request = DropRequest.read(client, until: deadline) {
                // Serialize connections off the UI thread. A stopped receiver
                // or a request that expired waiting for AppKit cannot dispatch.
                status = DispatchQueue.main.sync {
                    guard DispatchTime.now() < deadline else { return .unavailable }
                    // A previous callback can hold up accept() beyond the
                    // sender's timeout. Never deliver a buffered request
                    // after disconnect or accept a second request here.
                    var byte: UInt8 = 0
                    guard recv(client, &byte, 1, MSG_PEEK | MSG_DONTWAIT) == -1,
                          errno == EAGAIN || errno == EWOULDBLOCK else { return .unavailable }
                    return deliver(request)
                }
            }
            let reply = Array("{\"status\":\"\(status.rawValue)\"}\n".utf8)
            _ = reply.withUnsafeBytes { send(client, $0.baseAddress, $0.count, MSG_DONTWAIT) }
        }
        listening = true
        source.resume()
    }

    private static func failure() -> POSIXError {
        POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
    }

    private static func canonical(_ path: String) -> String? {
        guard !path.utf8.contains(0), let pointer = realpath(path, nil) else { return nil }
        defer { free(pointer) }
        return String(validatingCString: pointer)
    }

    private static func authorized(_ fd: Int32, _ executable: String) -> Bool {
        var uid = uid_t(), gid = gid_t(), pid = pid_t()
        var length = socklen_t(MemoryLayout<pid_t>.size)
        guard getpeereid(fd, &uid, &gid) == 0, uid == geteuid(),
              getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &pid, &length) == 0,
              length == MemoryLayout<pid_t>.size, pid > 0 else { return false }
        var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
        let count = path.withUnsafeMutableBytes { proc_pidpath(pid, $0.baseAddress, UInt32($0.count)) }
        guard count > 0, let candidate = path.withUnsafeBufferPointer({
            String(validatingCString: $0.baseAddress!)
        }) else { return false }
        return canonical(candidate) == executable
    }

    private static func remove(_ path: String, _ node: stat) {
        var current = stat()
        if lstat(path, &current) == 0, current.st_mode & S_IFMT == S_IFSOCK,
           node.st_dev == current.st_dev, node.st_ino == current.st_ino {
            unlink(path)
        }
    }

    deinit {
        source.cancel()
        Self.remove(path, node)
    }
}
