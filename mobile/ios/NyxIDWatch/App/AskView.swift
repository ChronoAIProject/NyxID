import SwiftUI

/// Choose Voice or Dictation and ask an agent. The question goes to the agent's
/// own thread, or to a new one (`fresh`), and the chat opens to follow it.
struct AskView: View {
  let agentId: String?
  var fresh = false

  @Environment(WatchAppModel.self) private var model
  @State private var selectedId: String?
  @State private var choosingAgent = false

  private var agent: AgentSummary? {
    model.agent(id: selectedId ?? agentId) ?? model.nyxBot
  }

  var body: some View {
    @Bindable var model = model
    ScrollView {
      VStack(spacing: 12) {
        WatchInputModePicker(selection: $model.inputMode)
        DictationButton(
          suggestion: suggestion,
          accessibilityLabel: model.inputMode == .voice ? "Speak a question" : "Dictate a message",
          onSubmit: send
        ) {
          WatchMicrophoneLabel(mode: model.inputMode)
            .padding(8)
        }
        .buttonStyle(.plain)
        Text(model.inputMode == .voice ? "Speak, then hear the reply" : "Dictate a text message")
          .font(.footnote)
          .foregroundStyle(.secondary)
          .multilineTextAlignment(.center)
        HStack(spacing: 6) {
          Button(suggestion) {
            send(suggestion)
          }
          .buttonStyle(PillButtonStyle())
          TextFieldLink(prompt: Text("Ask \(agent?.label ?? "")")) {
            Image(systemName: "keyboard")
          } onSubmit: { text in
            send(text)
          }
          .buttonStyle(TextInputButtonStyle(circle: CircleButtonStyle(size: 32)))
          .accessibilityLabel("Type instead")
        }
      }
      .padding(.horizontal, 2)
      .padding(.vertical, 8)
    }
    .topBar(minimumTitleWidth: 72) {
      Button {
        choosingAgent = true
      } label: {
        HStack(spacing: 2) {
          Text(agent?.label ?? "Agent")
            .font(.caption2.weight(.semibold))
            .lineLimit(1)
            .minimumScaleFactor(0.75)
          Image(systemName: "chevron.down")
            .font(.system(size: 8, weight: .bold))
            .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 4)
        .padding(.vertical, 6)
        .background(Capsule().fill(Color.nyxSurface))
      }
      .buttonStyle(.plain)
      .accessibilityLabel("Talking to \(agent?.label ?? "an agent"). Change")
    }
    .sheet(isPresented: $choosingAgent) {
      AgentPicker(selectedId: agent?.id) { picked in
        selectedId = picked
        choosingAgent = false
      }
    }
  }

  /// One ready-made question.
  private var suggestion: String {
    agent?.isNyxBot == false ? "What's new?" : "Plan my day"
  }

  private func send(_ raw: String) {
    let text = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !text.isEmpty, let agent else { return }
    model.openChat(model.chatTarget(for: agent, firstMessage: text, fresh: fresh))
  }
}

private struct AgentPicker: View {
  let selectedId: String?
  let pick: (String) -> Void
  @Environment(WatchAppModel.self) private var model

  var body: some View {
    List(model.agents) { agent in
      Button {
        pick(agent.id)
      } label: {
        ListRow(title: agent.label, subtitle: agent.id == selectedId ? "Talking now" : agent.tagline) {
          AgentBadge(id: agent.id, name: agent.label, isNyxBot: agent.isNyxBot)
        }
      }
    }
  }
}
