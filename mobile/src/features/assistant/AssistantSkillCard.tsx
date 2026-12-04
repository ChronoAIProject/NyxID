import { useState } from "react";
import { Pressable, StyleSheet, View } from "react-native";
import {
  ActionButton,
  Card,
  Label,
} from "../../components/workspace/WorkspaceUI";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { useTheme } from "../../theme/ThemeContext";
import { TOUCH_TARGET } from "../../theme/designTokens";
import { cardOutcomeText } from "./assistantSkillCopy";
import type { SkillCard, SkillCardActionKind } from "./assistantSkillTypes";

/** Overview paragraphs: blank lines separate paragraphs, single breaks wrap. */
function paragraphs(text: string): string[] {
  return text
    .split(/\n\s*\n/)
    .map((paragraph) => paragraph.replace(/\s*\n\s*/g, " ").trim())
    .filter(Boolean);
}

/**
 * One skill card (#2331): the skill's own outline, never reworded, so the
 * owner can decide whether to start it. Every skill text renders as plain
 * text. Starting is a choice, not an approval: the run's actions still ask
 * through their own cards. Actions follow the server's `actions`.
 */
export function AssistantSkillCard({
  card,
  label,
  compact = false,
  busy = false,
  disabled = false,
  notice,
  error,
  onAction,
}: {
  card: SkillCard;
  /** The small label above the name (Suggested skill, Another option). */
  label: string;
  /** An alternative: name, reason and actions, expandable to its outline. */
  compact?: boolean;
  /** An action on this card is in flight. */
  busy?: boolean;
  /** Offline or another action is running. */
  disabled?: boolean;
  notice?: string;
  error?: string;
  onAction: (action: SkillCardActionKind) => void;
}) {
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const [expanded, setExpanded] = useState(false);
  const closed =
    card.status === "started" ||
    card.status === "dismissed" ||
    card.status === "replaced";
  const showOutline = !closed && (!compact || expanded);
  const outcome = cardOutcomeText(t, card.outcome);
  const blocked = card.start_blocked
    ? t("Finish or stop the current skill first.")
    : undefined;
  const line = (text: string) => (
    <Label muted style={styles.line}>
      {text}
    </Label>
  );
  const button = (
    action: SkillCardActionKind,
    text: string,
    allowed: boolean,
    variant: "primary" | "secondary",
  ) => (
    <ActionButton
      label={text}
      variant={variant}
      loading={busy && action !== "dismiss" && variant === "primary"}
      disabled={!allowed || busy || disabled}
      onPress={() => onAction(action)}
    />
  );
  const footer = (() => {
    switch (card.status) {
      case "started":
        return line(t("Started. Progress continues below."));
      case "starting":
        return line(t("Starting. It begins as soon as the agent is free."));
      case "attaching":
        return line(
          t("Adding the skill to the agent. Decide its action card in this chat to start."),
        );
      case "dismissed":
        return line(t("Dismissed."));
      case "replaced":
        return line(t("Replaced by a newer suggestion."));
      case "stale":
        return (
          <>
            <Label style={styles.line}>
              {[t("This suggestion is out of date."), outcome].filter(Boolean).join(" ")}
            </Label>
            {card.refresh_pending
              ? line(t("You asked the agent for an updated suggestion."))
              : null}
            {card.actions.dismiss || (card.actions.refresh && !card.refresh_pending) ? (
              <View style={styles.row}>
                {card.actions.dismiss
                  ? button("dismiss", t("Not now"), true, "secondary")
                  : null}
                {card.actions.refresh && !card.refresh_pending
                  ? button("refresh", t("Refresh"), true, "primary")
                  : null}
              </View>
            ) : null}
          </>
        );
      case "open":
        return (
          <>
            {outcome ? line(outcome) : null}
            {blocked ? line(blocked) : null}
            <View style={styles.row}>
              {button("dismiss", t("Not now"), card.actions.dismiss, "secondary")}
              {button(
                "start",
                card.start_mode === "add_and_start" ? t("Add & start") : t("Start"),
                card.actions.start && card.outline.steps.length > 0,
                "primary",
              )}
            </View>
          </>
        );
      default:
        return line(t("This suggestion can't be used in this version of NyxID."));
    }
  })();
  return (
    <View accessibilityLabel={t("{{name}} skill", { name: card.skill.name })}>
      <Card style={styles.card}>
        <Label muted style={styles.eyebrow}>
          {label}
        </Label>
        <Label style={styles.title}>
          {card.skill.name}{" "}
          <Label muted mono style={styles.version}>
            {card.skill.version}
          </Label>
        </Label>
        {card.reason ? <Label muted>{card.reason}</Label> : null}
        {compact && !closed && card.outline.steps.length ? (
          <Pressable
            accessibilityRole="button"
            accessibilityState={{ expanded }}
            accessibilityLabel={
              expanded ? t("Hide what it does") : t("Show what it does")
            }
            onPress={() => setExpanded((value) => !value)}
            style={styles.disclosure}
          >
            <Label style={{ color: colors.primary }}>
              {expanded ? t("Hide what it does") : t("Show what it does")}
            </Label>
          </Pressable>
        ) : null}
        {showOutline ? (
          <View style={styles.outline}>
            {paragraphs(card.outline.overview).map((paragraph, index) => (
              <Label key={index} muted>
                {paragraph}
              </Label>
            ))}
            <View accessibilityRole="list" accessibilityLabel={t("Steps")} style={styles.steps}>
              {card.outline.steps.map((step, index) => (
                <View
                  key={step.id}
                  style={styles.step}
                  accessible
                  accessibilityLabel={[
                    `${index + 1}. ${step.title}. ${step.text}`,
                    step.uses ? t("Uses {{name}}", { name: step.uses.name }) : "",
                    step.asks_you ? t("Asks you") : "",
                  ]
                    .filter(Boolean)
                    .join(" ")}
                >
                  <Label muted style={styles.stepNumber}>
                    {index + 1}
                  </Label>
                  <View style={styles.stepBody}>
                    <Label>
                      <Label style={styles.stepTitle}>{step.title}. </Label>
                      <Label muted>{step.text}</Label>
                    </Label>
                    {step.uses || step.asks_you ? (
                      <View style={styles.tags}>
                        {step.uses ? (
                          <Label muted style={[styles.tag, { borderColor: colors.border }]}>
                            {t("Uses {{name}}", { name: step.uses.name })} {step.uses.version}
                          </Label>
                        ) : null}
                        {step.asks_you ? (
                          <Label
                            style={[
                              styles.tag,
                              {
                                borderColor: colors.infoTone.border,
                                color: colors.infoTone.text,
                              },
                            ]}
                          >
                            {t("Asks you")}
                          </Label>
                        ) : null}
                      </View>
                    ) : null}
                  </View>
                </View>
              ))}
            </View>
            {card.outline.needs ? (
              <Label muted>{t("Needs: {{value}}", { value: card.outline.needs })}</Label>
            ) : null}
            {card.outline.produces ? (
              <Label muted>{t("Produces: {{value}}", { value: card.outline.produces })}</Label>
            ) : null}
          </View>
        ) : null}
        {footer}
        {notice ? line(notice) : null}
        {error ? (
          <Label accessibilityRole="alert" style={[styles.line, { color: colors.dangerTone.text }]}>
            {error}
          </Label>
        ) : null}
      </Card>
    </View>
  );
}

const styles = StyleSheet.create({
  card: { gap: 8 },
  eyebrow: { fontSize: 11, letterSpacing: 1.2, textTransform: "uppercase" },
  title: { fontSize: 15, fontWeight: "600" },
  version: { fontSize: 12 },
  line: { fontSize: 13 },
  row: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: 8,
    justifyContent: "flex-end",
  },
  disclosure: {
    minHeight: TOUCH_TARGET,
    justifyContent: "center",
    alignSelf: "flex-start",
  },
  outline: { gap: 8 },
  steps: { gap: 8 },
  step: { flexDirection: "row", gap: 10 },
  stepNumber: { width: 18, textAlign: "center" },
  stepBody: { flex: 1, gap: 4 },
  stepTitle: { fontWeight: "600" },
  tags: { flexDirection: "row", flexWrap: "wrap", gap: 6 },
  tag: {
    fontSize: 11,
    borderWidth: 1,
    borderRadius: 6,
    paddingHorizontal: 6,
    paddingVertical: 2,
  },
});
