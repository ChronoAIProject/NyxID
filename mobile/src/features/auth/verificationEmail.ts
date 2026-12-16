import { z } from "zod";
import { requestJson } from "../../lib/api/http";

export const verificationEmailSchema = z.string().trim().email().max(254);

export async function resendVerificationEmail(
  email: string,
  fromMobile: boolean,
  signal: AbortSignal,
) {
  const normalized = verificationEmailSchema.parse(email);
  const response = await requestJson<unknown>("/auth/resend-verification", {
    method: "POST",
    requiresAuth: false,
    retryOnAuthFailure: false,
    signal,
    body: { email: normalized, from_mobile: fromMobile },
  });
  z.object({ message: z.string() }).parse(response);
}
