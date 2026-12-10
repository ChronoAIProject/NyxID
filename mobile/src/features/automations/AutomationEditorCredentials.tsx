import { StyleSheet, View } from "react-native";
import {
  ActionButton,
  Label,
  Notice,
  Section,
} from "../../components/workspace/WorkspaceUI";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { spacing } from "../../theme/designTokens";

type Props = {
  saved: { secrets: { label: string; value: string }[] };
  revealed?: string;
  copied?: string;
  error?: { message: string };
  onReveal: (label?: string) => void;
  onCopy: (value: string, label: string) => void;
};
export function AutomationEditorCredentials({
  saved,
  revealed,
  copied,
  error,
  onReveal,
  onCopy,
}: Props) {
  const { t } = useAppLanguage();
  return (
    <Section footer={t("Copy these values now. Secrets are shown only once.")}>
      {saved.secrets.map(({ label, value }) => (
        <View key={label} style={styles.field}>
          <Label>{t(label)}</Label>
          {revealed === label ? (
            <Label selectable mono>
              {value}
            </Label>
          ) : null}
          <View style={styles.actions}>
            <ActionButton
              compact
              variant="secondary"
              label={t(revealed === label ? "Hide" : "Reveal")}
              onPress={() => onReveal(revealed === label ? undefined : label)}
            />
            <ActionButton
              compact
              variant="secondary"
              label={t(copied === label ? "Copied" : "Copy")}
              onPress={() => onCopy(value, label)}
            />
          </View>
        </View>
      ))}
      {error && <Notice tone="error" message={t(error.message)} />}
    </Section>
  );
}
const styles = StyleSheet.create({
  field: { gap: spacing.sm },
  actions: {
    flexDirection: "row",
    flexWrap: "wrap",
    gap: spacing.sm,
    justifyContent: "flex-end",
  },
});
