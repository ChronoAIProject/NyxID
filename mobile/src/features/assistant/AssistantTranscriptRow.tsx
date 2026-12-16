import { memo, type ReactNode } from "react";
import { View } from "react-native";
import type { AssistantLiveReply } from "./assistantStream";
import type { AssistantConversation } from "./assistantTypes";
import type { GroupedVoiceMessage } from "./voice/voiceMessageGroups";

export type TranscriptMessage = GroupedVoiceMessage & {
  renderKey?: string;
  optimisticUser?: true;
  active?: {
    settled?: boolean;
    turn?: NonNullable<AssistantConversation["active_turn"]>;
    live?: AssistantLiveReply;
    pendingApproval: boolean;
    interrupted: boolean;
  };
};

export const AssistantTranscriptRow = memo(function AssistantTranscriptRow({
  item, previous, retryText, retryDisabled, checkDisabled, render, rowKey, register,
}: {
  item: TranscriptMessage;
  rowKey?: string;
  register?: (rowKey: string, view: View | null) => void;
  previous?: TranscriptMessage;
  retryText?: string;
  retryDisabled: boolean;
  checkDisabled: boolean;
  render: (item: TranscriptMessage, previous: TranscriptMessage | undefined, retryText: string | undefined, retryDisabled: boolean, checkDisabled: boolean) => ReactNode;
}) {
  const content = render(item, previous, retryText, retryDisabled, checkDisabled);
  if (!rowKey || !register) return content;
  return (
    <View ref={(view) => { register(rowKey, view); }} collapsable={false}>
      {content}
    </View>
  );
});
