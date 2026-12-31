import { ACCOUNT_FIELD_LABELS } from "@/lib/account-settings-sections";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { RangeControl } from "@/components/ui/range-control";
import {
  CHAT_CONTENT_WIDTH,
  COMPOSER_MAX_HEIGHT,
  useThemeStore,
} from "@/stores/theme-store";

export function ChatWidthControl() {
  useUiTranslation();
  const width = useThemeStore((state) => state.chatContentWidth);
  const setWidth = useThemeStore((state) => state.setChatContentWidth);
  return (
    <RangeControl
      label={translateUi(ACCOUNT_FIELD_LABELS.chatContentWidth)}
      description={translateUi("One width for New chat, chats, crews and every workspace page. Smaller screens fit automatically.")}
      saved={width}
      onChange={setWidth}
      {...CHAT_CONTENT_WIDTH}
      defaultValue={CHAT_CONTENT_WIDTH.default}
      formatValue={(value) => `${value}px`}
    />
  );
}

export function ComposerHeightControl() {
  useUiTranslation();
  const height = useThemeStore((state) => state.composerMaxHeight);
  const setHeight = useThemeStore((state) => state.setComposerMaxHeight);
  return (
    <RangeControl
      label={translateUi(ACCOUNT_FIELD_LABELS.maximumComposerHeight)}
      description={translateUi("How tall your draft can grow before it scrolls. Short drafts stay compact and always fit the screen.")}
      saved={height}
      onChange={setHeight}
      {...COMPOSER_MAX_HEIGHT}
      defaultValue={COMPOSER_MAX_HEIGHT.default}
      formatValue={(value) => `${value}px`}
    />
  );
}
