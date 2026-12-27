import { ACCOUNT_FIELD_LABELS } from "@/lib/account-settings-sections";
import { LanguageSelect } from "@/components/ui/language-select";
import { useAppTranslation } from "@/i18n/use-app-translation";
import { Label } from "@/components/ui/label";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
export function LanguageSettings() {
  const { t } = useAppTranslation();
  return (
    <Card>
      <CardHeader>
        <CardTitle>
          <Label htmlFor="interface-language">{t(ACCOUNT_FIELD_LABELS.language)}</Label>
        </CardTitle>
        <CardDescription>
          {t(
            "Choose the language for Studio and NyxBot. Saved in this browser.",
          )}
        </CardDescription>
      </CardHeader>
      <CardContent>
        <LanguageSelect id="interface-language" className="w-full sm:w-64" />
      </CardContent>
    </Card>
  );
}
