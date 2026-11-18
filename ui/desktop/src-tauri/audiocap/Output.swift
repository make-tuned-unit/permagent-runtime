// Output.swift — the two channels back to the shell: stdout (protocol lines) and stderr (diagnostics).
//
// Neither can stall the recording. Both hand their lines to a bounded backlog that one
// writer thread empties; a reader that stops reading costs the oldest pcm frames (stdout)
// or the oldest diagnostics (stderr), never a blocked audio or track queue.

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

/// Writes all of `data` to a file descriptor with write(2). false when the descriptor can no longer be written.
private func writeFully(_ descriptor: Int32, _ data: Data) -> Bool {
    data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) -> Bool in
        guard let base = bytes.baseAddress else { return true }
        var offset = 0
        while offset < bytes.count {
            let written = Darwin.write(descriptor, base + offset, bytes.count - offset)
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

/// stderr. Counts, levels, rates, status codes and device names only: never audio content.
/// `line` returns at once: the text waits in a bounded queue (the oldest lines are dropped
/// and counted when the reader does not keep up) and a writer thread does the write(2).
/// write(2) rather than FileHandle: a closed stderr must not raise FileHandle's exception.
enum Log {
    static let maxQueuedLines = 2_000

    private final class Writer {
        let condition = NSCondition()
        var queue = DropOldestQueue<Data>(limit: Log.maxQueuedLines)
        var started = false
        var busy = false
        var broken = false

        func enqueue(_ text: String) {
            var data = Data(text.utf8)
            data.append(0x0A)
            condition.lock()
            if !broken {
                queue.push(data)
                if !started {
                    started = true
                    Thread.detachNewThread { [self] in run() }
                }
                condition.broadcast()
            }
            condition.unlock()
        }

        func run() {
            while true {
                condition.lock()
                while queue.isEmpty { condition.wait() }
                let dropped = queue.takeDropped()
                let next = queue.pop()
                busy = true
                condition.unlock()
                var ok = true
                if dropped > 0 {
                    ok = writeFully(2, Data("WARN log: \(dropped) diagnostic line(s) were dropped because stderr was not being read\n".utf8))
                }
                if ok, let next { ok = writeFully(2, next) }
                condition.lock()
                busy = false
                if !ok { broken = true }
                condition.broadcast()
                condition.unlock()
                if !ok { return }
            }
        }

        /// Waits until everything queued has been written, the stream broke, or `timeout` passed.
        func drain(timeout: Double) {
            let deadline = Date(timeIntervalSinceNow: timeout)
            condition.lock()
            while !broken, started, !queue.isEmpty || busy {
                if !condition.wait(until: deadline) { break }
            }
            condition.unlock()
        }
    }

    private static let writer = Writer()

    static func line(_ text: String) { writer.enqueue(text) }
    static func info(_ text: String) { line("INFO " + text) }
    /// Something went wrong and the recording carries on.
    static func warn(_ text: String) { line("WARN " + text) }
    /// Fatal: the process exits non-zero right after an ERROR line.
    static func error(_ kind: String, _ text: String) { line("ERROR \(kind) \(text)") }

    /// Before exiting: give what is queued a moment to be written. Never waits longer than `timeout`.
    static func drain(timeout: Double = 1) { writer.drain(timeout: timeout) }
}

/// Says why on stderr and exits. Waits at most a second for stderr, so a reader that is gone cannot hold the exit.
func die(_ kind: String, _ message: String, _ code: ExitCode) -> Never {
    Log.error(kind, message)
    Log.drain()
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
            if !writeFully(1, next) {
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
}
