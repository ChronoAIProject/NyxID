import { useEffect, useRef, useState } from "react";
import {
  AccessibilityInfo,
  ActivityIndicator,
  Platform,
  Pressable,
  StyleSheet,
  View,
} from "react-native";
import {
  Ban,
  Check,
  Circle,
  LoaderCircle,
  MessageCircleQuestionMark,
  Pause,
  SkipForward,
  X,
} from "lucide-react-native";
import {
  ActionButton,
  Card,
  Label,
} from "../../components/workspace/WorkspaceUI";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { useReducedMotion } from "../../lib/accessibility/useReducedMotion";
import { useTheme } from "../../theme/ThemeContext";
import { TOUCH_TARGET } from "../../theme/designTokens";
import {
  formatElapsed,
  runStaleText,
  stepOutcomeText,
  stepStateText,
  waitText,
} from "./assistantSkillCopy";
import { currentStepIndex, runAnnouncement, runLabels } from "./assistantSkillRunModel";
import type {
  SkillRun,
  SkillRunActionKind,
  SkillRunStep,
} from "./assistantSkillTypes";

const OPEN = new Set<SkillRun["state"]>(["running", "waiting", "paused"]);

/**
 * The running step's elapsed time since it last became running
 * (`running_since`), so it survives a reload and restarts on Resume; an older
 * server sends none, so it counts from when this screen first saw the step.
 */
function useElapsed(run: SkillRun): string | undefined {
  const running = run.steps.find((step) => step.state === "running");
  const key = running
    ? `${run.id}:${running.id}:${run.attempts}:${running.running_since ?? ""}`
    : undefined;
  const open = OPEN.has(run.state);
  const [now, setNow] = useState(() => Date.now());
  const [seen, setSeen] = useState(() => ({ key, at: now }));
  if (seen.key !== key) setSeen({ key, at: now });
  useEffect(() => {
    if (!open) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [open]);
  if (!key || seen.key !== key) return undefined;
  const since = running?.running_since ? Date.parse(running.running_since) : Number.NaN;
  return formatElapsed(now - (Number.isFinite(since) ? since : seen.at));
}

function StepIcon({ state, reducedMotion }: { state: SkillRunStep["state"]; reducedMotion: boolean }) {
  const { colors } = useTheme();
  const size = 15;
  switch (state) {
    case "running":
      return reducedMotion ? (
        <View testID="skill-step-still">
          <LoaderCircle size={size} color={colors.primary} />
        </View>
      ) : (
        <ActivityIndicator testID="skill-step-spinner" size="small" color={colors.primary} />
      );
    case "done":
      return <Check size={size} color={colors.successTone.text} />;
    case "waiting":
      return <MessageCircleQuestionMark size={size} color={colors.warningTone.text} />;
    case "paused":
      return <Pause size={size} color={colors.textSecondary} />;
    case "failed":
      return <X size={size} color={colors.dangerTone.text} />;
    case "cancelled":
      return <Ban size={size} color={colors.textMuted} />;
    case "skipped":
      return <SkipForward size={size} color={colors.textMuted} />;
    default:
      return <Circle size={size} color={colors.textMuted} />;
  }
}

/**
 * A skill run's checklist (#2331): the skill's own steps with the current
 * one marked, each step's detail as plain text (a finished step keeps its
 * final line), what a waiting step waits for, why a step ended, and Stop,
 * Resume or Retry as the server allows.
 */
export function AssistantSkillRun({
  run,
  busy = false,
  disabled = false,
  notice,
  error,
  onAction,
  onShowWait,
}: {
  run: SkillRun;
  busy?: boolean;
  disabled?: boolean;
  notice?: string;
  error?: string;
  onAction: (action: SkillRunActionKind) => void;
  /** Bring the action card or approval with this ID into view. */
  onShowWait?: (kind: "acknowledgement" | "approval", id: string) => void;
}) {
  const { t } = useAppLanguage();
  const { colors } = useTheme();
  const reducedMotion = useReducedMotion();
  const elapsed = useElapsed(run);
  const { heading, label } = runLabels(t, run);
  const announcement = runAnnouncement(t, run);
  const announced = useRef(announcement);
  useEffect(() => {
    // Android reads the polite live region below; iOS is told explicitly,
    // only when the step or its state changes.
    if (announced.current === announcement) return;
    announced.current = announcement;
    if (Platform.OS === "ios") AccessibilityInfo.announceForAccessibility(announcement);
  }, [announcement]);
  const done = run.steps.filter((step) => step.state === "done" || step.state === "skipped").length;
  const total = run.steps.length;
  const stopped = run.state === "failed" || run.state === "cancelled";
  const notices = [
    runStaleText(t, run.stale),
    run.resume_pending ? t("Queued. It continues as soon as the agent is free.") : undefined,
    notice,
  ].filter((value, index, all): value is string => !!value && all.indexOf(value) === index);
  return (
    <View accessibilityLabel={t("{{name}} run", { name: run.skill.name })}>
      <Card style={styles.card}>
        <Label
          testID="skill-run-announcement"
          accessibilityLiveRegion="polite"
          accessibilityElementsHidden={Platform.OS === "ios"}
          importantForAccessibility={Platform.OS === "ios" ? "no" : "yes"}
          style={styles.hidden}
        >
          {announcement}
        </Label>
        <View style={styles.header}>
          <View style={styles.flex}>
            <Label muted style={styles.eyebrow}>
              {heading}
            </Label>
            <Label style={styles.title}>
              {run.skill.name}{" "}
              <Label muted mono style={styles.version}>
                {run.skill.version}
              </Label>
            </Label>
          </View>
          <Label
            testID="skill-run-label"
            muted={!stopped}
            style={[styles.line, stopped && { color: colors.dangerTone.text }]}
          >
            {label}
            {run.steps[currentStepIndex(run)]?.state === "running" && elapsed ? ` · ${elapsed}` : ""}
          </Label>
        </View>
        <View
          accessible
          accessibilityRole="progressbar"
          accessibilityLabel={t("Steps done")}
          accessibilityValue={{ min: 0, max: total, now: done }}
          style={[styles.track, { backgroundColor: colors.borderSoft }]}
        >
          <View
            style={[
              styles.fill,
              {
                width: `${total ? (done / total) * 100 : 0}%`,
                backgroundColor: stopped
                  ? colors.dangerTone.text
                  : run.state === "done"
                    ? colors.successTone.text
                    : colors.primary,
              },
            ]}
          />
        </View>
        <View accessibilityRole="list" accessibilityLabel={t("Steps")} style={styles.steps}>
          {run.steps.map((step) => {
            const target =
              step.state === "waiting" &&
              step.wait?.id &&
              (step.wait.kind === "acknowledgement" || step.wait.kind === "approval")
                ? { kind: step.wait.kind, id: step.wait.id }
                : undefined;
            return (
              <View key={step.id} style={styles.step}>
                <View
                  accessible
                  accessibilityLabel={[
                    step.title,
                    stepStateText(t, step.state),
                    step.uses ? t("Uses {{name}}", { name: step.uses.name }) : undefined,
                    step.detail,
                  ]
                    .filter(Boolean)
                    .join(". ")}
                  style={styles.stepHead}
                >
                  <View style={styles.icon}>
                    <StepIcon state={step.state} reducedMotion={reducedMotion} />
                  </View>
                  <View style={styles.flex}>
                    <Label
                      muted={step.state === "to_do" || step.state === "cancelled"}
                      style={styles.stepTitle}
                    >
                      {step.title}
                      {step.state === "waiting" || step.state === "paused" ? (
                        <Label
                          style={{
                            color:
                              step.state === "waiting"
                                ? colors.warningTone.text
                                : colors.textSecondary,
                          }}
                        >
                          {" · "}
                          {stepStateText(t, step.state)}
                        </Label>
                      ) : null}
                    </Label>
                    {step.uses ? (
                      <Label muted mono style={styles.uses}>
                        {step.uses.name}
                      </Label>
                    ) : null}
                    {step.detail ? <Label muted>{step.detail}</Label> : null}
                  </View>
                </View>
                {step.state === "waiting" && step.wait ? (
                  <View style={styles.wait}>
                    <Label>{waitText(t, step.wait.kind)}</Label>
                    {target && onShowWait ? (
                      <Pressable
                        accessibilityRole="button"
                        accessibilityLabel={
                          target.kind === "acknowledgement"
                            ? t("Show the action card")
                            : t("Show the approval")
                        }
                        onPress={() => onShowWait(target.kind, target.id)}
                        style={styles.link}
                      >
                        <Label style={{ color: colors.primary }}>
                          {target.kind === "acknowledgement"
                            ? t("Show the action card")
                            : t("Show the approval")}
                        </Label>
                      </Pressable>
                    ) : null}
                  </View>
                ) : null}
                {step.outcome && (step.state === "failed" || step.state === "cancelled") ? (
                  <Label
                    style={[
                      styles.outcome,
                      {
                        color:
                          step.state === "failed" ? colors.dangerTone.text : colors.textMuted,
                      },
                    ]}
                  >
                    {stepOutcomeText(t, step.outcome)}
                  </Label>
                ) : null}
              </View>
            );
          })}
        </View>
        {notices.map((text) => (
          <Label key={text} muted style={styles.line}>
            {text}
          </Label>
        ))}
        {error ? (
          <Label accessibilityRole="alert" style={[styles.line, { color: colors.dangerTone.text }]}>
            {error}
          </Label>
        ) : null}
        {run.actions.stop || run.actions.resume || run.actions.retry ? (
          <View style={styles.row}>
            {run.actions.stop ? (
              <ActionButton
                label={t("Stop")}
                variant="secondary"
                disabled={busy || disabled}
                onPress={() => onAction("stop")}
              />
            ) : null}
            {run.actions.resume ? (
              <ActionButton
                label={t("Resume")}
                loading={busy}
                disabled={busy || disabled}
                onPress={() => onAction("resume")}
              />
            ) : null}
            {run.actions.retry ? (
              <ActionButton
                label={t("Retry")}
                loading={busy}
                disabled={busy || disabled}
                onPress={() => onAction("retry")}
              />
            ) : null}
          </View>
        ) : null}
      </Card>
    </View>
  );
}

const styles = StyleSheet.create({
  card: { gap: 8 },
  hidden: { position: "absolute", width: 1, height: 1, opacity: 0 },
  header: { flexDirection: "row", gap: 12, alignItems: "flex-start" },
  flex: { flex: 1, gap: 2 },
  eyebrow: { fontSize: 11, letterSpacing: 1.2, textTransform: "uppercase" },
  title: { fontSize: 15, fontWeight: "600" },
  version: { fontSize: 12 },
  line: { fontSize: 13 },
  track: { height: 4, borderRadius: 2, overflow: "hidden" },
  fill: { height: 4, borderRadius: 2 },
  steps: { gap: 6 },
  step: { gap: 4 },
  stepHead: { flexDirection: "row", gap: 10, alignItems: "flex-start" },
  icon: { width: 18, minHeight: 20, alignItems: "center", justifyContent: "center" },
  stepTitle: { fontWeight: "600" },
  uses: { fontSize: 12 },
  wait: { marginLeft: 28, gap: 2 },
  link: { minHeight: TOUCH_TARGET, justifyContent: "center", alignSelf: "flex-start" },
  outcome: { marginLeft: 28, fontSize: 13 },
  row: { flexDirection: "row", flexWrap: "wrap", gap: 8, justifyContent: "flex-end" },
});
