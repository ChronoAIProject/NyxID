import { render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { appI18n } from "@/i18n";
import { TokenIssuerSelect } from "./token-issuer-select";

afterEach(async () => { await appI18n.changeLanguage("en"); });

it.each([
  ["en", "Issuer in tokens", "https://new.example (recommended)", "every service that checks its tokens. People stay signed in."],
  ["zh-CN", "令牌签发者", "https://new.example（推荐）", "所有验证其令牌的服务中的签发者。用户会保持登录状态。"],
  ["zh-TW", "權杖簽發者", "https://new.example（建議）", "所有驗證其權杖的服務中的簽發者。使用者會保持登入狀態。"],
])("shows the recommendation and migration guidance in %s", async (language, label, selected, hint) => {
  await appI18n.changeLanguage(language);
  render(<TokenIssuerSelect value="https://new.example" recommended="https://new.example" issuers={["https://old.example", "https://new.example"]} onChange={vi.fn()} />);
  const select = screen.getByRole("combobox", { name: label });
  expect(select).toHaveTextContent(selected);
  expect(select).toHaveAccessibleDescription(expect.stringContaining(hint));
});

it("hides the choice on legacy servers and single-issuer deployments", () => {
  const { rerender } = render(<TokenIssuerSelect onChange={vi.fn()} />);
  expect(screen.queryByRole("combobox")).toBeNull();
  rerender(<TokenIssuerSelect value="https://new.example" recommended="https://new.example" issuers={["https://only.example"]} onChange={vi.fn()} />);
  expect(screen.queryByRole("combobox")).toBeNull();
});
