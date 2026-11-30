import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { ApiError } from "@/lib/api-client";
import { useState } from "react";
import { Download, FileText } from "lucide-react";
import { assistantHttp } from "@/lib/assistant/assistant-http";
import { generatedAttachmentExpired } from "@/lib/assistant/attachment-errors";
import { useAttachmentExpiry } from "@/lib/assistant/use-attachment-expiry";
import type { ChatImage } from "@/lib/assistant/chat-types";

/** Documents download only on demand; transcript rendering never loads every file. */
export function DocumentAttachment({
  attachment,
}: {
  readonly attachment: ChatImage;
}) {
  useUiTranslation();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const [expired, setExpired] = useState(false);
  const cma = attachment.origin === "tool" && attachment.source === "cma";
  const locallyExpired = useAttachmentExpiry(cma ? attachment.expiresAt : undefined);
  async function download() {
    if (busy) return;
    setBusy(true);
    setError(false);
    try {
      const response = await assistantHttp(attachment.endpoint);
      const url = URL.createObjectURL(await response.blob());
      const link = document.createElement("a");
      link.href = url;
      link.download = attachment.label;
      link.rel = "noopener noreferrer";
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (error) {
      setError(true);
      setExpired(error instanceof ApiError && (error.errorCode === 12101 || error.status === 410));
    } finally {
      setBusy(false);
    }
  }
  if (cma && (attachment.expired || locallyExpired || expired)) {
    return <p role="status" className="text-13 text-muted-foreground">{generatedAttachmentExpired(attachment.source)}</p>;
  }
  return (
    <div className="min-w-0 space-y-1">
      <button
        type="button"
        onClick={() => void download()}
        disabled={busy}
        className="flex max-w-full items-center gap-2 rounded-lg border border-hairline bg-card px-3 py-2 text-13 disabled:opacity-50"
      >
        <FileText className="h-4 w-4 shrink-0" />
        <span className="truncate">{attachment.label}</span>
        <Download
          className="h-3 w-3 shrink-0 text-muted-foreground"
          aria-label={busy ? translateUi("Downloading") : translateUi("Download")}
        />
      </button>
      {attachment.pdf && (
        <p role="status" className="text-13 text-muted-foreground">
          {translateUi("PDF pages with text: {{pages}}", { pages: attachment.pdf.text_pages.join(", ") || "—" })}
          {" · "}{translateUi("Pages sent as images: {{pages}}", { pages: attachment.pdf.image_pages.join(", ") || "—" })}
          {attachment.pdf.unread_pages.length > 0 && <>
            {" · "}{translateUi("Pages without text or confirmed image delivery: {{pages}}", { pages: attachment.pdf.unread_pages.join(", ") })}
          </>}
        </p>
      )}
      {error && (
        <p role="status" className="text-13 text-muted-foreground">
          {expired ? translateUi("Attachment expired per retention policy. Upload it again to continue.") : translateUi("Attachment unavailable or expired. Upload it again.")}
        </p>
      )}
    </div>
  );
}
