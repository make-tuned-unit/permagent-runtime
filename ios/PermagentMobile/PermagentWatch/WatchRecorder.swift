import AVFoundation
import Foundation

@MainActor
final class WatchRecorder: NSObject, ObservableObject, AVAudioRecorderDelegate {
    @Published var isRecording = false
    @Published private(set) var interrupted = false
    private var observers: [NSObjectProtocol] = []
    @Published var elapsed: TimeInterval = 0
    /// 0…1 mic level for the orb. Derived from dBFS, not a raw RMS.
    @Published var level: Float = 0

    var onFinish: ((URL?) -> Void)?
    var endpoint: WatchEndpoint = .chat
    private(set) var heardSpeech = false

    private var recorder: AVAudioRecorder?
    private var fileURL: URL?
    private var meterTask: Task<Void, Never>?
    private var spokenFor: TimeInterval = 0
    private var silentFor: TimeInterval = 0
    private var lastTick: TimeInterval = 0

    func requestPermission() async -> Bool {
        #if DEBUG
        if Self.injectedSource != nil { return true }
        #endif
        return await AVAudioApplication.requestRecordPermission()
    }

    #if DEBUG
    /// Debug-only test hook: the simulators have no microphone. When the app is
    /// launched with PERMAGENT_INJECT_WAV=<absolute path>, `start()` copies that
    /// file as the recording instead of opening the mic. The copy is named
    /// `watch-injected-*` so the relay marks it `injected: true` end to end.
    static var injectedSource: URL? {
        guard let path = ProcessInfo.processInfo.environment["PERMAGENT_INJECT_WAV"],
              path.hasPrefix("/"), FileManager.default.fileExists(atPath: path) else { return nil }
        return URL(fileURLWithPath: path)
    }

    private func startInjected(_ source: URL) throws {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let file = dir.appendingPathComponent("watch-injected-\(UUID().uuidString).wav")
        try FileManager.default.copyItem(at: source, to: file)
        NSLog("permagent-inject: watch recording replaced by injected audio %@", source.path)
        fileURL = file
        elapsed = 0
        level = 0.6
        heardSpeech = true
        isRecording = true
        meterTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(2))
            guard !Task.isCancelled, let self, self.isRecording else { return }
            let finish = self.onFinish
            let url = self.fileURL
            self.isRecording = false
            self.level = 0
            finish?(url)
        }
    }
    #endif

    func start() throws {
        interrupted = false
        #if DEBUG
        if let source = Self.injectedSource { try startInjected(source); return }
        #endif
        if recorder != nil {
            recorder?.delegate = nil
            recorder?.stop()
            teardown()
        }
        cancelMeter()
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.record, mode: .default)
        try session.setActive(true)
        defer {
            if !isRecording { try? session.setActive(false, options: .notifyOthersOnDeactivation) }
        }

        let url = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        let file = url.appendingPathComponent("watch-\(UUID().uuidString).wav")
        let settings: [String: Any] = [
            AVFormatIDKey: kAudioFormatLinearPCM,
            AVSampleRateKey: 16_000.0,
            AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 16,
            AVLinearPCMIsFloatKey: false,
            AVLinearPCMIsBigEndianKey: false,
        ]
        let rec = try AVAudioRecorder(url: file, settings: settings)
        rec.delegate = self
        rec.isMeteringEnabled = true
        guard rec.record(forDuration: endpoint.maxDuration) else {
            rec.delegate = nil
            rec.deleteRecording()
            throw CocoaError(.fileWriteUnknown)
        }
        recorder = rec
        fileURL = file
        elapsed = 0
        level = 0
        heardSpeech = false
        spokenFor = 0
        silentFor = 0
        lastTick = 0
        isRecording = true
        if endpoint == .chat { observeCapture(at: file) }
        meterTask = Task { @MainActor [weak self] in
            while !Task.isCancelled {
                guard let self, self.isRecording else { break }
                self.tickMeters()
                try? await Task.sleep(for: .milliseconds(100))
            }
        }
    }

    private func observeCapture(at file: URL) {
        let center = NotificationCenter.default
        observers.append(center.addObserver(forName: AVAudioSession.interruptionNotification,
                                            object: nil, queue: .main) { [weak self] note in
            guard let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                  AVAudioSession.InterruptionType(rawValue: raw) == .began else { return }
            MainActor.assumeIsolated { self?.pauseCapture(at: file) }
        })
        observers.append(center.addObserver(forName: AVAudioSession.routeChangeNotification,
                                            object: nil, queue: .main) { [weak self] note in
            guard let raw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt,
                  let reason = AVAudioSession.RouteChangeReason(rawValue: raw),
                  reason == .oldDeviceUnavailable || reason == .newDeviceAvailable else { return }
            MainActor.assumeIsolated { self?.pauseCapture(at: file) }
        })
    }

    private func pauseCapture(at file: URL) {
        guard isRecording, fileURL == file else { return }
        // A normal stop invokes onFinish and transfers the file to iPhone.
        // Only this incomplete, unsubmitted take belongs to the recorder.
        recorder?.delegate = nil
        recorder?.stop()
        recorder?.deleteRecording()
        teardown()
        interrupted = true
    }

    func stop() { recorder?.stop() }

    func cancel() {
        onFinish = nil
        recorder?.delegate = nil
        recorder?.stop()
        recorder?.deleteRecording()
        teardown()
    }

    nonisolated func audioRecorderDidFinishRecording(_ recorder: AVAudioRecorder, successfully flag: Bool) {
        let source = recorder.url
        Task { @MainActor in
            guard self.isRecording, self.fileURL == source else { return }
            if !flag && self.endpoint == .chat {
                self.pauseCapture(at: source)
                return
            }
            let url = flag ? source : nil
            let finish = self.onFinish
            self.teardown()
            finish?(url)
        }
    }

    private func tickMeters() {
        guard let rec = recorder else { return }
        rec.updateMeters()
        let db = rec.averagePower(forChannel: 0)
        // dBFS: roughly −50 silence, −12 loud speech.
        let normalized = min(1, max(0, (db + 50) / 38))
        level = normalized.isFinite ? normalized : 0
        elapsed = rec.currentTime

        let now = elapsed
        let dt = lastTick > 0 ? max(0, now - lastTick) : 0.1
        lastTick = now
        let voiced = db > -38
        if voiced {
            heardSpeech = true
            spokenFor += dt
            silentFor = 0
        } else {
            silentFor += dt
        }
        if endpoint.shouldStop(heardSpeech: heardSpeech, spokenFor: spokenFor,
                               silentFor: silentFor, elapsed: elapsed) {
            rec.stop()
        }
    }

    private func cancelMeter() {
        meterTask?.cancel()
        meterTask = nil
    }

    private func teardown() {
        for observer in observers { NotificationCenter.default.removeObserver(observer) }
        observers.removeAll()
        cancelMeter()
        fileURL = nil
        recorder = nil
        isRecording = false
        level = 0
        try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    }
}
