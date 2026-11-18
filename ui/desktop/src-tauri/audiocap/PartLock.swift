// PartLock.swift — one helper per output folder and part.
//
// `Track` refuses a file that is already there, but between its check and AVAssetWriter
// creating the file there is an instant in which a second helper, started on the same
// folder and part, could pass the same check. This closes it: before any audio file is
// touched, the helper creates `.permagent-audiocap.part<n>.lock` in the output folder
// (O_CREAT|O_EXCL) and holds a kernel lock (flock) on it until the process exits.
//
//   - created exclusively: the lock is ours;
//   - already there and its kernel lock is held: another helper is alive on this part,
//     and this one refuses (exit 1, ERROR exists);
//   - already there, kernel lock free: its holder is dead (the kernel drops the lock
//     however a process dies). It is taken over only if the pid it records is gone too.
// The file is removed on every exit that goes through exit(); after a kill it stays
// behind, harmlessly: the next run takes it over under the rule above.

import Darwin
import Foundation

enum PartLockError: Error {
    /// A live helper holds this part.
    case held
    case unusable(Int32)
}

enum PartLockFile {
    private static var heldPath: UnsafeMutablePointer<CChar>?
    private static var heldDescriptor: Int32 = -1

    private static func recordedPID(_ descriptor: Int32) -> Int32? {
        var bytes = [UInt8](repeating: 0, count: 32)
        let count = pread(descriptor, &bytes, bytes.count, 0)
        guard count > 0 else { return nil }
        return PartLock.parsePID(String(decoding: bytes[0..<count], as: UTF8.self))
    }

    static func acquire(directory: URL, part: Int) throws {
        let path = directory.appendingPathComponent(PartLock.fileName(part: part)).path
        for _ in 0..<3 {
            var created = true
            var descriptor = open(path, O_CREAT | O_EXCL | O_RDWR | O_CLOEXEC, 0o600)
            if descriptor < 0 {
                guard errno == EEXIST else { throw PartLockError.unusable(errno) }
                created = false
                descriptor = open(path, O_RDWR | O_CLOEXEC)
                if descriptor < 0 {
                    // removed by its holder on the way out: start again
                    if errno == ENOENT { continue }
                    throw PartLockError.unusable(errno)
                }
            }
            guard flock(descriptor, LOCK_EX | LOCK_NB) == 0 else {
                close(descriptor)
                throw PartLockError.held
            }
            // what we locked must still be the file at the path: its last holder may have removed it meanwhile
            var mine = stat()
            var there = stat()
            guard fstat(descriptor, &mine) == 0, stat(path, &there) == 0,
                  mine.st_ino == there.st_ino, mine.st_dev == there.st_dev else {
                close(descriptor)
                continue
            }
            if !created {
                let alive: (Int32) -> Bool = { kill($0, 0) == 0 || errno == EPERM }
                guard PartLock.ownerIsGone(recorded: recordedPID(descriptor), own: getpid(), isAlive: alive) else {
                    close(descriptor)
                    throw PartLockError.held
                }
            }
            let text = Array("\(getpid())\n".utf8)
            _ = ftruncate(descriptor, 0)
            _ = pwrite(descriptor, text, text.count, 0)
            heldDescriptor = descriptor
            heldPath = strdup(path)
            atexit { PartLockFile.releaseAtExit() }
            return
        }
        throw PartLockError.unusable(EAGAIN)
    }

    /// Runs inside exit(): removes the lock file. The kernel lock goes with the process.
    static func releaseAtExit() {
        guard let path = heldPath else { return }
        unlink(path)
        heldPath = nil
    }
}
