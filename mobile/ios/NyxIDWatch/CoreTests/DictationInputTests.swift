import Foundation
import XCTest

@testable import NyxIDWatchCore

final class DictationInputTests: XCTestCase {
  @MainActor
  func testMicUsesTheChooserAndReleasesReplyAudioBeforePresentation() async {
    var events: [String] = []
    let input = DictationInput(
      stopReply: { events.append("stop reply") },
      present: { suggestions in
        XCTAssertEqual(events, ["stop reply"])
        XCTAssertEqual(suggestions, ["Plan my day"])
        events.append("show voice chooser")
        return ["  How is my day looking?\n"]
      })

    let text = await input.dictate(suggestion: "Plan my day")

    XCTAssertEqual(text, "How is my day looking?")
    XCTAssertEqual(events, ["stop reply", "show voice chooser"])
    XCTAssertFalse(input.isPresenting)
  }

  @MainActor
  func testMissingSuggestionCannotFallBackToTheKeyboard() async {
    let input = DictationInput(stopReply: {}, present: { suggestions in
      XCTAssertEqual(suggestions, ["What's new?"])
      return nil
    })

    let text = await input.dictate(suggestion: " \n")

    XCTAssertNil(text)
  }

  @MainActor
  func testCancelAndEmptyInputDoNotSubmitAMessage() async {
    for results: [Any]? in [nil, [], [" \n"], [42]] {
      let input = DictationInput(stopReply: {}, present: { _ in results })

      let text = await input.dictate(suggestion: "Tell me more")

      XCTAssertNil(text)
      XCTAssertFalse(input.isPresenting)
    }
  }

  @MainActor
  func testRepeatedActivationDoesNotOpenASecondInputController() async {
    var complete: CheckedContinuation<[Any]?, Never>?
    var presentations = 0
    let input = DictationInput(stopReply: {}, present: { _ in
      presentations += 1
      return await withCheckedContinuation { complete = $0 }
    })
    let first = Task { await input.dictate(suggestion: "What's new?") }
    for _ in 0..<100 where complete == nil { await Task.yield() }
    guard let complete else {
      first.cancel()
      return XCTFail("The input controller was not presented")
    }

    let duplicate = await input.dictate(suggestion: "What's new?")

    XCTAssertNil(duplicate)
    XCTAssertEqual(presentations, 1)
    complete.resume(returning: ["Hello"])
    let text = await first.value
    XCTAssertEqual(text, "Hello")
    XCTAssertFalse(input.isPresenting)
  }
}
