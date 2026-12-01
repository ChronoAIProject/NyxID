import AVFoundation
import Foundation

/// Reads agent replies aloud with the watch's built-in speech voices.
@MainActor
final class ReplySpeaker: NSObject, AVSpeechSynthesizerDelegate {
  static let shared = ReplySpeaker()

  private let synthesizer = AVSpeechSynthesizer()
  var isSpeaking: Bool { playback.isSpeaking }
  var onChange: ((Bool) -> Void)?

  private lazy var playback = ReplyPlayback<AVSpeechUtterance>(
    activateAudio: {
      let session = AVAudioSession.sharedInstance()
      try session.setCategory(.playback, mode: .voicePrompt, options: [.duckOthers])
      try session.setActive(true)
    },
    releaseAudio: {
      try? AVAudioSession.sharedInstance().setActive(false, options: .notifyOthersOnDeactivation)
    },
    startSpeech: { [unowned self] in self.synthesizer.speak($0) },
    stopSpeech: { [unowned self] in self.synthesizer.stopSpeaking(at: .immediate) },
    onChange: { [weak self] in self?.onChange?($0) }
  )

  override init() {
    super.init()
    synthesizer.delegate = self
  }

  /// Background automatic replies require headphones. Foreground Voice mode
  /// and the explicit speaker button can use the watch's speaker too.
  static var headphonesConnected: Bool {
    let headphones: Set<AVAudioSession.Port> = [.bluetoothA2DP, .bluetoothLE, .bluetoothHFP, .headphones, .airPlay]
    return AVAudioSession.sharedInstance().currentRoute.outputs.contains { headphones.contains($0.portType) }
  }

  func speak(_ text: String) {
    let spoken = SpokenText.prepare(text)
    guard !spoken.isEmpty else { return }
    let utterance = AVSpeechUtterance(string: spoken)
    utterance.rate = AVSpeechUtteranceDefaultSpeechRate
    try? playback.speak(utterance)
  }

  func stop() {
    playback.stop()
  }

  nonisolated func speechSynthesizer(
    _ synthesizer: AVSpeechSynthesizer, didFinish utterance: AVSpeechUtterance
  ) {
    Task { @MainActor in
      self.playback.finished(utterance)
    }
  }

  nonisolated func speechSynthesizer(
    _ synthesizer: AVSpeechSynthesizer, didCancel utterance: AVSpeechUtterance
  ) {
    Task { @MainActor in self.playback.finished(utterance) }
  }
}
