import { describe, expect, it } from "vitest";
import { parseRedirectUris } from "./oauth";

describe("parseRedirectUris", () => {
  it.each([
    "javascript:alert(1)", "JaVaScRiPt:alert(1)",
    "vbscript:msgbox(1)", "VbScRiPt:msgbox(1)",
    "data:text/html,hello", "file:///tmp/callback",
  ])("rejects the dangerous scheme in %s with the existing error format", (uri) => {
    expect(parseRedirectUris(`https://app.example/callback\n${uri}`)).toEqual({
      uris: [], error: `Unsupported redirect URI scheme: ${uri}`,
    });
  });

  it("preserves web, loopback and custom native redirects, order and deduplication", () => {
    const uris = ["https://app.example/callback", "http://localhost:43253/callback", "nyxid://callback", "myapp://oauth"];
    expect(parseRedirectUris(` \r\n ${uris.join(" \r\n ")} \n${uris[0]}\n`)).toEqual({ uris });
  });

  it("preserves empty and malformed input errors", () => {
    expect(parseRedirectUris(" \r\n ")).toEqual({ uris: [], error: "At least one redirect URI is required" });
    expect(parseRedirectUris("/callback")).toEqual({ uris: [], error: "Invalid redirect URI format: /callback" });
  });
});
