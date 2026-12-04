import { View } from "react-native";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { Label } from "../../components/workspace/WorkspaceUI";
import { AssistantSkillCard } from "./AssistantSkillCard";
import type { SkillCard, SkillCardActionKind } from "./assistantSkillTypes";
import type { SkillPressState } from "./useAssistantSkillActions";
import { proposalOrderOf } from "./assistantSkillOrder";

/** At most this many alternatives show beside the main suggestion. */
export const MAX_SKILL_ALTERNATIVES = 2;


/**
 * One proposal under the reply that made it (#2331): the main card in full,
 * up to two alternatives brief and expandable.
 */
export function AssistantSkillProposal({
  cards,
  press,
  disabled,
  onAction,
}: {
  cards: readonly SkillCard[];
  press: SkillPressState;
  disabled?: boolean;
  onAction: (card: SkillCard, action: SkillCardActionKind) => void;
}) {
  const { t } = useAppLanguage();
  const [main, ...rest] = proposalOrderOf(cards);
  if (!main) return null;
  const alternatives = rest.slice(0, MAX_SKILL_ALTERNATIVES);
  const card = (row: SkillCard, compact: boolean) => (
    <AssistantSkillCard
      key={row.id}
      card={row}
      label={compact ? t("Another option") : t("Suggested skill")}
      compact={compact}
      busy={press.busyId === row.id}
      disabled={disabled || (!!press.busyId && press.busyId !== row.id)}
      notice={press.notices[row.id]}
      error={press.errors[row.id]}
      onAction={(action) => onAction(row, action)}
    />
  );
  return (
    <View accessibilityLabel={t("Suggested skills")} style={{ gap: 8 }}>
      {card(main, false)}
      {alternatives.length ? (
        <>
          <Label muted style={{ fontSize: 12 }}>
            {t("Other options")}
          </Label>
          {alternatives.map((row) => card(row, true))}
        </>
      ) : null}
    </View>
  );
}
