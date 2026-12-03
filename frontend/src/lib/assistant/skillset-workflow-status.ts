import type { ChatMessage } from "./chat-types";

export function skillsetWorkflowState(launch: string, messages: readonly ChatMessage[], working: boolean) {
  if (working) return "working";
  if (launch === "queued") return "queued";
  if (launch === "cancelled") return "cancelled";
  if (launch === "unavailable") return "unavailable";
  const firstEvent = messages.find((message) => message.role === "event");
  const opening = firstEvent?.content.includes("Started a skill from the NyxBot template gallery.") ? firstEvent.turnId : undefined;
  const replies = [...messages].reverse().filter((message) => message.role === "assistant");
  const openingReply = opening ? replies.find((message) => message.turnId === opening) : undefined;
  if (openingReply?.status === "stopped" || openingReply?.errorCode === "cancelled") return "cancelled";
  if (replies[0]?.status === "error" && replies[0].errorCode !== "cancelled") return "failed";
  return "waiting";
}
