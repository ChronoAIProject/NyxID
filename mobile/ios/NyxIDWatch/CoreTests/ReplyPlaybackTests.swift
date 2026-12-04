import Foundation
import XCTest

@testable import NyxIDWatchCore

final class ReplyPlaybackTests: XCTestCase {
  @MainActor
  private final class Audio {
    var events: [String] = []
    var active = false
    var failActivation = false
    lazy var playback = ReplyPlayback<NSObject>(
      activateAudio: {
        if self.failActivation { throw NSError(domain: "test", code: 1) }
        self.active = true
        self.events.append("activate")
      },
      releaseAudio: {
        self.active = false
        self.events.append("release")
      },
      startSpeech: { _ in self.events.append("speak") },
      stopSpeech: { self.events.append("stop") },
      onChange: { self.events.append($0 ? "speaking" : "idle") }
    )
  }

  @MainActor
  func testStoppingSpeechReleasesAudioBeforeDictationOpens() async throws {
    let audio = Audio()
    try audio.playback.speak(NSObject())
    audio.events = []

    audio.playback.stop()
    audio.events.append("open input")

    XCTAssertEqual(audio.events, ["stop", "release", "idle", "open input"])
    XCTAssertFalse(audio.active)
    XCTAssertFalse(audio.playback.isSpeaking)
  }

  @MainActor
  func testFinishingTheCurrentReplyReleasesAudio() async throws {
    let audio = Audio()
    let utterance = NSObject()
    try audio.playback.speak(utterance)
    audio.events = []

    audio.playback.finished(utterance)

    XCTAssertEqual(audio.events, ["release", "idle"])
    XCTAssertFalse(audio.active)
    XCTAssertFalse(audio.playback.isSpeaking)
  }

  @MainActor
  func testReplacingSpeechReleasesThePreviousSessionBeforeStartingAgain() async throws {
    let audio = Audio()
    try audio.playback.speak(NSObject())
    audio.events = []

    try audio.playback.speak(NSObject())

    XCTAssertEqual(audio.events, ["stop", "release", "idle", "activate", "speaking", "speak"])
    XCTAssertTrue(audio.active)
  }

  @MainActor
  func testLateCallbackCannotDeactivateTheNextReply() async throws {
    let audio = Audio()
    let first = NSObject()
    let next = NSObject()
    try audio.playback.speak(first)
    try audio.playback.speak(next)
    audio.events = []

    audio.playback.finished(first)

    XCTAssertTrue(audio.active)
    XCTAssertTrue(audio.playback.isSpeaking)
    XCTAssertTrue(audio.events.isEmpty)
    audio.playback.finished(next)
    XCTAssertEqual(audio.events, ["release", "idle"])
  }

  @MainActor
  func testLateCallbackAfterStoppingDoesNotReleaseDictationAudio() async throws {
    let audio = Audio()
    let utterance = NSObject()
    try audio.playback.speak(utterance)
    audio.playback.stop()
    audio.active = true // The system text-input sheet now owns audio.
    audio.events = []

    audio.playback.finished(utterance)
    audio.playback.stop()

    XCTAssertTrue(audio.active)
    XCTAssertTrue(audio.events.isEmpty)
  }

  @MainActor
  func testActivationFailureDoesNotStartSpeechOrClaimPlayback() async {
    let audio = Audio()
    audio.failActivation = true

    XCTAssertThrowsError(try audio.playback.speak(NSObject()))

    XCTAssertFalse(audio.active)
    XCTAssertFalse(audio.playback.isSpeaking)
    XCTAssertTrue(audio.events.isEmpty)
  }
}
