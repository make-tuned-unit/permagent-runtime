// Output.swift — the two channels back to the shell: stdout (protocol lines) and stderr (diagnostics).

import Darwin
import Foundation

/// Process exit codes. Documented at the top of main.swift.
enum ExitCode: Int32 {
    case ok = 0
    case failure = 1
    case permission = 2
    case unsupportedOS = 3
    case unfinished = 4
}

/// stderr. Counts, levels, rates, status codes and device names only: never audio content.
/// Written with write(2) directly: a closed stderr must not raise the exception FileHandle raises.
enum Log {
    private static let lock = NSLock()

    static func line(_ text: String) {
        let bytes = Array((text + "\n").utf8)
        lock.lock()
        defer { lock.unlock() }
        var offset = 0
        while offset < bytes.count {
            let written = bytes.withUnsafeBytes { Darwin.write(2, $0.baseAddress! + offset, bytes.count - offset) }
            if written < 0 {
                if errno == EINTR { continue }
                return
            }
            offset += written
        }
    }

    static func info(_ text: String) { line("INFO " + text) }
    /// Something went wrong and the recording carries on.
    static func warn(_ text: String) { line("WARN " + text) }
    /// Fatal: the process exits non-zero right after an ERROR line.
    static func error(_ kind: String, _ text: String) { line("ERROR \(kind) \(text)") }
}

func die(_ kind: String, _ message: String, _ code: ExitCode) -> Never {
    Log.error(kind, message)
    exit(code.rawValue)
}

func describe(_ error: Error?) -> String {
    guard let error = error as NSError? else { return "no error given" }
    return "\(error.domain) \(error.code)"
}

/// stdout. `send` never blocks: lines wait in a bounded backlog and one thread writes them.
final class Output {
    static let maxQueuedPCM = 400

    private let condition = NSCondition()
    private var backlog = StreamBacklog<Data>(maxPCM: Output.maxQueuedPCM)
    private var closing = false
    private var broken = false
    private var overflowEpisodes = 0
    private let finished = DispatchSemaphore(value: 0)
    private var onBroken: (() -> Void)?

    /// `onBroken` is called once, from the writer thread, when stdout can no longer be written (the reader is gone).
    func start(onBroken: @escaping () -> Void) {
        self.onBroken = onBroken
        Thread.detachNewThread { [self] in drain() }
    }

    func send(_ line: String, kind: LineKind = .control) {
        var data = Data(line.utf8)
        data.append(0x0A)
        var overflowed = false
        condition.lock()
        if !broken && !closing {
            if backlog.push(kind, data) {
                overflowed = true
                overflowEpisodes += 1
                var warning = Data(Message.warn(code: "gap", detail: "stream-overflow").utf8)
                warning.append(0x0A)
                _ = backlog.push(.control, warning)
            }
            condition.signal()
        }
        condition.unlock()
        if overflowed { Log.warn("stdout is not being read fast enough: dropping the oldest pcm frames (the files are unaffected)") }
    }

    /// Writes what is still waiting, then returns (or gives up after `timeout`).
    func close(timeout: Double) {
        condition.lock()
        closing = true
        condition.signal()
        condition.unlock()
        _ = finished.wait(timeout: .now() + timeout)
    }

    private func drain() {
        while true {
            condition.lock()
            while backlog.isEmpty && !closing { condition.wait() }
            guard let next = backlog.pop() else {
                condition.unlock()
                break
            }
            condition.unlock()
            if !Output.writeAll(next) {
                condition.lock()
                broken = true
                let dropped = backlog.droppedPCM
                condition.unlock()
                Log.warn("stdout closed (\(dropped) pcm frames had been dropped before that)")
                onBroken?()
                break
            }
        }
        finished.signal()
    }

    private static func writeAll(_ data: Data) -> Bool {
        data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) -> Bool in
            guard let base = bytes.baseAddress else { return true }
            var offset = 0
            while offset < bytes.count {
                let written = Darwin.write(1, base + offset, bytes.count - offset)
                if written < 0 {
                    if errno == EINTR { continue }
                    if errno == EAGAIN {
                        usleep(1_000)
                        continue
                    }
                    return false
                }
                offset += written
            }
            return true
        }
    }
}
