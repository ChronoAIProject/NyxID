import { ApiError } from "@/lib/api-client";
import { translateUi } from "@/i18n/use-ui-translation";

export function generatedAttachmentExpired(source?: string): string {
  return source === "cma"
    ? translateUi("This CMA file copy has expired. Ask the agent to deliver the existing saved worker file again, if it is still available.")
    : translateUi("This generated file has expired. Ask for a new result to generate it again.");
}

export function attachmentFailure(error: unknown, source?: string): string {
  if (error instanceof ApiError) {
    if (error.errorCode === 12101 || error.status === 410)
      return generatedAttachmentExpired(source);
    if (error.status === 401 || error.status === 403)
      return translateUi("You are not authorized to read this attachment. Sign in as its owner.");
    if (error.status === 404)
      return translateUi("This attachment was not found in this conversation.");
  }
  return translateUi("The attachment could not be loaded. Try loading it again.");
}
