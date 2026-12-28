import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { appI18n } from "@/i18n";
import { advanceAuthRevision } from "@/lib/auth-revision";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { SavedLoginsPage } from "./saved-logins";

vi.mock("@/components/shared/org-scope-select", () => ({
  OrgScopeSelect: () => <span>Personal account</span>,
}));

const actor: User = {
  id: "me",
  email: "me@example.test",
  display_name: null,
  avatar_url: null,
  email_verified: true,
  mfa_enabled: false,
  is_admin: false,
  is_active: true,
  created_at: "2026-01-01T00:00:00Z",
  capabilities: { enabled_features: [FEATURE_FLAG.SAVED_LOGIN_CREATIONS] },
};

beforeEach(() => useAuthStore.setState({ user: actor }));

afterEach(async () => {
  cleanup();
  useAuthStore.setState({ user: null });
  vi.unstubAllGlobals();
  await appI18n.changeLanguage("en");
});

it("allows recovery after a profile refresh disables new creates", async () => {
  const ids: string[] = [];
  const rows = new Map<string, ReturnType<typeof metadata>>();
  let deliver: (response: Response) => void = () => { throw new Error("Missing POST"); };
  vi.stubGlobal("fetch", async (_url: string, init?: RequestInit) => {
    if (init?.method !== "POST") return Response.json([...rows.values()]);
    const { request_id }: { request_id: string } = JSON.parse(String(init.body));
    ids.push(request_id);
    if (ids.length === 1) {
      rows.set(request_id, metadata(request_id));
      return new Promise<Response>((resolve) => { deliver = resolve; });
    }
    const recovered = rows.get(request_id);
    return recovered ? Response.json(recovered) : new Response(null, { status: 503 });
  });
  renderPage();
  await openForm();
  save();
  await waitFor(() => expect(ids).toHaveLength(1));
  act(() => {
    advanceAuthRevision();
    useAuthStore.setState({ user: { ...actor, capabilities: { enabled_features: [] } } });
  });
  await act(async () => deliver(Response.json(rows.get(ids[0]!), { status: 201 })));
  await screen.findByText(/The save result could not be confirmed/);
  save();
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(ids).toEqual([ids[0], ids[0]]);
  expect(rows.size).toBe(1);
  expect(screen.getByRole("button", { name: "Add a login" })).toBeDisabled();
  expect(screen.getByText("Adding saved logins is currently unavailable.")).toBeInTheDocument();
});

it("blocks fresh creates if approval is removed before the first submit", async () => {
  const fetch = vi.fn<typeof globalThis.fetch>(async () => Response.json([]));
  vi.stubGlobal("fetch", fetch);
  renderPage();
  await openForm();
  act(() => {
    advanceAuthRevision();
    useAuthStore.setState({ user: { ...actor, capabilities: undefined } });
  });
  expect(screen.getByRole("button", { name: "Save login" })).toBeDisabled();
  await act(async () => {
    fireEvent.submit(screen.getByRole("button", { name: "Save login" }).closest("form")!);
  });
  expect(fetch.mock.calls.some(([, init]) => init?.method === "POST")).toBe(false);
});

async function openForm() {
  fireEvent.click((await screen.findAllByRole("button", { name: "Add a login" }))[0]!);
  fireEvent.change(screen.getByLabelText("Label"), { target: { value: "Retry example" } });
  fireEvent.change(screen.getByLabelText("Allowed HTTPS origins (one per line)"), {
    target: { value: "https://example.test" },
  });
  fireEvent.change(screen.getByLabelText("Username"), { target: { value: "fixture-user" } });
}

function save() {
  fireEvent.click(screen.getByRole("button", { name: "Save login" }));
}

function renderPage() {
  const query = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(<QueryClientProvider client={query}><SavedLoginsPage /></QueryClientProvider>);
  return query;
}

const metadata = (id: string) => ({
  id, owner_id: "me", label: "Retry example",
  allowed_origins: ["https://example.test"], username_hint: "••••••",
  has_password: true, has_totp: false, confirm_each_sign_in: false,
  created_at: "2026-01-01T00:00:00Z", updated_at: "2026-01-01T00:00:00Z", last_used_at: null,
});

it("explains a refused setup key in the selected language and retries the corrected paste", async () => {
  const ids: string[] = [];
  const grouped = "gezd gnbv gy3t qojq";
  let sentAsPasted = false;
  vi.stubGlobal("fetch", async (_url: string, init?: RequestInit) => {
    if (init?.method !== "POST") return Response.json([]);
    const { request_id, login } = JSON.parse(String(init.body));
    ids.push(request_id);
    if (ids.length === 1) return Response.json({
      error: "validation_error", error_code: 1008,
      message: "Validation error: Paste the setup key or the otpauth:// address that the site shows.",
    }, { status: 400 });
    sentAsPasted = login.totp_secret === grouped;
    return Response.json({ ...metadata(request_id), has_totp: true }, { status: 201 });
  });
  const query = renderPage();
  await openForm();
  const field = screen.getByLabelText("Two-factor setup key (optional)");
  expect(field).toHaveAttribute("type", "password");
  expect(field).toHaveAccessibleDescription(/Spaces and dashes are fine/);
  fireEvent.change(field, { target: { value: "invalid-private-value!" } });
  save();
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(/^Paste the setup key or the otpauth:\/\/ address that the site shows\.$/);
  expect(field).toHaveFocus();
  expect(field).toHaveAttribute("aria-invalid", "true");
  for (const [language, message] of [
    ["zh-CN", "请粘贴网站显示的设置密钥或 otpauth:// 地址。"],
    ["zh-TW", "請貼上網站顯示的設定金鑰或 otpauth:// 位址。"],
  ] as const) {
    await act(async () => { await appI18n.changeLanguage(language); });
    expect(alert).toHaveTextContent(message);
    expect(field).toHaveValue("invalid-private-value!");
  }
  await act(async () => { await appI18n.changeLanguage("en"); });
  fireEvent.change(field, { target: { value: grouped } });
  save();
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(sentAsPasted).toBe(true);
  expect(ids).toEqual([ids[0], ids[0]]);
  expect(query.getMutationCache().getAll()).toHaveLength(0);
  expect(JSON.stringify(query.getQueryData(["saved-logins", null]))).not.toContain(grouped);
});

it("recovers a committed create after the original response is lost", async () => {
  const records = new Map<string, object>();
  const attempts: { request: string | undefined; path: string }[] = [];
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    const path = new URL(url, "http://localhost").pathname;
    if (init?.method !== "POST") return Response.json([...records.values()]);
    const { request_id: request }: { request_id?: string } = JSON.parse(String(init.body));
    attempts.push({ request, path });
    const key = request ?? String(attempts.length);
    if (!records.has(key)) {
      records.set(key, metadata(key));
    }
    if (attempts.length === 1) return Response.json({ message: "Response lost" }, { status: 503 });
    return Response.json(records.get(key));
  });
  const query = renderPage();
  await openForm();
  save();
  await screen.findByRole("alert");
  save();
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(attempts).toHaveLength(2);
  expect(records.size).toBe(1);
  expect(attempts[0]?.request).toMatch(/^v1\.\d+\.[0-9a-f-]{36}$/);
  expect(attempts[1]).toEqual(attempts[0]);
  expect(attempts[0]?.path).toBe("/api/v1/saved-logins/creations");
  expect(await screen.findByRole("button", { name: /Retry example/ })).toBeInTheDocument();
  expect(JSON.stringify(query.getQueryData(["saved-logins", null]))).not.toContain("fixture-user");
});


it.each([404, 405])("keeps the same key after an old replica returns %s", async (status) => {
  const ids: string[] = [];
  vi.stubGlobal("fetch", async (url: string, init?: RequestInit) => {
    if (init?.method !== "POST") return Response.json([]);
    expect(url).toMatch(/\/saved-logins\/creations$/);
    const { request_id }: { request_id: string } = JSON.parse(String(init.body));
    ids.push(request_id);
    return ids.length === 1 ? new Response(null, { status }) : Response.json(metadata(request_id));
  });
  renderPage();
  await openForm();
  save();
  await screen.findByText(/The save result could not be confirmed/);
  save();
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(ids).toHaveLength(2);
  expect(ids[0]).toBe(ids[1]);
});

it("keeps an edited retry in the original attempt and renews only on a new form", async () => {
  const ids: string[] = [];
  vi.stubGlobal("fetch", async (_url: string, init?: RequestInit) => {
    if (init?.method !== "POST") return Response.json([]);
    const { request_id }: { request_id: string } = JSON.parse(String(init.body));
    ids.push(request_id);
    if (ids.length === 1) throw new TypeError("connection lost");
    if (ids.length === 2) return Response.json({ error: "saved_login_create_conflict" }, { status: 409 });
    if (ids.length === 3) return Response.json({ error: "saved_login_create_unavailable" }, { status: 410 });
    return Response.json(metadata(request_id));
  });
  renderPage();
  await openForm();
  save();
  await screen.findByText(/The save result could not be confirmed/);
  fireEvent.change(screen.getByLabelText("Username"), { target: { value: "changed-user" } });
  save();
  await screen.findByText(/already saved a login with different details/);
  save();
  await screen.findByText(/save attempt has expired/);
  expect(screen.getByRole("button", { name: "Save login" })).toBeDisabled();
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  await openForm();
  save();
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  expect(ids.slice(0, 3)).toEqual([ids[0], ids[0], ids[0]]);
  expect(ids[3]).not.toBe(ids[0]);
});

it("closes after authoritative success even if the subsequent list refresh fails", async () => {
  let reads = 0;
  vi.stubGlobal("fetch", async (_url: string, init?: RequestInit) => {
    if (init?.method === "POST") return Response.json(metadata("created"), { status: 201 });
    return ++reads === 1 ? Response.json([]) : Response.json({ error: "list_failed", message: "List refresh failed" }, { status: 503 });
  });
  renderPage();
  await screen.findByText(/No saved logins in this account/);
  await openForm();
  save();
  await screen.findByText("List refresh failed");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("ignores an old editor's success after the acting account changes", async () => {
  let complete: (response: Response) => void = () => { throw new Error("Missing POST"); };
  const posted = vi.fn();
  vi.stubGlobal("fetch", async (_url: string, init?: RequestInit) => {
    if (init?.method !== "POST") return Response.json([]);
    posted();
    return new Promise<Response>((resolve) => { complete = resolve; });
  });
  const query = renderPage();
  const invalidate = vi.spyOn(query, "invalidateQueries");
  await openForm();
  save();
  await waitFor(() => expect(posted).toHaveBeenCalledOnce());
  act(() => {
    advanceAuthRevision();
    useAuthStore.setState({ user: { ...actor, id: "another-person" } });
  });
  await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  await openForm();
  await act(async () => complete(Response.json(metadata("old-authority"))));
  expect(screen.getByRole("dialog")).toBeInTheDocument();
  expect(invalidate).not.toHaveBeenCalled();
});
