import { z } from "zod";

const snapshotSchema = z.object({
  version: z.literal(1),
  runtime_id: z.string().min(1).max(128).regex(/^[a-zA-Z0-9_-]+$/),
  session_id: z.uuid(),
  delivery_state: z.enum(["confirmed", "in_flight", "uncertain"]),
});

type Snapshot = z.infer<typeof snapshotSchema>;

export type DeliveryHold =
  | { readonly kind: "checking"; readonly runtimeId: string }
  | { readonly kind: "restart"; readonly runtimeId?: string };

export function readDeliverySnapshot(
  value: unknown,
  session: string,
  runtimeId?: string,
): Snapshot | undefined {
  const { data } = snapshotSchema.safeParse(value);
  if (
    data?.session_id === session &&
    (runtimeId === undefined || data.runtime_id === runtimeId)
  ) return data;
}

type DeliveryObservation =
  | { readonly kind: "admission" | "status"; readonly snapshot: Snapshot }
  | {
      readonly kind: "refusal";
      readonly snapshot?: Snapshot;
      readonly runtimeId?: string;
    };

export function reduceDelivery(
  hold: DeliveryHold | undefined,
  event: DeliveryObservation,
): DeliveryHold | undefined {
  const { snapshot } = event;
  const replaced = event.kind === "admission" && hold?.runtimeId !== undefined
    && event.snapshot.runtime_id !== hold.runtimeId;
  if (
    hold?.kind === "restart" && !replaced
  ) {
    if (!hold.runtimeId && snapshot?.delivery_state === "uncertain") {
      return { kind: "restart", runtimeId: snapshot.runtime_id };
    }
    return hold;
  }

  if (snapshot?.delivery_state === "uncertain") {
    return { kind: "restart", runtimeId: snapshot.runtime_id };
  }
  if (event.kind === "refusal") {
    if (snapshot?.delivery_state === "in_flight") {
      return { kind: "checking", runtimeId: snapshot.runtime_id };
    }
    if (!snapshot) return { kind: "restart", runtimeId: event.runtimeId };
  }
  if (snapshot?.delivery_state === "confirmed" || replaced) return;
  return hold;
}

const controlWaitSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("lease_active"), retry_after_ms: z.int().nonnegative() }),
  z.object({ kind: z.literal("none") }),
  z.object({ kind: z.literal("unavailable") }),
]);

export type ControlWait =
  | { readonly kind: "lease_active"; readonly until: number }
  | { readonly kind: "none" | "unavailable" };

export function readControlWait(value: unknown, now: number): ControlWait | undefined {
  const { data } = controlWaitSchema.safeParse(value);
  if (!data) return;
  if (data.kind !== "lease_active") return data;
  return { kind: data.kind, until: now + Math.min(data.retry_after_ms, 40_000) };
}

export function remainingControlSeconds(until: number, now: number): number {
  return Math.max(0, Math.ceil((until - now) / 1_000));
}

export function controlRefusal(message: Record<string, unknown>) {
  switch (message.code) {
    case "input_delivery_uncertain":
    case "desktop_control_lease_active":
      return message.code;
  }
}

const recoveryEnvelope = z.object({ input_recovery: z.unknown() });
const activityHeaderBytes = 30;
const decoder = new TextDecoder();

export function readRefusalRecovery(validatedRefusal: ArrayBuffer): unknown {
  try {
    const payload: unknown = JSON.parse(decoder.decode(new Uint8Array(validatedRefusal, activityHeaderBytes)));
    return recoveryEnvelope.safeParse(payload).data?.input_recovery;
  } catch {
    return;
  }
}
