import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import { GeneratedAttachment } from "./generated-attachment";
import { ToolImage } from "./tool-image";
import { assistantHttp } from "@/lib/assistant/assistant-http";
import { clearGeneratedAttachmentCache } from "@/lib/assistant/generated-attachment-cache";
import { ApiError } from "@/lib/api-client";
import { appI18n, appLanguageReady } from "@/i18n";
vi.mock("@/lib/assistant/assistant-http", () => ({ assistantHttp: vi.fn() }));
const file = {
  id: "movie",
  origin: "generated_artifact",
  endpoint: "/private/movie",
  contentType: "video/mp4",
  label: "Sandbox",
  filename: "movie.mp4",
  previewKind: "video",
  size: 42,
  resultVersion: "2",
};
beforeAll(async () => {
  // Load real catalogs before the per-test object-URL stub is installed.
  await appLanguageReady;
  await appI18n.loadLanguages(["zh-CN", "zh-TW"]);
});
beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IntersectionObserver", undefined);
  vi.stubGlobal("URL", {
    createObjectURL: vi.fn(() => "blob:private"),
    revokeObjectURL: vi.fn(),
  });
  vi.mocked(assistantHttp).mockImplementation(
    async () => new Response("video bytes"),
  );
});
afterEach(async () => {
  cleanup();
  clearGeneratedAttachmentCache();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  await appI18n.changeLanguage("en");
});
it("renders supported video controls and a download when preview decoding fails", async () => {
  render(<GeneratedAttachment attachment={file} />);
  const video = await screen.findByLabelText("Preview movie.mp4");
  expect(video).toHaveAttribute("controls");
  expect(screen.getByText(/Revision 2/)).toBeInTheDocument();
  fireEvent.error(video);
  expect(screen.getByText(/could not decode/)).toBeInTheDocument();
  expect(screen.getByRole("link", { name: /Download/ })).toHaveAttribute(
    "download",
    "movie.mp4",
  );
});
it("opens a verified CMA tool video through the private attachment route", async () => {
  render(<ToolImage image={{ ...file, origin: "tool", resultVersion: undefined }} />);
  expect(await screen.findByLabelText("Preview movie.mp4")).toHaveAttribute("controls");
  expect(assistantHttp).toHaveBeenCalledWith(file.endpoint, expect.anything());
  expect(screen.getByRole("link", { name: /Download/ })).toHaveAttribute("download", "movie.mp4");
});
it("falls back safely for future preview, MIME and origin values without fetching on mount", () => {
  const view = render(
    <GeneratedAttachment attachment={{ ...file, previewKind: "future" }} />,
  );
  expect(screen.getByText(/Preview unavailable/)).toBeInTheDocument();
  view.rerender(
    <GeneratedAttachment
      attachment={{ ...file, contentType: "video/future" }}
    />,
  );
  view.rerender(
    <GeneratedAttachment attachment={{ ...file, origin: "future" }} />,
  );
  expect(assistantHttp).not.toHaveBeenCalled();
});
it("does not fetch an expired file", () => {
  render(<GeneratedAttachment attachment={{ ...file, expired: true }} />);
  expect(screen.getByText(/has expired/)).toBeInTheDocument();
  expect(assistantHttp).not.toHaveBeenCalled();
});

it("asks for the saved CMA worker file when a video copy expired", () => {
  render(<GeneratedAttachment attachment={{ ...file, source: "cma", expired: true }} />);
  expect(screen.getByRole("status")).toHaveTextContent(/saved worker file/);
  expect(screen.getByRole("status")).not.toHaveTextContent(/new result/);
  expect(assistantHttp).not.toHaveBeenCalled();
});

it("uses the same CMA recovery copy when the private read returns HTTP 410", async () => {
  const { ApiError } = await import("@/lib/api-client");
  vi.mocked(assistantHttp).mockRejectedValue(new ApiError(410, {
    error: "attachment_expired",
    error_code: 12101,
    message: "Attachment expired per retention policy.",
  }));
  render(<GeneratedAttachment attachment={{ ...file, source: "cma" }} />);
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(/saved worker file/));
});

it.each(["video", "opaque"] as const)("recovers a %s CMA copy from history, local expiry and HTTP 410", async (kind) => {
  for (const cause of ["history", "local", "http"] as const) {
    if (cause === "http") vi.mocked(assistantHttp).mockRejectedValue(new ApiError(410, {
      error: "attachment_expired", error_code: 12101, message: "Upload it again.",
    }));
    const view = render(<ToolImage image={{
      ...file,
      id: `${kind}-${cause}`,
      endpoint: `/private/${kind}-${cause}`,
      origin: "tool",
      label: "movie.mp4",
      source: "cma",
      resultVersion: undefined,
      previewKind: kind === "video" ? "video" : undefined,
      contentType: kind === "video" ? "video/mp4" : "application/octet-stream",
      expired: cause === "history",
      expiresAt: cause === "local" ? "2000-01-01T00:00:00Z" : undefined,
    }} />);
    if (cause === "http") {
      // The opaque path requests bytes only when the owner clicks Download.
      if (kind === "opaque") fireEvent.click(screen.getByRole("button", { name: /movie.mp4/ }));
    }
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("deliver the existing saved worker file again, if it is still available"));
    expect(screen.getByRole("status")).not.toHaveTextContent(/Upload it again|generate it again|new result/);
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
    view.unmount();
  }
});

it.each([
  ["video", 410, 1000],
  ["video", 400, 12101],
  ["opaque", 410, 1000],
  ["opaque", 400, 12101],
] as const)("makes %s CMA expiry terminal for HTTP %s / code %s", async (kind, status, code) => {
  vi.mocked(assistantHttp).mockRejectedValue(new ApiError(status, {
    error: "attachment_expired", error_code: code, message: "Upload it again.",
  }));
  render(<ToolImage image={{
    ...file, origin: "tool", source: "cma", label: "movie.mp4",
    previewKind: kind === "video" ? "video" : undefined,
    contentType: kind === "video" ? "video/mp4" : "application/octet-stream",
  }} />);
  if (kind === "opaque") fireEvent.click(screen.getByRole("button", { name: /movie.mp4/ }));
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(/saved worker file/));
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
  expect(screen.queryByRole("link")).not.toBeInTheDocument();
  expect(assistantHttp).toHaveBeenCalledTimes(1);
});

it.each(["video", "opaque"] as const)("can retry a transient %s CMA read failure", async (kind) => {
  vi.mocked(assistantHttp).mockRejectedValueOnce(new ApiError(503, {
    error: "temporarily_unavailable", error_code: 1002, message: "Temporarily unavailable.",
  }));
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  render(<ToolImage image={{
    ...file, origin: "tool", source: "cma", label: "movie.mp4",
    previewKind: kind === "video" ? "video" : undefined,
    contentType: kind === "video" ? "video/mp4" : "application/octet-stream",
  }} />);
  if (kind === "opaque") fireEvent.click(screen.getByRole("button", { name: /movie.mp4/ }));
  await waitFor(() => expect(screen.getByRole("status")).not.toHaveTextContent(/Loading|Downloading/));
  expect(screen.getByRole("status")).toHaveTextContent("The attachment could not be loaded. Try loading it again.");
  expect(screen.getByRole("status")).not.toHaveTextContent(/Upload it again|expired|saved worker file/);
  fireEvent.click(screen.getByRole("button", { name: kind === "video" ? "Load attachment again" : /movie.mp4/ }));
  if (kind === "video") await screen.findByLabelText("Preview movie.mp4");
  else await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
  expect(assistantHttp).toHaveBeenCalledTimes(2);
});

const failureCopies = [
  {
    language: "en",
    transient: "The attachment could not be loaded. Try loading it again.",
    denied: "You are not authorized to read this attachment. Sign in as its owner.",
    missing: "This attachment was not found in this conversation.",
  },
  {
    language: "zh-CN",
    transient: "无法加载附件。请重试。",
    denied: "你无权读取此附件。请以附件所有者的身份登录。",
    missing: "在此对话中找不到该附件。",
  },
  {
    language: "zh-TW",
    transient: "無法載入附件。請重試。",
    denied: "你無權讀取此附件。請以附件擁有者的身分登入。",
    missing: "在此對話中找不到該附件。",
  },
] as const;

it.each(failureCopies.flatMap(({ language, transient, denied, missing }) => [
  [language, 503, transient],
  [language, 401, denied],
  [language, 403, denied],
  [language, 404, missing],
] as const))("localizes %s inline and opaque CMA HTTP %s failures", async (language, status, copy) => {
  await appI18n.changeLanguage(language);
  vi.mocked(assistantHttp).mockRejectedValue(new ApiError(status, {
    error: "attachment_unavailable", error_code: 1002, message: "Upload it again.",
  }));
  for (const kind of ["video", "opaque"] as const) {
    const view = render(<ToolImage image={{
      ...file, origin: "tool", source: "cma", label: "movie.mp4",
      endpoint: `/private/${language}-${status}-${kind}`,
      previewKind: kind === "video" ? "video" : undefined,
      contentType: kind === "video" ? "video/mp4" : "application/octet-stream",
    }} />);
    if (kind === "opaque") fireEvent.click(screen.getByRole("button", { name: /movie.mp4/ }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(copy));
    expect(screen.getByRole("status")).not.toHaveTextContent(/Upload it again|重新上传|重新上傳|saved worker file/);
    expect(screen.getByRole("button")).toBeEnabled();
    view.unmount();
  }
});

it.each([503, 410])("preserves ordinary document guidance for HTTP %s", async (status) => {
  vi.mocked(assistantHttp).mockRejectedValue(new ApiError(status, {
    error: "attachment_unavailable", error_code: status === 410 ? 12101 : 1002, message: "Unavailable.",
  }));
  render(<ToolImage image={{
    ...file, origin: "tool", label: "ordinary.txt", previewKind: undefined,
    contentType: "text/plain",
  }} />);
  expect(assistantHttp).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: /ordinary.txt/ }));
  const copy = status === 410
    ? "Attachment expired per retention policy. Upload it again to continue."
    : "Attachment unavailable or expired. Upload it again.";
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(copy));
  expect(screen.getByRole("button", { name: /ordinary.txt/ })).toBeEnabled();
});

function observeVisibility() {
  const observed = new Map<Element, (visible: boolean) => void>();
  vi.stubGlobal("IntersectionObserver", class {
    readonly callback: IntersectionObserverCallback;
    constructor(callback: IntersectionObserverCallback) {
      this.callback = callback;
    }
    observe(element: Element) {
      observed.set(element, (visible) => this.callback(
        [{
          target: element,
          isIntersecting: visible,
          boundingClientRect: { height: 320 },
        } as IntersectionObserverEntry],
        this as unknown as IntersectionObserver,
      ));
    }
    disconnect = vi.fn();
  });
  return observed;
}

it("releases offscreen cards so every preview in an eight-file reply can load", async () => {
  const observed = observeVisibility();
  render(<>{Array.from({ length: 8 }, (_, n) => (
    <GeneratedAttachment key={n} attachment={{ ...file, id: String(n), endpoint: `/private/${n}`, filename: `movie-${n}.mp4` }} />
  ))}</>);
  expect(assistantHttp).not.toHaveBeenCalled();
  const cards = [...observed.values()];
  act(() => cards.forEach((show) => show(true)));
  await screen.findByLabelText("Preview movie-7.mp4");
  expect(assistantHttp).toHaveBeenCalledTimes(8);
  act(() => {
    cards.slice(0, 4).forEach((show) => show(false));
    cards.slice(4).forEach((show) => show(true));
  });
  await screen.findByLabelText("Preview movie-7.mp4");
  expect(assistantHttp).toHaveBeenCalledTimes(8);
  expect(screen.queryByLabelText("Preview movie-0.mp4")).not.toBeInTheDocument();
  expect([...observed.keys()][0]).toHaveStyle({ minHeight: "320px" });
  act(() => {
    cards.slice(4).forEach((show) => show(false));
    cards[0]!(true);
  });
  await waitFor(() => expect(screen.getByLabelText("Preview movie-0.mp4")).toBeInTheDocument());
});

it("restores an offscreen download link without automatically downloading again", async () => {
  const observed = observeVisibility();
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  render(<GeneratedAttachment attachment={{ ...file, previewKind: "download", contentType: "application/octet-stream" }} />);
  const show = [...observed.values()][0]!;
  act(() => show(true));
  fireEvent.click(screen.getByRole("button", { name: /Download/ }));
  await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
  act(() => show(false));
  clearGeneratedAttachmentCache();
  act(() => show(true));
  await screen.findByRole("link", { name: /Download/ });
  expect(assistantHttp).toHaveBeenCalledTimes(2);
  expect(click).toHaveBeenCalledTimes(1);
});
