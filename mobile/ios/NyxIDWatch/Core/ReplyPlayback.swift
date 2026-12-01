import Foundation

/// Owns reply playback until it finishes or yields the audio session to input.
/// The injected actions keep the lifecycle testable without audio hardware.
@MainActor
final class ReplyPlayback<Utterance: AnyObject> {
  private var current: Utterance?
  private let activateAudio: () throws -> Void
  private let releaseAudio: () -> Void
  private let startSpeech: (Utterance) -> Void
  private let stopSpeech: () -> Void
  private let onChange: (Bool) -> Void

  var isSpeaking: Bool { current != nil }

  init(
    activateAudio: @escaping () throws -> Void,
    releaseAudio: @escaping () -> Void,
    startSpeech: @escaping (Utterance) -> Void,
    stopSpeech: @escaping () -> Void,
    onChange: @escaping (Bool) -> Void
  ) {
    self.activateAudio = activateAudio
    self.releaseAudio = releaseAudio
    self.startSpeech = startSpeech
    self.stopSpeech = stopSpeech
    self.onChange = onChange
  }

  func speak(_ utterance: Utterance) throws {
    stop()
    try activateAudio()
    current = utterance
    onChange(true)
    startSpeech(utterance)
  }

  func stop() {
    guard current != nil else { return }
    // Invalidate before stopping: a cancellation callback may arrive later.
    current = nil
    stopSpeech()
    releaseAudio()
    onChange(false)
  }

  func finished(_ utterance: Utterance) {
    guard current === utterance else { return }
    current = nil
    releaseAudio()
    onChange(false)
  }
}
