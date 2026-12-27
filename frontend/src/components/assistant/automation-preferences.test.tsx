import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { toast } from "sonner";
import { afterEach, expect, it, vi } from "vitest";
import { useAuthStore } from "@/stores/auth-store";
import { confirmChanges } from "@/test-helpers/confirm-changes";
import { AutomationPreferences } from "./automation-preferences";

const client = new QueryClient();

afterEach(() => {
  cleanup();
  client.clear();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.setState({ user: null });
  vi.restoreAllMocks();
});

function renderPreferences(timezone: string, failFirstSave = false) {
  useAuthStore.getState().setUser({
    id: "owner", email: "owner@example.com", display_name: "Owner", avatar_url: null,
    email_verified: true, mfa_enabled: false, is_admin: false, is_active: true,
    created_at: "2026-12-17T00:00:00Z",
  });
  const settings = {
    timezone, schedule_minimum_minutes: 5,
    trigger_runs_per_hour: 30, trigger_runs_per_day: 300,
    skip_destructive_confirmation: false, max_live_subagents: 8,
    max_concurrent_subagent_turns: 3, max_live_subagents_limit: 32,
    max_concurrent_subagent_turns_limit: 8,
  };
  const requests: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint !== "/assistant/nyxagent/settings") throw new Error(endpoint);
    const body = init.body ? JSON.parse(String(init.body)) : undefined;
    requests.push([init.method ?? "GET", body]);
    if (init.method === "PUT") {
      if (failFirstSave) {
        failFirstSave = false;
        return Response.json({ message: "Save unavailable" }, { status: 503 });
      }
      Object.assign(settings, body);
    }
    return Response.json(settings);
  };
  const success = vi.spyOn(toast, "success");
  const error = vi.spyOn(toast, "error");
  render(<QueryClientProvider client={client}><AutomationPreferences variant="strip" /></QueryClientProvider>);
  return { requests, success, error };
}

it.each([
  ["Asia/Shanghai", "UTC"],
  ["UTC", "Asia/Shanghai"],
])("reports success after the reviewed timezone change from %s to %s closes the form", async (from, to) => {
  const { requests, success, error } = renderPreferences(from);
  const user = userEvent.setup();
  await screen.findByText(`Times are in ${from}`);
  await user.click(screen.getByRole("button", { name: "Change time zone" }));
  await user.click(screen.getByRole("combobox", { name: "Timezone" }));
  fireEvent.change(screen.getByLabelText("Search timezones"), { target: { value: to } });
  await user.click(screen.getByRole("option", { name: new RegExp(`^${to}`) }));
  await user.click(screen.getByRole("button", { name: "Save preferences" }));
  expect(screen.getByRole("dialog", { name: "Review changes" })).toHaveTextContent(`${from} → ${to}`);
  await confirmChanges();
  expect(requests).toEqual([["GET", undefined], ["PUT", { timezone: to }]]);
  expect(await screen.findByText(`Times are in ${to}`)).toBeVisible();
  expect(screen.queryByRole("combobox", { name: "Timezone" })).toBeNull();
  await waitFor(() => expect(success).toHaveBeenCalledWith("Saved automation preferences"));
  expect(error).not.toHaveBeenCalled();
});

it("skips reverted limits and keeps a rejected change open until retry succeeds", async () => {
  const { requests, success, error } = renderPreferences("UTC", true);
  const user = userEvent.setup();
  await screen.findByText("Times are in UTC");
  await user.click(screen.getByRole("button", { name: "Change run limits" }));
  const hourly = screen.getByRole("spinbutton", { name: "Runs per hour" });
  const daily = screen.getByRole("spinbutton", { name: "Runs per day" });
  fireEvent.change(daily, { target: { value: "100" } });
  fireEvent.change(daily, { target: { value: "300" } });
  expect(screen.queryByRole("button", { name: "Save preferences" })).toBeNull();
  fireEvent.change(hourly, { target: { value: "4" } });
  await user.click(screen.getByRole("button", { name: "Save preferences" }));
  await confirmChanges();
  expect(error).toHaveBeenCalledWith("Could not save automation preferences");
  expect(success).not.toHaveBeenCalled();
  expect(hourly).toHaveValue(4);
  expect(screen.getByRole("alert")).toBeVisible();
  await user.click(screen.getByRole("button", { name: "Save preferences" }));
  await confirmChanges();
  expect(requests).toEqual([
    ["GET", undefined],
    ["PUT", { trigger_runs_per_hour: 4 }],
    ["PUT", { trigger_runs_per_hour: 4 }],
  ]);
  await waitFor(() => expect(success).toHaveBeenCalledWith("Saved automation preferences"));
  expect(error).toHaveBeenCalledOnce();
  expect(await screen.findByText("Up to 4 runs an hour and 300 a day")).toBeVisible();
});
