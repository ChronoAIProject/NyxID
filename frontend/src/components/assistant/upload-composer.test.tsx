vi.mock("./composer-editor", () => import("./composer-editor.test-support"));
import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { UploadComposer } from "./upload-composer";
import {
  createUploadDraft,
  removeUpload,
  uploadFile,
} from "@/lib/assistant/uploads";
import { useAssistantDraftStore } from "@/stores/assistant-draft-store";

vi.mock("@/lib/assistant/uploads", async (importOriginal) => ({
  // The real format allowlist and copy; only network calls are stubbed.
  ...(await importOriginal<typeof import("@/lib/assistant/uploads")>()),
  createUploadDraft: vi.fn().mockResolvedValue("nyxa-draft"),
  removeUpload: vi.fn().mockResolvedValue(undefined),
  uploadFile: vi.fn(),
}));
afterEach(() => vi.unstubAllGlobals());
const base = {
  active: false,
  sending: false,
  ownerUserId: "owner",
  draftKey: "screen:nyxagent:assistant",
  onStop: vi.fn(),
  onSend: vi.fn().mockResolvedValue(undefined),
};
const item = {
  id: "attachment-1",
  label: "notes.txt",
  content_type: "text/plain" as const,
  size: 5,
  origin: "user_upload" as const,
};
function choose(file = new File(["notes"], "notes.txt")) {
  fireEvent.change(screen.getByLabelText("Choose attachments"), {
    target: { files: [file] },
  });
}
beforeEach(() => {
  vi.clearAllMocks();
  useAssistantDraftStore.setState({ ownerUserId: null, drafts: {} });
  vi.mocked(uploadFile).mockResolvedValue(item);
});
describe("Assistant uploads composer", () => {
  it("rejects unsupported formats with the exact copy", async () => {
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    choose(new File(["svg"], "drawing.svg", { type: "image/svg+xml" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Format not supported. Please try again.");
    expect(uploadFile).not.toHaveBeenCalled();
  });

  it.each([
    ["photo.heic", "image/heic"],
    ["photo.HEIC", ""],
    ["archive.zip", "application/zip"],
    ["archive.zip", "application/x-zip-compressed"],
    ["scan.bmp", "image/bmp"],
    ["scan.tiff", "image/tiff"],
    ["clip.mp4", "video/mp4"],
    ["page.html", "text/html"],
    ["script.py", "text/x-python"],
    ["photo.png", "text/plain"],
  ])("rejects %s (%s) before uploading it", async (name, type) => {
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    choose(new File(["bytes"], name, { type }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/^Format not supported\. Please try again\.$/);
    expect(screen.getByRole("list", { name: "Attachments" })).toHaveTextContent(name);
    await act(async () => {});
    expect(uploadFile).not.toHaveBeenCalled();
    expect(createUploadDraft).not.toHaveBeenCalled();
  });

  it.each([
    ["photo.png", "image/png"],
    ["photo.jpeg", "image/jpeg"],
    ["camera.jfif", "image/jpeg"],
    ["loop.gif", "image/gif"],
    ["shot.webp", "image/webp"],
    ["paper.pdf", "application/pdf"],
    ["memo.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"],
    ["memo.docx", ""],
    ["notes.txt", "text/plain"],
    ["notes.md", "text/markdown"],
    ["data.json", "application/json"],
  ])("uploads the supported %s (%s)", async (name, type) => {
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    const file = new File(["bytes"], name, { type });
    choose(file);
    await screen.findByText("Ready");
    expect(uploadFile).toHaveBeenCalledWith(
      { kind: "conversations", id: "one" }, file, expect.any(AbortSignal), expect.any(Function),
    );
  });

  it("opens and closes an image preview", async () => {
    vi.mocked(uploadFile).mockResolvedValue({ ...item, id: "image-1", label: "photo.png", content_type: "image/png" });
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    choose(new File(["png"], "photo.png", { type: "image/png" }));
    await screen.findByText("Ready");
    const thumbnail = screen.getByRole("button", { name: "Preview photo.png" });
    fireEvent.click(thumbnail);
    const dialog = screen.getByRole("dialog", { name: "photo.png" });
    // Modal: focus moves inside and the composer behind it is hidden from assistive tech.
    await waitFor(() => expect(dialog).toContainElement(document.activeElement as HTMLElement));
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
    expect(dialog.querySelector("img")).toHaveAttribute("alt", "photo.png");
    fireEvent.click(screen.getByRole("button", { name: "Close preview" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByRole("textbox")).toBeInTheDocument();
  });

  it("closes the image preview with Escape", async () => {
    vi.mocked(uploadFile).mockResolvedValue({ ...item, label: "photo.png", content_type: "image/png" });
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    choose(new File(["png"], "photo.png", { type: "image/png" }));
    await screen.findByText("Ready");
    fireEvent.click(screen.getByRole("button", { name: "Preview photo.png" }));
    const dialog = screen.getByRole("dialog", { name: "photo.png" });
    // Radix closes on Escape pressed inside the focus-trapped dialog.
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("does not restore attachments after an admitted stream failure", async () => {
    const error = Object.assign(new Error("stream ended"), { admitted: true });
    const onSend = vi.fn().mockRejectedValue(error);
    render(<UploadComposer {...base} onSend={onSend} scope={{ kind: "conversations", id: "one" }} />);
    choose();
    await screen.findByText("Ready");
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    expect(screen.queryByRole("list", { name: "Attachments" })).not.toBeInTheDocument();
  });
  it("detaches submitted files while the reply streams so text guidance stays available", async () => {
    let finish!: () => void;
    const onSend = vi.fn().mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }))
      .mockResolvedValue(undefined);
    const { rerender } = render(<UploadComposer {...base} onSend={onSend} scope={{ kind: "conversations", id: "one" }} />);
    choose();
    await screen.findByText("Ready");
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    expect(onSend).toHaveBeenCalledWith("", { attachmentIds: [item.id], attachments: [item], conversationId: "one" });
    rerender(<UploadComposer {...base} onSend={onSend} active allowActiveInput sendLabel="Send guidance" scope={{ kind: "conversations", id: "one" }} />);
    expect(screen.queryByRole("list", { name: "Attachments" })).not.toBeInTheDocument();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Focus on the summary" } });
    const send = screen.getByRole("button", { name: "Send guidance" });
    expect(send).toBeEnabled();
    await act(async () => fireEvent.click(send));
    expect(onSend).toHaveBeenLastCalledWith("Focus on the summary", undefined);
    expect(removeUpload).not.toHaveBeenCalled();
    await act(async () => finish());
  });
  it("restores submitted files when admission fails", async () => {
    const onSend = vi.fn().mockRejectedValue(new Error("Turn not admitted"));
    render(<UploadComposer {...base} onSend={onSend} scope={{ kind: "conversations", id: "one" }} />);
    choose();
    await screen.findByText("Ready");
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    expect(screen.getByRole("list", { name: "Attachments" })).toHaveTextContent("notes.txt");
    expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
    expect(removeUpload).not.toHaveBeenCalled();
  });
  it("retries a refused send with the same text and attachment ids", async () => {
    const onSend = vi.fn()
      .mockRejectedValueOnce(new Error("The assistant is busy. Try again shortly."))
      .mockResolvedValue(undefined);
    render(<UploadComposer {...base} onSend={onSend} scope={{ kind: "conversations", id: "one" }} />);
    choose();
    await screen.findByText("Ready");
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Summarize" } });
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    const sent = { attachmentIds: [item.id], attachments: [item], conversationId: "one" };
    expect(onSend).toHaveBeenNthCalledWith(1, "Summarize", sent);
    // Not admitted: the chip and the text come back for the retry.
    expect(screen.getByRole("list", { name: "Attachments" })).toHaveTextContent("notes.txt");
    expect(screen.getByRole("textbox")).toHaveValue("Summarize");
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "Send message" })));
    expect(onSend).toHaveBeenNthCalledWith(2, "Summarize", sent);
    expect(screen.queryByRole("list", { name: "Attachments" })).not.toBeInTheDocument();
    expect(screen.getByRole("textbox")).toHaveValue("");
    expect(uploadFile).toHaveBeenCalledOnce();
    expect(removeUpload).not.toHaveBeenCalled();
  });
  it("creates a draft once, shows progress and sends attachment-only messages", async () => {
    let resolve!: (value: typeof item) => void;
    vi.mocked(uploadFile).mockImplementation(
      (_scope, _file, _signal, progress) => {
        progress(42);
        return new Promise((done) => {
          resolve = done;
        });
      },
    );
    render(
      <UploadComposer
        {...base}
        scope={{ kind: "conversations", agentId: "specialist" }}
      />,
    );
    choose();
    expect(await screen.findByText("Uploading 42%")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send message" })).toBeDisabled();
    await act(async () => resolve(item));
    expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() =>
      expect(base.onSend).toHaveBeenCalledWith("", {
        attachmentIds: [item.id],
        attachments: [item],
        conversationId: "nyxa-draft",
      }),
    );
    expect(createUploadDraft).toHaveBeenCalledWith("specialist");
    expect(removeUpload).not.toHaveBeenCalled();
  });
  it("queues a ten-file selection so extraction admission is not flooded", async () => {
    const completions: Array<() => void> = [];
    vi.mocked(uploadFile).mockImplementation(
      (_scope, file) =>
        new Promise((resolve) => {
          completions.push(() =>
            resolve({ ...item, id: file.name, label: file.name }),
          );
        }),
    );
    render(
      <UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />,
    );
    fireEvent.change(screen.getByLabelText("Choose attachments"), {
      target: {
        files: Array.from(
          { length: 10 },
          (_, i) => new File(["notes"], `${i}.txt`),
        ),
      },
    });
    for (let i = 0; i < 10; i++) {
      await waitFor(() => expect(uploadFile).toHaveBeenCalledTimes(i + 1));
      expect(
        screen.getByRole("button", { name: "Send message" }),
      ).toBeDisabled();
      await act(async () => completions[i]!());
    }
    expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() =>
      expect(base.onSend).toHaveBeenCalledWith("", {
        attachmentIds: Array.from({ length: 10 }, (_, i) => `${i}.txt`),
        attachments: Array.from({ length: 10 }, (_, i) => ({ ...item, id: `${i}.txt`, label: `${i}.txt` })),
        conversationId: "one",
      }),
    );
  });
  it("keeps per-file errors visible and prevents send until removed", async () => {
    vi.mocked(uploadFile).mockRejectedValue(
      new Error("Encrypted PDF. Export an unencrypted copy."),
    );
    render(
      <UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />,
    );
    choose(new File(["encrypted"], "private.pdf"));
    expect(await screen.findByRole("alert")).toHaveTextContent("Encrypted PDF");
    fireEvent.change(screen.getByRole("textbox"), {
      target: { value: "hello" },
    });
    expect(screen.getByRole("button", { name: "Send message" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "Remove private.pdf" }));
    expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
  });
  it("shows the server's unsupported-type rejection from the unrestricted picker", async () => {
    const message =
      "Bad request: Malformed or unsupported attachment. Use PDF, DOCX, UTF-8 text, PNG, JPEG, GIF or WebP.";
    class RefusedUpload {
      status = 400;
      responseText = JSON.stringify({ error: "bad_request", message });
      getResponseHeader = vi.fn(() => null);
      upload = {};
      onload?: () => void;
      onloadend?: () => void;
      open = vi.fn();
      setRequestHeader = vi.fn();
      abort = vi.fn();
      send() {
        this.onload?.();
        this.onloadend?.();
      }
    }
    vi.stubGlobal("XMLHttpRequest", RefusedUpload);
    try {
      // Exercise the real HTTP error decoder as well as the composer's alert.
      const actual = await vi.importActual<typeof import("@/lib/assistant/uploads")>(
        "@/lib/assistant/uploads",
      );
      vi.mocked(uploadFile).mockImplementation(actual.uploadFile);
      render(
        <UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />,
      );
      expect(screen.getByLabelText("Choose attachments")).not.toHaveAttribute("accept");
      choose(new File([new Uint8Array([0xff, 0xfe, 0xfd])], "drawing.txt", { type: "text/plain" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Format not supported. Please try again.");
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
      expect(screen.getByRole("button", { name: "Send message" })).toBeDisabled();
      expect(base.onSend).not.toHaveBeenCalled();
      fireEvent.click(screen.getByRole("button", { name: "Remove drawing.txt" }));
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
    } finally {
      vi.unstubAllGlobals();
    }
  });
  it("cancels ready and unfinished files with the message on request", async () => {
    vi.mocked(uploadFile).mockResolvedValueOnce(item).mockReturnValue(new Promise(() => {}));
    const { rerender } = render(<UploadComposer {...base} scope={{ kind: "conversations" }} clearRequest={0} />);
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Read these" } });
    choose();
    await screen.findByText("Ready");
    choose(new File(["later"], "later.txt"));
    await waitFor(() => expect(uploadFile).toHaveBeenCalledTimes(2));
    const unfinished = vi.mocked(uploadFile).mock.calls[1]![2];

    rerender(<UploadComposer {...base} scope={{ kind: "conversations" }} clearRequest={1} />);
    expect(screen.queryByRole("list", { name: "Attachments" })).not.toBeInTheDocument();
    expect(screen.getByRole("textbox")).toHaveValue("");
    expect(unfinished.aborted).toBe(true);
    expect(removeUpload).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ id: "nyxa-draft" }), item.id);

    // The composer goes on as new, and numbers files from one again.
    vi.mocked(uploadFile).mockResolvedValue(item);
    choose();
    expect(await screen.findByTitle(/@file-1 /)).toBeVisible();
  });

  it("supports paste and drop, deletes an unsent upload and scopes group files", async () => {
    render(
      <UploadComposer {...base} scope={{ kind: "groups", id: "group-one" }} />,
    );
    fireEvent.paste(screen.getByRole("textbox"), {
      clipboardData: { files: [new File(["notes"], "notes.txt")] },
    });
    await screen.findByText("Ready");
    fireEvent.click(screen.getByRole("button", { name: "Remove notes.txt" }));
    expect(removeUpload).toHaveBeenCalledWith(
      { kind: "groups", id: "group-one" },
      item.id,
    );
    fireEvent.drop(screen.getByRole("textbox"), {
      dataTransfer: { files: [new File(["notes"], "notes.txt")] },
    });
    await screen.findByText("Ready");
    expect(uploadFile).toHaveBeenCalledTimes(2);
    expect(createUploadDraft).not.toHaveBeenCalled();
  });
  it("gives two separately pasted images distinct chip labels", async () => {
    vi.mocked(uploadFile).mockImplementation(async (_scope, file) => ({
      ...item, id: file.name, label: file.name, content_type: "image/jpeg",
    }));
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    for (let i = 0; i < 2; i++) {
      fireEvent.paste(screen.getByRole("textbox"), {
        clipboardData: { files: [new File(["jpg"], "image.jpeg", { type: "image/jpeg" })] },
      });
      await waitFor(() => expect(screen.getAllByText("Ready")).toHaveLength(i + 1));
    }
    for (const name of ["pasted-image-1.jpg", "pasted-image-2.jpg"]) {
      expect(screen.getByRole("button", { name: `Remove ${name}` })).toBeInTheDocument();
      expect(screen.getByRole("button", { name: `Preview ${name}` })).toBeInTheDocument();
    }
  });
  it("attaches a long paste as a file, references it at the caret and names it in the prompt", async () => {
    vi.mocked(uploadFile).mockImplementation(async (_scope, file) => ({
      ...item, id: file.name, label: file.name,
    }));
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    const textbox = screen.getByRole("textbox");
    const wall = Array.from({ length: 8 }, (_, line) => `line ${String(line)}`).join("\n");
    fireEvent.paste(textbox, { clipboardData: { files: [], items: [], getData: () => wall } });
    expect(textbox).toHaveValue("@text-1 ");
    await screen.findByText("Ready");
    expect(vi.mocked(uploadFile).mock.calls[0]?.[1]).toMatchObject({ name: "pasted-text-1.txt", type: "text/plain" });
    // A short paste stays ordinary text.
    fireEvent.paste(textbox, { clipboardData: { files: [], items: [], getData: () => "short" } });
    expect(uploadFile).toHaveBeenCalledTimes(1);
    fireEvent.change(textbox, { target: { value: "Summarize @text-1 please" } });
    fireEvent.click(screen.getByRole("button", { name: "Send message" }));
    await waitFor(() =>
      expect(base.onSend).toHaveBeenCalledWith('Summarize pasted text "pasted-text-1.txt" please', expect.objectContaining({
        attachmentIds: ["pasted-text-1.txt"],
      })),
    );
  });

  it("restores a long paste inline when the composer comes back, never a dangling handle", async () => {
    vi.mocked(uploadFile).mockImplementation(async (_scope, file) => ({
      ...item, id: file.name, label: file.name,
    }));
    const props = { ...base, draftKey: "conv:nyxa-thread" };
    const { unmount } = render(<UploadComposer {...props} scope={{ kind: "conversations", id: "one" }} />);
    const wall = Array.from({ length: 8 }, (_, line) => `line ${String(line)}`).join("\n");
    fireEvent.paste(screen.getByRole("textbox"), { clipboardData: { files: [], items: [], getData: () => wall } });
    await screen.findByText("Ready");
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Summarize @text-1" } });
    unmount();
    render(<UploadComposer {...props} scope={{ kind: "conversations", id: "one" }} />);
    expect(screen.getByRole("textbox")).toHaveValue(`Summarize ${wall}`);
  });

  it("lets the writer mention an attached image, and drops the mention with the file", async () => {
    vi.mocked(uploadFile).mockImplementation(async (_scope, file) => ({
      ...item, id: file.name, label: file.name, content_type: "image/png",
    }));
    render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
    choose(new File(["png"], "chart.png", { type: "image/png" }));
    await screen.findByText("Ready");
    expect(screen.getByTitle("chart.png · Type @image-1 to refer to this file")).toBeInTheDocument();
    const textbox = screen.getByRole<HTMLTextAreaElement>("textbox");
    fireEvent.change(textbox, { target: { value: "see @im" } });
    textbox.setSelectionRange(7, 7);
    fireEvent.select(textbox);
    const list = await screen.findByRole("listbox", { name: "Mention an agent or attachment" });
    fireEvent.click(within(list).getByText("@image-1"));
    expect(textbox).toHaveValue("see @image-1 ");
    fireEvent.click(screen.getByRole("button", { name: "Remove chart.png" }));
    await waitFor(() => expect(textbox).toHaveValue("see "));
  });

  it("aborts pending uploads on conversation change without attaching them to the next", async () => {
    vi.mocked(uploadFile).mockImplementation(() => new Promise(() => {}));
    const { rerender } = render(
      <UploadComposer
        key="one"
        {...base}
        scope={{ kind: "conversations", id: "one" }}
      />,
    );
    choose();
    await waitFor(() => expect(uploadFile).toHaveBeenCalled());
    const signal = vi.mocked(uploadFile).mock.calls[0]![2];
    rerender(
      <UploadComposer
        key="two"
        {...base}
        draftKey="conv:two"
        scope={{ kind: "conversations", id: "two" }}
      />,
    );
    expect(signal.aborted).toBe(true);
    expect(screen.queryByText("notes.txt")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Send message" })).not.toBeInTheDocument();
  });
});

it("keeps the paperclip and chips inside the composer and highlights file drops", async () => {
  render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
  const box = screen.getByRole("textbox").closest("[data-composer-input]")!;
  expect(box).toContainElement(screen.getByRole("button", { name: "Attach files" }));
  expect(screen.queryByText(/Images and documents ·/)).not.toBeInTheDocument();
  fireEvent.dragEnter(box, { dataTransfer: { types: ["Files"] } });
  expect(screen.getByRole("status")).toHaveTextContent("Drop files to attach");
  fireEvent.drop(box, { dataTransfer: { files: [new File(["notes"], "notes.txt")] } });
  await screen.findByText("Ready");
  expect(box).toContainElement(screen.getByRole("list", { name: "Attachments" }));
  expect(screen.queryByText("Drop files to attach")).not.toBeInTheDocument();
});

it("does not admit drops or paste while the turn is active", async () => {
  render(<UploadComposer {...base} active scope={{ kind: "groups", id: "group" }} />);
  const box = screen.getByRole("textbox").closest("[data-composer-input]")!;
  expect(screen.getByRole("button", { name: "Attach files" })).toBeDisabled();
  fireEvent.dragEnter(box, { dataTransfer: { types: ["Files"] } });
  fireEvent.drop(box, { dataTransfer: { files: [new File(["notes"], "notes.txt")] } });
  fireEvent.paste(box, { clipboardData: { files: [new File(["notes"], "notes.txt")] } });
  await act(async () => {});
  expect(uploadFile).not.toHaveBeenCalled();
  expect(screen.queryByText("Drop files to attach")).not.toBeInTheDocument();
});

it("reports the file size limit inline without starting an upload", async () => {
  render(<UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />);
  const file = new File(["x"], "huge.pdf");
  Object.defineProperty(file, "size", { value: 20 * 1024 * 1024 + 1 });
  choose(file);
  expect(await screen.findByRole("alert")).toHaveTextContent("20 MB");
  expect(uploadFile).not.toHaveBeenCalled();
});

function microphoneFixture() {
  const stop = vi.fn();
  const track = Object.assign(new EventTarget(), { stop });
  const stream = {
    getTracks: () => [track],
    getAudioTracks: () => [track],
  } as unknown as MediaStream;
  const get = vi.fn().mockResolvedValue(stream);
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia: get } });
  return { stop, stream, get };
}
it("prepares microphone in the first gesture, then adopts one draft without losing typed state", async () => {
  const media = microphoneFixture();
  const onVoice = vi.fn(
    async (
      _id: string,
      preparation?: import("@/lib/microphone-capture").PreparedMicrophone,
    ) => {
      preparation?.handoff();
      preparation?.close();
    },
  );
  render(
    <UploadComposer
      {...base}
      scope={{ kind: "conversations", agentId: "specialist" }}
      onVoice={onVoice}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  expect(media.get).toHaveBeenCalledOnce();
  expect(createUploadDraft).not.toHaveBeenCalled();
  await waitFor(() =>
    expect(onVoice).toHaveBeenCalledWith(
      "nyxa-draft",
      expect.objectContaining({ isTransferred: true }),
    ),
  );
  expect(createUploadDraft).toHaveBeenCalledOnce();
  expect(base.onSend).not.toHaveBeenCalled();
  expect(media.stop).toHaveBeenCalledOnce();
});
it("pending permission cancellation fences late denial without showing spurious errors", async () => {
  const media = microphoneFixture();
  let deny!: (e: unknown) => void;
  media.get.mockImplementationOnce(
    () =>
      new Promise((_resolve, reject) => {
        deny = reject;
      }),
  );
  const onVoice = vi.fn();
  render(
    <UploadComposer
      {...base}
      scope={{ kind: "conversations" }}
      onVoice={onVoice}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  await act(async () => deny(new DOMException("cancelled", "NotAllowedError")));
  expect(onVoice).not.toHaveBeenCalled();
  expect(createUploadDraft).not.toHaveBeenCalled();
  expect(screen.queryByRole("alert")).not.toBeInTheDocument();
});
it("sync unsupported/busy microphone failure is announced without unhandled handler rejection", async () => {
  const media = microphoneFixture();
  media.get.mockImplementationOnce(() => {
    throw new DOMException("secret", "NotReadableError");
  });
  render(
    <UploadComposer
      {...base}
      scope={{ kind: "conversations" }}
      onVoice={vi.fn()}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "busy or was disconnected",
  );
  expect(createUploadDraft).not.toHaveBeenCalled();
});
it("unmount while draft creation waits closes capture and suppresses late handoff", async () => {
  const media = microphoneFixture();
  let resolve!: (id: string) => void;
  vi.mocked(createUploadDraft).mockImplementationOnce(
    () =>
      new Promise((done) => {
        resolve = done;
      }),
  );
  const onVoice = vi.fn();
  const view = render(
    <UploadComposer
      {...base}
      scope={{ kind: "conversations" }}
      onVoice={onVoice}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Open voice call" }));
  await waitFor(() => expect(createUploadDraft).toHaveBeenCalledOnce());
  view.unmount();
  expect(media.stop).toHaveBeenCalledOnce();
  await act(async () => resolve("late"));
  expect(onVoice).not.toHaveBeenCalled();
});

it.each([
  ["notes.md", ""],
  ["notes.markdown", "application/octet-stream"],
  ["data.JSON", "application/octet-stream"],
  ["report.PDF", ""],
  ["table.csv", "application/vnd.ms-excel"],
  ["table.csv", ""],
  ["notes.text", "text/plain"],
  ["README", ""],
])("lets the server classify %s with browser MIME %s", async (name, type) => {
  render(
    <UploadComposer {...base} scope={{ kind: "conversations", id: "one" }} />,
  );
  const picker = screen.getByLabelText("Choose attachments");
  expect(picker).not.toHaveAttribute("accept");
  const file = new File(["fixture bytes"], name, { type });
  choose(file);
  await screen.findByText("Ready");
  expect(uploadFile).toHaveBeenCalledWith(
    { kind: "conversations", id: "one" },
    file,
    expect.any(AbortSignal),
    expect.any(Function),
  );
  expect(screen.getByRole("button", { name: "Send message" })).toBeEnabled();
});
