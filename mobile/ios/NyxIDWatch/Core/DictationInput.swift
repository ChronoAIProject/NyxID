import Foundation

/// Runs system dictation separately from the keyboard's TextFieldLink.
@MainActor
final class DictationInput {
  typealias Presenter = @MainActor ([String]) async -> [Any]?

  private let stopReply: () -> Void
  private let present: Presenter
  private(set) var isPresenting = false

  init(stopReply: @escaping () -> Void, present: @escaping Presenter) {
    self.stopReply = stopReply
    self.present = present
  }

  func dictate(suggestion: String) async -> String? {
    guard !isPresenting else { return nil }
    isPresenting = true
    defer { isPresenting = false }
    stopReply()
    // Nil/empty suggestions let modern watchOS open the keyboard directly.
    // One real suggestion preserves the chooser's explicit microphone option.
    let question = suggestion.trimmingCharacters(in: .whitespacesAndNewlines)
    let suggestions = [question.isEmpty ? "What's new?" : question]
    let results = await present(suggestions)
    guard !Task.isCancelled else { return nil }
    guard let text = results?.first as? String else { return nil }
    let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? nil : trimmed
  }
}
