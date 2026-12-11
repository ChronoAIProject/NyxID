// Matches HEARTBEAT_SECONDS in backend/src/models/assistant_voice_session.rs.
// The server measures persisted heartbeats. Clients only observe local sends.
export const voiceHeartbeatWindowMs = 30_000;
export const openAIControlRetryDelaysMs = [1_000, 2_000, 3_000, 4_000, 5_000, 6_000] as const;

type VoiceSessionVersion = {
  id: string;
  generation: number;
  control_revision: number;
};

export function isCurrentVoiceSession(
  next: VoiceSessionVersion,
  current: VoiceSessionVersion,
) {
  return (
    next.id === current.id &&
    (next.generation > current.generation ||
      (next.generation === current.generation &&
        next.control_revision >= current.control_revision))
  );
}
