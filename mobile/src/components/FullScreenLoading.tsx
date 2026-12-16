import { useAppLanguage } from "../i18n/LanguageProvider";
import { translateApp } from "../i18n/appTranslation";
import { StyleSheet, Text, View } from "react-native";
import { fonts } from "../theme/designTokens";
import { useTheme } from "../theme/ThemeContext";
import { BrandNebula, BreathingMark } from "./brand/BrandNebula";
import { PortalMarkLogo } from "./brand/PortalMark";
import { PrimaryButton } from "./PrimaryButton";
import { ScreenContainer } from "./ScreenContainer";

type FullScreenLoadingProps = {
  title?: string;
  subtitle?: string;
  action?: { label: string; onPress: () => void };
};

/**
 * The brand splash while the app gets ready (restoring the saved session):
 * the portal mark on a faint halo and one quiet line, no card or spinner
 * chrome.
 */
export function FullScreenLoading({
  title = translateApp("Loading…"),
  subtitle,
  action,
}: FullScreenLoadingProps) {
  useAppLanguage();
  const { colors } = useTheme();
  return (
    <ScreenContainer>
      <View style={styles.center}>
        <BrandNebula fill />
        <BreathingMark>
          <PortalMarkLogo size={88} />
        </BreathingMark>
        <View
          accessible
          accessibilityRole="progressbar"
          accessibilityLabel={subtitle ? `${title} ${subtitle}` : title}
          style={styles.copy}
        >
          <Text style={[styles.title, { color: colors.textPrimary }]}>{title}</Text>
          {subtitle ? (
            <Text style={[styles.subtitle, { color: colors.textSecondary }]}>
              {subtitle}
            </Text>
          ) : null}
        </View>
        {action && <PrimaryButton kind="ghost" label={action.label} onPress={action.onPress} />}
      </View>
    </ScreenContainer>
  );
}

const styles = StyleSheet.create({
  center: {
    flex: 1,
    alignItems: "center",
    justifyContent: "center",
    gap: 28,
    paddingBottom: 72,
  },
  copy: { alignItems: "center", gap: 6, paddingHorizontal: 32 },
  title: { fontFamily: fonts.displaySemi, fontSize: 20, lineHeight: 26, textAlign: "center" },
  subtitle: { fontFamily: fonts.body, fontSize: 13, lineHeight: 18, textAlign: "center" },
});
