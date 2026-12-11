import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "@/lib/api-client";
import { ModelPolicyEditor } from "./model-policy-editor";

afterEach(() => vi.restoreAllMocks());

it("preserves the loaded revision and distinguishes an empty allowlist from inheritance", async () => {
  const path = "/orgs/example/assistant/model-policy";
  const initial = {
    revision: "first", allowed_models: null, unconfirmed_entitlements: [],
    routes: { chat: null, thinking: null, channel: null, specialist: null, specialist_roles: {} },
  };
  vi.spyOn(api, "get").mockResolvedValue(initial);
  const put = vi.spyOn(api, "put").mockResolvedValue({ ...initial, revision: "second", allowed_models: [] });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={client}><ModelPolicyEditor path={path} orgEnabled override /></QueryClientProvider>);
  const inherit = await screen.findByLabelText("Inherit allowed models");
  const save = screen.getByRole("button", { name: "Save changes" });

  fireEvent.click(inherit);
  await waitFor(() => expect(save).toBeEnabled());
  fireEvent.click(save);
  await waitFor(() => expect(put).toHaveBeenCalledWith(path, {
    expected_revision: "first", allowed_models: [], routes: initial.routes,
  }));
  await waitFor(() => expect(save).toBeDisabled());
  fireEvent.click(inherit);
  await waitFor(() => expect(save).toBeEnabled());
  fireEvent.click(save);
  await waitFor(() => expect(put).toHaveBeenLastCalledWith(path, {
    expected_revision: "second", allowed_models: null, routes: initial.routes,
  }));
});
