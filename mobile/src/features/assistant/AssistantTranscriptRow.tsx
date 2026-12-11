import { memo, type ReactNode } from "react";
import type { AssistantLiveReply } from "./assistantStream";
import type { AssistantConversation } from "./assistantTypes";
import type { GroupedVoiceMessage } from "./voice/voiceMessageGroups";

export type TranscriptMessage = GroupedVoiceMessage & {
  renderKey?: string;
  optimisticUser?: true;
  active?: {
    turn?: NonNullable<AssistantConversation["active_turn"]>;
    live?: AssistantLiveReply;
    pendingApproval: boolean;
    interrupted: boolean;
  };
};

export const AssistantTranscriptRow = memo(function AssistantTranscriptRow({
  item, previous, retryText, retryDisabled, checkDisabled, render,
}: {
  item: TranscriptMessage;
  previous?: TranscriptMessage;
  retryText?: string;
  retryDisabled: boolean;
  checkDisabled: boolean;
  render: (item: TranscriptMessage, previous: TranscriptMessage | undefined, retryText: string | undefined, retryDisabled: boolean, checkDisabled: boolean) => ReactNode;
}) {
  return render(item, previous, retryText, retryDisabled, checkDisabled);
});
