import { translateUi } from "@/i18n/use-ui-translation";
import type { Item } from "@/schemas/assistant_workspaces";

export function failureMessage(failure: NonNullable<Item["failure"]>) {
  if (failure.code === "delivery_timeout")
    return translateUi("The organization agent could not deliver its result within 24 hours. Check the agent’s settings before starting again.");
  switch (failure.message) {
    case "The agent could not provide the requested result fields.": return translateUi("The agent could not provide the requested result fields. Check the required fields and try again.");
    case "This work needed confirmation. The action was not taken.": return translateUi("This work needed confirmation. The action was not taken. Review the work details before starting again.");
    case "This work reached its time limit.": return translateUi("This work reached its time limit. Check the progress before trying again.");
    case "This work could not be completed safely.": return translateUi("This work could not be completed safely. Check the instructions and agent permissions before trying again.");
    default: return failure.message;
  }
}
