import { useEffect, useRef, useState } from "react";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { translateApp } from "../../i18n/appTranslation";
import { PrimaryButton } from "../../components/PrimaryButton";
import { SettingsRow } from "../../components/settings/SettingsList";
import { Notice } from "../../components/workspace/WorkspaceUI";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { NYXID_APP_SCHEME } from "../../lib/env";
import { isApiError } from "../../lib/api/ApiError";
import {
  resendVerificationEmail,
  verificationEmailSchema,
} from "./verificationEmail";

export function ResendVerificationEmail({
  email,
  disabled = false,
  settings = false,
}: {
  email: string;
  disabled?: boolean;
  settings?: boolean;
}) {
  useAppLanguage();
  const { isConnected } = useNetworkStatus();
  const active = useRef<AbortController | null>(null);
  const [pending, setPending] = useState(false);
  const [feedback, setFeedback] = useState<{
    message: string;
    error: boolean;
  }>();
  useEffect(() => () => active.current?.abort(), []);

  async function resend() {
    if (disabled || !isConnected || active.current) return;
    if (!verificationEmailSchema.safeParse(email).success) {
      setFeedback({ message: "Enter a valid email address.", error: true });
      return;
    }
    const controller = new AbortController();
    const epoch = getAuthEpoch();
    const current = () =>
      !controller.signal.aborted && epoch === getAuthEpoch();
    active.current = controller;
    setPending(true);
    setFeedback(undefined);
    try {
      await resendVerificationEmail(
        email,
        NYXID_APP_SCHEME === "nyxid",
        controller.signal,
      );
      if (current())
        setFeedback({
          message:
            "If this account needs verification, a new link will be sent. Check your inbox.",
          error: false,
        });
    } catch (error) {
      if (current())
        setFeedback({
          message:
            isApiError(error) && error.statusCode === 429
              ? "Please wait before requesting another verification email."
              : "Could not request a verification email. Please try again.",
          error: true,
        });
    } finally {
      if (active.current === controller) active.current = null;
      if (!controller.signal.aborted) setPending(false);
    }
  }

  const props = {
    label: translateApp("Resend verification email"),
    disabled: disabled || pending || !isConnected,
    onPress: () => void resend(),
  };
  return (
    <>
      {settings ? (
        <SettingsRow {...props} tone="action" />
      ) : (
        <PrimaryButton {...props} kind="ghost" />
      )}
      {feedback && (
        <Notice
          tone={feedback.error ? "error" : "info"}
          message={translateApp(feedback.message)}
        />
      )}
    </>
  );
}
