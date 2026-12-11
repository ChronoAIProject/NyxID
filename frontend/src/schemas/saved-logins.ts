import { z } from "zod";
export const SAVED_LOGIN_RESIDUAL =
  "A website that deliberately writes a password back into its page as ordinary text could make it visible on screen; use owner takeover for your most sensitive accounts.";
export const exactHttpsOrigin = z.string().refine((value) => {
  try {
    const url = new URL(value);
    return (
      url.protocol === "https:" &&
      url.origin === value &&
      !url.username &&
      !url.password &&
      !url.hostname.includes("*")
    );
  } catch {
    return false;
  }
}, "Use an exact HTTPS origin, such as https://github.com, with no path or wildcard");
export const savedLoginSchema = z.object({
  label: z.string().trim().min(1).max(100),
  allowed_origins: z.array(exactHttpsOrigin).min(1).max(16),
  username: z.string().min(1).max(1024),
  password: z.string().max(16384),
  totp_secret: z.string().max(4096),
  confirm_each_sign_in: z.boolean(),
});
export type SavedLoginInput = z.infer<typeof savedLoginSchema>;
export const savedLoginMetadataSchema = z.object({
  id: z.string().min(1),
  owner_id: z.string().min(1),
  label: z.string(),
  allowed_origins: z.array(z.string()),
  username_hint: z.string(),
  has_password: z.boolean(),
  has_totp: z.boolean(),
  confirm_each_sign_in: z.boolean(),
  created_at: z.string(),
  updated_at: z.string(),
  last_used_at: z.string().nullable(),
});
export type SavedLogin = z.infer<typeof savedLoginMetadataSchema>;
