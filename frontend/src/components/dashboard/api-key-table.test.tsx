import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { appI18n } from "@/i18n";
import { formatDateTime } from "@/lib/utils";
import { agentKey } from "@/test-utils/api-key";
import type { ApiKey } from "@/types/api";
import { ApiKeyTable } from "./api-key-table";

vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => vi.fn(),
  Link: ({ children }: { children: ReactNode }) => <span>{children}</span>,
}));
const mocks = vi.hoisted(() => ({ keys: [] as ApiKey[], remove: vi.fn() }));
vi.mock("@/hooks/use-api-keys", () => ({
  useAllAdminedApiKeys: () => ({ data: mocks.keys }),
  useDeleteApiKey: () => ({ mutateAsync: mocks.remove }),
  useRotateApiKey: () => ({ mutateAsync: vi.fn() }),
}));
afterEach(async () => {
  cleanup();
  mocks.remove.mockReset();
  vi.useRealTimers();
  await appI18n.changeLanguage("en");
});

it.each(["table", "grid"] as const)(
  "hides assistant chat keys by default in %s view",
  (viewMode) => {
    mocks.keys = [
      agentKey({ id: "ordinary", name: "CI agent", platform: "codex" }),
      agentKey({ id: "chat", name: "NyxID Assistant chat 12345678", platform: "nyxid-assistant" }),
    ];
    render(<ApiKeyTable viewMode={viewMode} />);
    expect(screen.getAllByText("CI agent").length).toBeGreaterThan(0);
    expect(screen.queryByText("NyxID Assistant chat 12345678")).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("switch", { name: "Show assistant chat keys" }));
    expect(screen.getAllByText("NyxID Assistant chat 12345678").length).toBeGreaterThan(0);
    fireEvent.click(screen.getByRole("switch", { name: "Show assistant chat keys" }));
    expect(screen.queryByText("NyxID Assistant chat 12345678")).not.toBeInTheDocument();
  },
);

const app = { client_id: "client", name: "Example app" };
const expired = "2020-01-01T00:00:00Z";
const until = "2099-04-05T12:00:00+00:00";

it.each(["grid", "table"] as const)("shows who can renew an expired key in %s view", (viewMode) => {
  mocks.keys = [agentKey({ created_by_app: app, expires_at: expired, renewable_until: until })];
  render(<ApiKeyTable viewMode={viewMode} />);
  // Table mode renders a mobile card and a desktop row.
  const copies = viewMode === "table" ? 2 : 1;
  expect(screen.getAllByText("Created by Example app")).toHaveLength(copies);
  expect(screen.getAllByText(`Expired. Example app can renew this key until ${formatDateTime(until)} only while renewal is enabled for this app.`))
    .toHaveLength(copies);
  expect(screen.queryByText("Expired")).not.toBeInTheDocument();
});

it("leaves ordinary keys and older responses unchanged, even after expiry", () => {
  mocks.keys = [agentKey(), agentKey({ id: "older", expires_at: expired })];
  render(<ApiKeyTable viewMode="grid" />);
  expect(screen.getAllByText("Agent")).toHaveLength(2);
  expect(screen.queryByText(/Created by|Expired|can renew/)).not.toBeInTheDocument();
});

it("renders a live key's long app name as wrapping text", () => {
  const name = `<em>${"x".repeat(140)}</em>`;
  mocks.keys = [agentKey({ created_by_app: { ...app, name }, expires_at: until, renewable_until: until })];
  render(<ApiKeyTable viewMode="grid" />);
  const creator = screen.getByText(`Created by ${name}`);
  expect(creator.childElementCount).toBe(0);
  expect(creator.parentElement).toHaveClass("[overflow-wrap:anywhere]");
  expect(screen.queryByText(/Expired|can renew/)).not.toBeInTheDocument();
});

it.each([expired, undefined])("shows only Expired when no renewal is available (%s)", (deadline) => {
  mocks.keys = [agentKey({ created_by_app: app, expires_at: expired, renewable_until: deadline })];
  render(<ApiKeyTable viewMode="grid" />);
  expect(screen.getByText("Created by Example app")).toBeVisible();
  expect(screen.getByText("Expired")).toBeVisible();
  expect(screen.queryByText(/can renew/)).not.toBeInTheDocument();
});

it("updates at expiry and at the exact renewal deadline while the page stays open", () => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2027-04-05T11:59:59Z"));
  mocks.keys = [agentKey({
    created_by_app: app,
    expires_at: "2027-04-05T12:00:00Z",
    renewable_until: "2027-04-05T12:00:01Z",
  })];
  render(<ApiKeyTable viewMode="grid" />);
  expect(screen.queryByText(/Expired/)).not.toBeInTheDocument();
  act(() => { vi.advanceTimersByTime(1000); });
  expect(screen.getByText(/Expired. Example app can renew/)).toBeInTheDocument();
  act(() => { vi.advanceTimersByTime(1000); });
  expect(screen.getByText("Expired")).toBeInTheDocument();
});

it.each([
  ["zh-CN", "由 Example app 创建", "已过期。仅当此应用已启用续期功能时，Example app 才能在", "前为此密钥续期。"],
  ["zh-TW", "由 Example app 建立", "已過期。僅當此應用程式已啟用續期功能時，Example app 才能在", "前為此金鑰續期。"],
])("uses the selected language and date format in %s", async (language, creator, prefix, suffix) => {
  await appI18n.changeLanguage(language);
  mocks.keys = [agentKey({ created_by_app: app, expires_at: expired, renewable_until: until })];
  render(<ApiKeyTable viewMode="grid" />);
  expect(screen.getByText(creator)).toBeVisible();
  expect(screen.getByText(`${prefix} ${formatDateTime(until)} ${suffix}`)).toBeVisible();
});

it.each([app, undefined])("confirms revocation of an expired key from its menu (%j)", async (creator) => {
  const user = userEvent.setup();
  mocks.keys = [agentKey({
    expires_at: expired,
    ...(creator && { created_by_app: creator, renewable_until: until }),
  })];
  render(<ApiKeyTable viewMode="grid" />);
  await user.click(screen.getByRole("button", { name: "Actions for Agent" }));
  const rotate = await screen.findByRole("menuitem", { name: "Rotate" });
  if (creator) expect(rotate).toHaveAttribute("aria-disabled", "true");
  else expect(rotate).not.toHaveAttribute("aria-disabled", "true");
  await user.click(await screen.findByRole("menuitem", { name: "Revoke" }));
  const dialog = await screen.findByRole("dialog", { name: "Revoke API Key" });
  expect(dialog).toHaveTextContent('Are you sure you want to revoke "Agent"?');
  if (creator) {
    expect(dialog).toHaveTextContent("Example app will no longer be able to renew this key.");
  } else {
    expect(dialog).not.toHaveTextContent("renew this key");
  }
  expect(mocks.remove).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Revoke Key" }));
  expect(mocks.remove).toHaveBeenCalledExactlyOnceWith("key");
});
