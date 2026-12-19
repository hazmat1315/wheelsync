import AVFoundation
import Foundation

/// What `LinkController` needs from headphone playback (faked in tests).
@MainActor
protocol CueOutput: AnyObject {
    /// Called when headphones are plugged in or removed.
    var onRouteChange: (() -> Void)? { get set }
    var hasHeadphones: Bool { get }
    func start(buffer: CueJitterBuffer, sampleRate: Double) throws
    func stop()
}

/// Low-latency playback of the cue feed through AVAudioEngine. The feed is muted whenever no
/// headphones are connected, so the cue can't leak out of the iPad's speaker mid-set.
@MainActor
final class CuePlayer: CueOutput {
    var onRouteChange: (() -> Void)?

    private var engine: AVAudioEngine?
    private var current: (buffer: CueJitterBuffer, sampleRate: Double)?
    private var observers: [NSObjectProtocol] = []
    /// Lives as long as the player, so plugging headphones in or out is noticed while the stream
    /// is off too (the buttons say "Plug in phones" before anything plays).
    private var routeObserver: NSObjectProtocol?

    init() {
        routeObserver = NotificationCenter.default.addObserver(
            forName: AVAudioSession.routeChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.onRouteChange?()
            }
        }
    }

    var hasHeadphones: Bool {
        let personal: [AVAudioSession.Port] = [
            .headphones, .bluetoothA2DP, .bluetoothLE, .bluetoothHFP, .usbAudio,
        ]
        return AVAudioSession.sharedInstance().currentRoute.outputs.contains { output in
            personal.contains(output.portType)
        }
    }

    func start(buffer: CueJitterBuffer, sampleRate: Double) throws {
        stop()
        let session = AVAudioSession.sharedInstance()
        try session.setCategory(.playback, mode: .default, options: [])
        try session.setPreferredSampleRate(sampleRate)
        try session.setPreferredIOBufferDuration(0.005)
        try session.setActive(true)
        current = (buffer: buffer, sampleRate: sampleRate)
        observeSystem()
        try startEngine()
    }

    func stop() {
        for observer in observers {
            NotificationCenter.default.removeObserver(observer)
        }
        observers.removeAll()
        engine?.stop()
        engine = nil
        if current != nil {
            current = nil
            try? AVAudioSession.sharedInstance().setActive(
                false, options: [.notifyOthersOnDeactivation])
        }
    }

    private func startEngine() throws {
        guard let current = current else {
            return
        }
        engine?.stop()
        let newEngine = AVAudioEngine()
        guard
            let format = AVAudioFormat(
                standardFormatWithSampleRate: current.sampleRate, channels: 2)
        else {
            throw CueDecoderError.unsupportedFormat("\(current.sampleRate) Hz")
        }
        let source = CuePlayer.makeSource(buffer: current.buffer, format: format)
        newEngine.attach(source)
        newEngine.connect(source, to: newEngine.mainMixerNode, format: format)
        newEngine.mainMixerNode.outputVolume = hasHeadphones ? 1 : 0
        newEngine.prepare()
        try newEngine.start()
        engine = newEngine
    }

    /// Built outside the main actor: the closure runs on the audio render thread.
    nonisolated private static func makeSource(
        buffer: CueJitterBuffer, format: AVAudioFormat
    ) -> AVAudioSourceNode {
        return AVAudioSourceNode(format: format) { _, _, frameCount, audioBufferList -> OSStatus in
            let buffers = UnsafeMutableAudioBufferListPointer(audioBufferList)
            guard buffers.count >= 2,
                let left = buffers[0].mData?.assumingMemoryBound(to: Float.self),
                let right = buffers[1].mData?.assumingMemoryBound(to: Float.self)
            else {
                return noErr
            }
            buffer.render(frames: Int(frameCount), left: left, right: right)
            return noErr
        }
    }

    private func observeSystem() {
        let center = NotificationCenter.default
        // Route changes stop the engine as often as not, so both rebuild it.
        let names: [Notification.Name] = [
            AVAudioSession.routeChangeNotification,
            .AVAudioEngineConfigurationChange,
        ]
        for name in names {
            let observer = center.addObserver(forName: name, object: nil, queue: .main) {
                [weak self] _ in
                MainActor.assumeIsolated {
                    self?.restartAfterSystemChange()
                }
            }
            observers.append(observer)
        }
        let interruption = center.addObserver(
            forName: AVAudioSession.interruptionNotification, object: nil, queue: .main
        ) { [weak self] note in
            let raw = note.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt
            let ended = raw == AVAudioSession.InterruptionType.ended.rawValue
            MainActor.assumeIsolated {
                if ended {
                    self?.restartAfterSystemChange()
                }
            }
        }
        observers.append(interruption)
    }

    private func restartAfterSystemChange() {
        guard current != nil else {
            return
        }
        if let running = engine, running.isRunning {
            running.mainMixerNode.outputVolume = hasHeadphones ? 1 : 0
        } else {
            try? AVAudioSession.sharedInstance().setActive(true)
            try? startEngine()
        }
        onRouteChange?()
    }
}
