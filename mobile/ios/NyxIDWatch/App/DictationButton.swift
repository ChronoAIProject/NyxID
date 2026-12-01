import SwiftUI
import WatchKit

/// The microphone opens the system voice chooser; typing has its own button.
struct DictationButton<Label: View>: View {
  var suggestion = "Tell me more"
  var accessibilityLabel = "Dictate message"
  let onSubmit: (String) -> Void
  @ViewBuilder let label: Label

  @State private var opening = false
  @State private var unavailable = false

  var body: some View {
    Button {
      guard !opening else { return }
      guard let controller = WKApplication.shared().visibleInterfaceController else {
        unavailable = true
        return
      }
      opening = true
      Task { @MainActor in
        defer { opening = false }
        let input = DictationInput(
          stopReply: { ReplySpeaker.shared.stop() },
          present: { suggestions in
            await controller.presentTextInputController(
              withSuggestions: suggestions, allowedInputMode: .plain)
          })
        if let text = await input.dictate(suggestion: suggestion) {
          onSubmit(text)
        }
      }
    } label: {
      label
    }
    .disabled(opening)
    .accessibilityLabel(accessibilityLabel)
    .accessibilityHint("Opens voice input. Choose the microphone to speak.")
    .alert("Couldn't open dictation", isPresented: $unavailable) {
      Button("OK", role: .cancel) {}
    } message: {
      Text("Try again, or use the keyboard button to type.")
    }
  }
}
