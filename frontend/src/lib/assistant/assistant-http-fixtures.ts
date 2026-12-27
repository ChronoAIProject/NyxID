import { NyxAgentHttpFixtures } from "@/lib/assistant/nyxagent-http-fixtures";
import type { AssistantHttpMockHandler } from "@/lib/assistant/assistant-http";
import { useAssistantMockScenariosStore } from "@/stores/assistant-mock-scenarios-store";

export interface AssistantHttpFixtureFaults {
  readonly nyxagentEnabled?: boolean;
  readonly notificationsEnabled?: boolean;
  /** Enable the existing voice feature for the mock user's composer preview. */
  readonly voiceEnabled?: boolean;
  /** Enable internal model and reasoning controls for this mock user. */
  readonly modelControlsEnabled?: boolean;
  /** Serve NyxAgent's live change stream (otherwise it answers 404). */
  readonly nyxagentLive?: boolean;
  readonly progressStallMs?: number;
  /** NyxAgent fixture: the partial text streamed before a reply settles. */
  readonly partialText?: string;
  /** NyxAgent fixture: store decision continuations with `continuation_of`, as the server does. */
  readonly markContinuations?: boolean;
}

interface AssistantHttpFixtureGlobals {
  __nyxidAssistantHttpFaults?: AssistantHttpFixtureFaults;
  __nyxidAssistantHttpFixtureWorld?: AssistantHttpFixtureWorld;
}

declare global {
  var __nyxidAssistantHttpFaults: AssistantHttpFixtureFaults | undefined;
  var __nyxidAssistantHttpFixtureWorld: AssistantHttpFixtureWorld | undefined;
}

export class AssistantHttpFixtureWorld {
  private readonly nyxagent = new NyxAgentHttpFixtures();
  readonly handler: AssistantHttpMockHandler = this.nyxagent.handler;
}

export function installAssistantHttpFixtures(): AssistantHttpFixtureWorld {
  const globals = globalThis as typeof globalThis & AssistantHttpFixtureGlobals;
  if (!globals.__nyxidAssistantHttpFixtureWorld && new URLSearchParams(window.location.search).get("mock") === "1") {
    useAssistantMockScenariosStore.getState().setEnabled(true);
  }
  const world =
    globals.__nyxidAssistantHttpFixtureWorld ?? new AssistantHttpFixtureWorld();
  globals.__nyxidAssistantHttpFixtureWorld = world;
  globalThis.__nyxidAssistantHttpMock = world.handler;
  useAssistantMockScenariosStore.getState().setEngineState("ready");
  return world;
}
