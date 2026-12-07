import { parseAutomationSearch } from "@/lib/automation-search";

export type MachineDetailSection = "overview" | "access" | "activity" | "settings";

export function parseMachinesSearch(search: Record<string, unknown>): {
  tab?: "logins";
  login?: string;
  machine?: string;
  operation?: string;
  confirmation?: string;
  section?: MachineDetailSection;
} {
  return {
    tab: search.tab === "logins" ? ("logins" as const) : undefined,
    ...(search.tab === "logins" &&
    typeof search.login === "string" &&
    /^[a-zA-Z0-9-]{1,128}$/.test(search.login)
      ? { login: search.login }
      : {}),
    ...((search.section === "access" || search.section === "activity" || search.section === "settings")
      ? { section: search.section } : {}),
    ...(typeof search.machine === "string" &&
    /^[a-zA-Z0-9-]{1,128}$/.test(search.machine)
      ? { machine: search.machine }
      : {}),
    ...(typeof search.operation === "string" &&
    /^[a-zA-Z0-9-]{1,128}$/.test(search.operation)
      ? { operation: search.operation }
      : {}),
    ...(typeof search.confirmation === "string" &&
    /^[a-zA-Z0-9-]{1,128}$/.test(search.confirmation)
      ? { confirmation: search.confirmation }
      : {}),
  };
}

export function parseMachineSetupSearch(search: Record<string, unknown>): {
  setup?: string;
  where?: "hosted" | "this_computer" | "vm" | "docker";
} {
  return {
    setup: parseAutomationSearch(search).setup,
    where:
      search.where === "hosted" ||
      search.where === "this_computer" ||
      search.where === "vm" ||
      search.where === "docker"
        ? search.where
        : undefined,
  };
}

export function parseMachinePairSearch(search: Record<string, unknown>): {
  code?: string;
} {
  return {
    code:
      typeof search.code === "string" && /^[a-z0-9 -]{1,20}$/i.test(search.code)
        ? search.code
        : undefined,
  };
}

export function parseMachineDesktopSearch(search: Record<string, unknown>): {
  conversation_id?: string;
  display?: "secure" | "dev";
  context_id?: string;
} {
  return {
    display: search.display === "dev" ? "dev" : undefined,
    conversation_id:
      typeof search.conversation_id === "string" &&
      search.conversation_id.length <= 128
        ? search.conversation_id
        : undefined,
    context_id:
      typeof search.context_id === "string" &&
      /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(search.context_id)
        ? search.context_id
        : undefined,
  };
}
