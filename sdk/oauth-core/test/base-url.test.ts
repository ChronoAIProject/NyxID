import { expect, it, vi } from "vitest";
import { NyxIDClient } from "../src/index.js";

it.each([
  ["", ""], ["/", ""], ["///", ""],
  ["https://api.nyxid.ai", "https://api.nyxid.ai"],
  ["https://api.nyxid.ai/", "https://api.nyxid.ai"],
  ["https://api.nyxid.ai///", "https://api.nyxid.ai"],
  ["https://api.nyxid.ai/a//b///", "https://api.nyxid.ai/a//b"],
  ["https://api.nyxid.ai/a//b", "https://api.nyxid.ai/a//b"],
  ["/".repeat(100_000), ""],
  [`https://example.com${"/".repeat(100_000)}a///`, `https://example.com${"/".repeat(100_000)}a`],
  [`https://example.com${"/".repeat(100_000)}`, "https://example.com"],
].map(([input, expected], index) => ({ input, expected, index })))(
  "normalizes the base URL for real SDK requests (case $index)",
  async ({ input, expected }) => {
    const fetchFn = vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({ sub: "user" })));
    const sdk = new NyxIDClient({ baseUrl: input, clientId: "client", redirectUri: "nyxid://callback", fetchFn });
    expect(await sdk.getUserInfo("access-token")).toEqual({ sub: "user" });
    expect(fetchFn.mock.calls[0][0]).toBe(`${expected}/oauth/userinfo`);
  },
  1000,
);
