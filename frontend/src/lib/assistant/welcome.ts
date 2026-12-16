import { translateUi } from "@/i18n/use-ui-translation";

export function nyxBotGreeting(displayName: string | null | undefined) {
  const firstName = displayName?.trim().split(/\s+/, 1)[0];
  return firstName
    ? translateUi("Welcome, {{value1}}", { value1: firstName })
    : translateUi("Welcome to NyxBot");
}
