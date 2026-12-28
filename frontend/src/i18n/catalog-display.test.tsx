import { act, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { appI18n, appLanguageReady } from ".";
import { registerCatalogLoader } from "./catalog-loader";
import { useAppTranslation } from "./use-app-translation";

it("keeps translated copy on screen while the selected catalog loads", async () => {
  await appLanguageReady;
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => { finish = resolve; });
  registerCatalogLoader("app", async () => {
    await pending;
    return { "Agent memory": "记忆" };
  });

  // The English override differs from the key, so displaying the key fails.
  function Caption() {
    const { t } = useAppTranslation();
    return <span>{t("Agent memory")}</span>;
  }

  render(<Caption />);
  expect(screen.getByText("Memory")).toBeInTheDocument();
  const change = appI18n.changeLanguage("zh-CN");
  await act(async () => { await Promise.resolve(); });
  expect(screen.getByText("Memory")).toBeInTheDocument();
  expect(screen.queryByText("Agent memory")).toBeNull();
  await act(async () => {
    finish();
    await change;
  });
  expect(screen.getByText("记忆")).toBeInTheDocument();
  expect(screen.queryByText("Agent memory")).toBeNull();
  await act(async () => { await appI18n.changeLanguage("en"); });
});
