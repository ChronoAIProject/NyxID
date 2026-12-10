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
  const normalizedEmail = email.trim().toLowerCase();
  const recipient = useRef({ email: normalizedEmail, version: 0 });
  if (recipient.current.email !== normalizedEmail) {
    recipient.current = {
      email: normalizedEmail,
      version: recipient.current.version + 1,
    };
  }
  const recipientVersion = recipient.current.version;
  const active = useRef<AbortController | null>(null);
  const [pending, setPending] = useState(false);
  const [feedback, setFeedback] = useState<{
    message: string;
    error: boolean;
    recipientVersion: number;
  }>();
  useEffect(() => () => active.current?.abort(), []);
  useEffect(() => {
    active.current?.abort();
    active.current = null;
    setPending(false);
  }, [recipientVersion]);

  async function resend() {
    if (
      disabled ||
      !isConnected ||
      active.current ||
      recipientVersion !== recipient.current.version
    )
      return;
    if (!verificationEmailSchema.safeParse(email).success) {
      setFeedback({
        message: "Enter a valid email address.",
        error: true,
        recipientVersion,
      });
      return;
    }
    const controller = new AbortController();
    const epoch = getAuthEpoch();
    const current = () =>
      !controller.signal.aborted &&
      epoch === getAuthEpoch() &&
      recipientVersion === recipient.current.version;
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
          recipientVersion,
          message:
            "If this account needs verification, a new link will be sent. Check your inbox.",
          error: false,
        });
    } catch (error) {
      if (current())
        setFeedback({
          recipientVersion,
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
  const currentFeedback =
    feedback?.recipientVersion === recipientVersion ? feedback : undefined;
  return (
    <>
      {settings ? (
        <SettingsRow {...props} tone="action" />
      ) : (
        <PrimaryButton {...props} kind="ghost" />
      )}
      {currentFeedback && (
        <Notice
          tone={currentFeedback.error ? "error" : "info"}
          message={translateApp(currentFeedback.message)}
        />
      )}
    </>
  );
}
