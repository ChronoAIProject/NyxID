import { z } from "zod";

export const loginSchema = z.object({
  email: z.string().min(1, "Email is required").email("Invalid email address"),
  password: z.string().min(1, "Password is required"),
});

export type LoginFormData = z.infer<typeof loginSchema>;

export const confirmDisplayNameSchema = z.object({
  display_name: z.string()
    .refine((name) => name.trim().length > 0, "Display name is required")
    .refine((name) => new TextEncoder().encode(name).length <= 200, "Display name must be at most 200 UTF-8 bytes"),
});

export const registerSchema = z
  .object({
    // Normalize to the backend's canonical form: trimmed and uppercased.
    // Mirrors `invite_code_service::normalize_code` on the server.
    inviteCode: z
      .string()
      .trim()
      .transform((s) => s.toUpperCase()),
    name: z
      .string()
      .trim()
      .min(1, "Name is required")
      .min(2, "Name must be at least 2 characters")
      .max(200, "Name must be at most 200 characters"),
    email: z
      .string()
      .min(1, "Email is required")
      .email("Invalid email address"),
    password: z
      .string()
      .min(1, "Password is required")
      .min(8, "Password must be at least 8 characters")
      .max(128, "Password must be at most 128 characters")
      .regex(/[A-Z]/, "Password must contain at least one uppercase letter")
      .regex(/[a-z]/, "Password must contain at least one lowercase letter")
      .regex(/[0-9]/, "Password must contain at least one number"),
    confirmPassword: z.string().min(1, "Please confirm your password"),
  })
  .refine((data) => data.password === data.confirmPassword, {
    message: "Passwords do not match",
    path: ["confirmPassword"],
  });

export type RegisterFormData = z.infer<typeof registerSchema>;

export const forgotPasswordSchema = z.object({
  email: z.string().min(1, "Email is required").email("Invalid email address"),
});

export type ForgotPasswordFormData = z.infer<typeof forgotPasswordSchema>;

export const resendVerificationSchema = z.object({
  email: z.string().trim().email("Invalid email address").max(254, "Invalid email address"),
});

export const resetPasswordSchema = z
  .object({
    password: z
      .string()
      .min(1, "Password is required")
      .min(8, "Password must be at least 8 characters")
      .max(128, "Password must be at most 128 characters")
      .regex(/[A-Z]/, "Password must contain at least one uppercase letter")
      .regex(/[a-z]/, "Password must contain at least one lowercase letter")
      .regex(/[0-9]/, "Password must contain at least one number"),
    confirmPassword: z.string().min(1, "Please confirm your password"),
  })
  .refine((data) => data.password === data.confirmPassword, {
    message: "Passwords do not match",
    path: ["confirmPassword"],
  });

export type ResetPasswordFormData = z.infer<typeof resetPasswordSchema>;

export const changePasswordSchema = z
  .object({
    currentPassword: z
      .string()
      .min(1, "Current password is required")
      .refine((value) => new TextEncoder().encode(value).length <= 128, {
        message: "Current password must be at most 128 UTF-8 bytes",
      }),
    newPassword: z
      .string()
      .refine((value) => new TextEncoder().encode(value).length >= 8, {
        message: "Password must be at least 8 UTF-8 bytes",
      })
      .refine((value) => new TextEncoder().encode(value).length <= 128, {
        message: "Password must be at most 128 UTF-8 bytes",
      }),
    confirmNewPassword: z.string().min(1, "Please confirm your new password"),
  })
  .refine((data) => data.newPassword === data.confirmNewPassword, {
    message: "Passwords do not match",
    path: ["confirmNewPassword"],
  });

export type ChangePasswordFormData = z.infer<typeof changePasswordSchema>;


export const mfaVerifySchema = z.object({
  code: z
    .string()
    .min(1, "Code is required")
    .length(6, "Code must be 6 digits")
    .regex(/^\d{6}$/, "Code must be 6 digits"),
});

export type MfaVerifyFormData = z.infer<typeof mfaVerifySchema>;

/** Login only: enrollment still requires a six-digit authenticator code. */
export const mfaLoginCodeSchema = z.string().regex(/^(?:\d{6}|[A-Za-z0-9_-]{8}|[a-fA-F0-9]{32})$/, "Enter a six-digit authenticator code or a recovery code");
export const mfaLoginSchema = z.object({ code: mfaLoginCodeSchema });
