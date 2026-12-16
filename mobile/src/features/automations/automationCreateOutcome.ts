import { isApiError } from "../../lib/api/ApiError";

export const UNCERTAIN_AUTOMATION_CREATE =
  "Creation may have completed. Review your automations before creating another. If webhook credentials were lost, rotate them in Studio.";

/** A proxy error or a failed response read does not prove the insert failed. */
export function isConfirmedCreateRefusal(cause: unknown): boolean {
  return (
    isApiError(cause) &&
    cause.hasErrorEnvelope &&
    [400, 401, 403, 404, 409, 413, 422, 429].includes(cause.statusCode)
  );
}
