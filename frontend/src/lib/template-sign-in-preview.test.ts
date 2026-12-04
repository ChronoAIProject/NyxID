import type { IncomingMessage, ServerResponse } from "node:http";
import type { ViteDevServer } from "vite";
import { describe, expect, it, vi } from "vitest";
import { templateSignInPreview } from "../../dev/template-sign-in-preview";

const setup = "a".repeat(32);
const skill = "research-paper-writing-rigor";
const host = "127.0.0.1:4317";
const returnTo = `http://${host}/assistant?${new URLSearchParams({ skill, skillSetup: setup })}`;
const previewPath = `/api/v1/auth/social/google?${new URLSearchParams({ return_to: returnTo })}`;

async function request(method: string, url = previewPath, requestHost = host, cookie?: string) {
  const use = vi.fn();
  const transformIndexHtml = vi.fn(async (_path: string, html: string) => html);
  const plugin = templateSignInPreview();
  if (typeof plugin.configureServer !== "function") throw new Error("Missing preview middleware");
  plugin.configureServer.call(
    {} as ThisParameterType<typeof plugin.configureServer>,
    {
      httpServer: { address: () => ({ port: 4317 }) },
      middlewares: { use },
      transformIndexHtml,
    } as unknown as ViteDevServer,
  );
  const response = { writeHead: vi.fn().mockReturnThis(), end: vi.fn() };
  const next = vi.fn();
  await use.mock.calls[0]![0](
    { method, url, headers: { host: requestHost, cookie } } as IncomingMessage,
    response as unknown as ServerResponse,
    next,
  );
  return { response, next, transformIndexHtml };
}

describe("template sign-in preview", () => {
  it.each([host, "nyxbot-preview.localhost:4317"])(
    "lets registration use the GET fallback on %s",
    async requestHost => {
      const { response, next, transformIndexHtml } = await request("POST", "/api/v1/auth/social/google", requestHost);
      expect(response.writeHead).toHaveBeenCalledExactlyOnceWith(405, { Allow: "GET" });
      expect(response.end).toHaveBeenCalledOnce();
      expect(next).not.toHaveBeenCalled();
      expect(transformIndexHtml).not.toHaveBeenCalled();
    },
  );

  it("opens the browser preview only for a cookie-bound template GET", async () => {
    const { response, next, transformIndexHtml } = await request("GET", previewPath, host, `nyxid_skill_setup_${setup}=${skill}`);
    expect(response.writeHead).toHaveBeenCalledExactlyOnceWith(200, {
      "Content-Type": "text/html; charset=utf-8",
      "Cache-Control": "no-store",
    });
    expect(transformIndexHtml).toHaveBeenCalledOnce();
    expect(response.end).toHaveBeenCalledWith(expect.stringContaining("/src/dev/template-sign-in-preview.tsx"));
    expect(next).not.toHaveBeenCalled();
  });

  it.each(["other.example:4317", "127.0.0.1:4318"])("rejects registration on an unapproved host %s", async requestHost => {
    const { response, next } = await request("POST", "/api/v1/auth/social/google", requestHost);
    expect(response.writeHead).toHaveBeenCalledExactlyOnceWith(403);
    expect(next).not.toHaveBeenCalled();
  });

  it.each(["PUT", "DELETE"])("keeps %s outside the preview", async method => {
    const { response, next } = await request(method);
    expect(response.writeHead).toHaveBeenCalledExactlyOnceWith(403);
    expect(next).not.toHaveBeenCalled();
  });

  it("passes an unbound GET to the normal handler", async () => {
    const { response, next, transformIndexHtml } = await request("GET");
    expect(next).toHaveBeenCalledOnce();
    expect(response.writeHead).not.toHaveBeenCalled();
    expect(transformIndexHtml).not.toHaveBeenCalled();
  });
});
