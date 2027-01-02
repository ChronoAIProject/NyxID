import { useAppLanguage } from "../../i18n/LanguageProvider";
import { translateApp, appLocale } from "../../i18n/appTranslation";
import { useState, type ReactNode } from "react";
import { Pressable, StyleSheet, View } from "react-native";
import * as Clipboard from "expo-clipboard";
import { ArrowUpRight, ChevronDown, ChevronUp, CircleAlert } from "lucide-react-native";
import { Label } from "../../components/workspace/WorkspaceUI";
import { FirstLineIcon } from "../../components/workspace/FirstLineIcon";
import { useTheme } from "../../theme/ThemeContext";
import { TOUCH_TARGET, fonts } from "../../theme/designTokens";
import type { AssistantMessage } from "./assistantTypes";
import { provenHarmless } from "./assistantState";
import {
  diagnosticId,
  formatCapacityWait,
  recoveryReason,
  steeringNotice,
  storedError,
} from "./assistantTurnPresentation";

const ERROR_LINE = 19;

export function AssistantMessageNotices({
  message,
  onOpenBilling,
}: {
  message: AssistantMessage;
  onOpenBilling: () => void;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  const [details, setDetails] = useState(false);
  const [review, setReview] = useState(false);
  const [copied, setCopied] = useState<string>();
  const error =
    message.status === "failed" && message.error_code !== "cancelled";
  const detail = message.error_detail;
  const recovery = message.recovery;
  const failure = message.turn_metadata?.failure_reason;
  const billingCodes = [
    "insufficient_credits",
    "wallet_suspended",
    "plan_entitlement_required",
  ];
  async function copy(text: string, success: string) {
    try {
      await Clipboard.setStringAsync(text);
      setCopied(success);
    } catch {
      setCopied(translateApp("Copy failed. Select the text above."));
    }
  }
  return (
    <View style={styles.container}>
      {message.steering ? (
        <Label muted>{translateApp("Steering · {{code}}", { code: steeringNotice(message.steering.code, message.steering.outcome) })}
        </Label>
      ) : null}
      {message.error_code === "cancelled" ? (
        <Label
          accessibilityRole="text"
          accessibilityLabel={translateApp("Turn stopped")}
          accessibilityLiveRegion="polite"
          muted
        >
          {translateApp("Stopped")}
        </Label>
      ) : null}
      {error ? (
        // One compact line instead of a full-width alert box.
        <View
          accessibilityRole="alert"
          style={[styles.error, { backgroundColor: colors.dangerSoftBg }]}
        >
          <FirstLineIcon lineHeight={ERROR_LINE} maxFontScale={1.4}>
            <CircleAlert size={15} color={colors.danger} />
          </FirstLineIcon>
          <Label
            maxFontSizeMultiplier={1.4}
            style={[styles.errorText, { color: colors.danger }]}
          >
            {storedError(message.error_code, detail?.capacity_wait_ms, provenHarmless(message))}
          </Label>
        </View>
      ) : null}
      {error &&
      (billingCodes.includes(message.error_code ?? "") || detail) ? (
        <View style={styles.actions}>
          {billingCodes.includes(message.error_code ?? "") ? (
            <QuietButton label={translateApp("Usage & credits")}
              opens onPress={onOpenBilling} />
          ) : null}
          {detail ? (
            <QuietButton
              label={details ? translateApp("Hide details") : translateApp("Details")
              }
              expanded={details}
              onPress={() => setDetails((value) => !value)}
            />
          ) : null}
        </View>
      ) : null}
      {error && detail ? (
        <>
          {details ? (
            <View style={[styles.details, { borderColor: colors.border }]}>
              {failure?.source === "nyxid" &&
              failure.code === "guest_model_route_required" ? (
                <Label muted>
                  {translateApp(
                    "Send one message to this agent as its owner using its configured provider to record the route for guest replies.",
                  )}
                </Label>
              ) : null}
              <Label selectable muted mono>
                {[
                  detail.attempts != null
                    ? translateApp("attempts: {{count}}", {
                        count: detail.attempts,
                      })
                    : null,
                  detail.capacity_wait_ms
                    ? translateApp("capacity: waited {{duration}} for capacity", {
                        duration: formatCapacityWait(detail.capacity_wait_ms),
                      })
                    : null,
                  translateApp("stage: {{details}}", { details: detail.stage}),
                  failure
                    ? translateApp("cause: {{code}}", {
                        code: [failure.source, failure.stage, failure.code, failure.http_status != null ? `HTTP ${failure.http_status}` : null, failure.nyxid_error_code != null ? `NyxID ${failure.nyxid_error_code}` : null].filter(Boolean).join(" / "),
                      })
                    : null,
                  detail.http_status != null
                    ? translateApp("http: {{code}}", {
                        code: detail.http_status,
                      })
                    : null,
                  message.upstream_error_code
                    ? translateApp("upstream: {{code}}", {
                        code: message.upstream_error_code,
                      })
                    : null,
                  translateApp("turn: {{details}}", { details: detail.turn_id }),
                  detail.response_id ? translateApp("response: {{details}}", {
                        details: detail.response_id,
                      })
                    : null,
                  detail.upstream_request_id
                    ? translateApp("request: {{details}}", {
                        details: detail.upstream_request_id,
                      })
                    : null,
                  translateApp("continuations: {{count}}", {
                    count: detail.continuations,
                  }),
                  translateApp("at: {{date}}", {
                    date: new Date(detail.occurred_at).toLocaleString(
                      appLocale(),
                    ),
                  }),
                ]
                  .filter(Boolean)
                  .join("\n")}
              </Label>
              <QuietButton
                label={translateApp("Copy diagnostic ID")}
                onPress={() =>
                  void copy(diagnosticId(message),
                    translateApp("Diagnostic ID copied."),
                  )
                }
              />
            </View>
          ) : null}
        </>
      ) : null}
      {error && recovery?.status === "review" ? (
        <>
          <Label muted>{recoveryReason(recovery.reason)}</Label>
          {recovery.text != null ? (
            <>
              <QuietButton
                label={translateApp("Review request")}
                expanded={review}
                onPress={() => setReview((value) => !value)}
              />
              {review ? (
                <View style={[styles.details, { borderColor: colors.border }]}>
                  <Label selectable>{recovery.text}</Label>
                  {recovery.attachments.length ? (
                    <Label muted>{translateApp("Attachments: {{attachments}}", { attachments: recovery.attachments.join(", ") })}
                    </Label>
                  ) : null}
                  <QuietButton
                    label={translateApp("Copy request")}
                    onPress={() => void copy(recovery.text!, translateApp("Request copied."))}
                  />
                </View>
              ) : null}
            </>
          ) : null}
        </>
      ) : null}
      {copied ? (
        <Label muted accessibilityLiveRegion="polite">
          {copied}
        </Label>
      ) : null}
    </View>
  );
}
/** A compact secondary button for in-chat follow-ups; rows of them wrap. */
/**
 * A compact secondary button. With `expanded` it is a disclosure for an
 * in-chat panel and shows a chevron that turns as it opens; with `opens` it
 * leaves the chat (a page or sheet) and shows an arrow.
 */
export function QuietButton({
  label,
  onPress,
  expanded,
  opens,
  disabled,
  icon,
}: {
  label: string;
  onPress: () => void;
  expanded?: boolean;
  opens?: boolean;
  disabled?: boolean;
  icon?: ReactNode;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityState={{ expanded, disabled }}
      disabled={disabled}
      hitSlop={{ top: 7, bottom: 7 }}
      onPress={onPress}
      style={({ pressed }) => [
        styles.button,
        {
          backgroundColor: pressed ? colors.navActive : colors.card,
          borderColor: colors.controlBorder,
          shadowColor: colors.shadowColor,
          opacity: disabled ? 0.5 : 1,
        },
      ]}
    >
      {icon}
      <Label
        maxFontSizeMultiplier={1.3}
        style={{
          color: colors.textPrimary,
          fontFamily: fonts.bodySemi,
          fontSize: 13,
          lineHeight: 17,
        }}
      >
        {label}
      </Label>
      {expanded === undefined ? (
        opens ? (
          <ArrowUpRight size={14} color={colors.textSecondary} />
        ) : null
      ) : expanded ? (
        <ChevronUp size={14} color={colors.textSecondary} />
      ) : (
        <ChevronDown size={14} color={colors.textSecondary} />
      )}
    </Pressable>
  );
}
const styles = StyleSheet.create({
  container: { gap: 6 },
  error: {
    flexDirection: "row",
    alignItems: "flex-start",
    gap: 8,
    borderRadius: 10,
    paddingHorizontal: 10,
    paddingVertical: 8,
  },
  errorText: { flex: 1, fontSize: 14, lineHeight: ERROR_LINE },
  actions: { flexDirection: "row", flexWrap: "wrap", gap: 8 },
  details: { padding: 10, borderRadius: 8, borderWidth: 1, gap: 4 },
  // A compact secondary button: white surface, control edge, soft lift.
  button: {
    minHeight: TOUCH_TARGET - 10,
    flexDirection: "row",
    alignItems: "center",
    alignSelf: "flex-start",
    gap: 6,
    paddingHorizontal: 14,
    borderRadius: 10,
    borderWidth: 1,
    shadowOpacity: 0.06,
    shadowRadius: 3,
    shadowOffset: { width: 0, height: 1 },
    elevation: 1,
  },
});
