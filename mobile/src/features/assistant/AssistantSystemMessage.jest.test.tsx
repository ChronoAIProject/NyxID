import { fireEvent, render, screen } from "@testing-library/react-native";
import { setAppTranslationLanguage } from "../../i18n/appTranslation";
import { messageSchema } from "./assistantTypes";
import { AssistantSystemMessage } from "./AssistantSystemMessage";

jest.mock("../../theme/ThemeContext", () => {
  const { lightColors } = jest.requireActual("../../theme/mobileTheme");
  return { useTheme: () => ({ colors: lightColors, mode: "light" }) };
});
jest.mock("../../i18n/LanguageProvider", () => ({ useAppLanguage: () => ({}) }));
jest.mock("../../lib/env", () => ({ getFrontendUrl: () => "https://nyx.example" }));
jest.mock("./AssistantAttachmentView", () => ({ AssistantAttachmentView: () => null }));
jest.mock("./AssistantMessageFooter", () => ({ AssistantMessageTime: () => null }));
jest.mock("../../components/AgentAvatar", () => ({ AgentAvatar: () => null }));

it("shows a localized workspace request and opens the exact question without expanding", async () => {
  const id = "0".repeat(26);
  const message = messageSchema.parse({
    id: "notice", seq: 1, turn_id: "notice", role: "event", origin: "event",
    status: "completed", text: "Legacy https://outside.test", error_code: null, created_at: "2026-12-30T00:00:00Z",
    turn_metadata: { workspace_ask: {
      workspace: `wsp_${id}`, item: `wrk_${id}`, ask: `ask_${id}`, count: 2,
      sender: "The workspace", sender_fallback: true, title: "Studio",
      question: "Review the result", kind: "review", shortened: false,
    } },
  });
  try {
    setAppTranslationLanguage("zh-TW");
    const open = jest.fn();
    await render(<AssistantSystemMessage message={message} onOpenLink={open} onOpenAutomations={jest.fn()} />);
    expect(screen.getByText("審核結果")).toBeTruthy();
    expect(screen.getByText(/工作區 · Studio/)).toBeTruthy();
    expect(screen.getByText("有 2 個請求等你處理")).toBeTruthy();
    await fireEvent.press(screen.getByRole("link"));
    expect(open).toHaveBeenCalledWith(
      `https://nyx.example/assistant/workspaces?workspace=wsp_${id}&item=wrk_${id}&ask=ask_${id}`,
    );
  } finally {
    setAppTranslationLanguage("en");
  }
});
