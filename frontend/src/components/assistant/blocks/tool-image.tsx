import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useEffect, useState } from "react";
import { ApiError } from "@/lib/api-client";
import { ImageOff } from "lucide-react";
import { GeneratedAttachment } from "./generated-attachment";
import { DocumentAttachment } from "./document-attachment";
import { assistantHttp } from "@/lib/assistant/assistant-http";
import { generatedAttachmentExpired } from "@/lib/assistant/attachment-errors";
import type { ChatImage } from "@/lib/assistant/chat-types";

/**
 * An image a tool returned during a turn. It is fetched through the
 * authenticated assistant client and shown from a local object URL, so the
 * owner-only attachment route never needs cookies or a public link.
 */
export function ToolImage({ image }: { readonly image: ChatImage }) {
  useUiTranslation();
  if (
    image.origin === "generated_artifact" ||
    (image.origin === "tool" && image.previewKind === "video") ||
    (image.origin && !["tool", "user_upload"].includes(image.origin))
  ) return <GeneratedAttachment attachment={image} />;
  if (image.expired) return <ExpiredAttachment source={image.origin === "tool" ? image.source : undefined} />;
  return ["image/png", "image/jpeg", "image/gif", "image/webp"].includes(image.contentType)
    ? <RasterAttachment image={image} />
    : <DocumentAttachment attachment={image} />;
}

function RasterAttachment({ image }: { readonly image: ChatImage }) {
  useUiTranslation();
  const [url, setUrl] = useState<string>();
  const [failed, setFailed] = useState(false);
  const [expired, setExpired] = useState(false);

  useEffect(() => {
    // Callers key each image by its attachment id, which maps to exactly one
    // endpoint, so state never needs resetting for a different image.
    let active = true;
    let objectUrl: string | undefined;
    assistantHttp(image.endpoint)
      .then((response) => response.blob())
      .then((blob) => {
        if (!active) return;
        objectUrl = URL.createObjectURL(blob);
        setUrl(objectUrl);
      })
      .catch((error: unknown) => {
        if (active) {
          setFailed(true);
          setExpired(error instanceof ApiError && error.errorCode === 12101);
        }
      });
    return () => {
      active = false;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [image.endpoint]);

  if (expired) return <ExpiredAttachment />;
  const alt = `Image from ${image.label}`;
  if (failed) {
    return (
      <div
        role="status"
        className="flex items-center gap-2 rounded-lg border border-hairline px-3 py-2 text-13 text-muted-foreground"
      >
        <ImageOff className="h-3.5 w-3.5" aria-hidden="true" />{translateUi("Image unavailable")}</div>
    );
  }
  if (!url) {
    return (
      <div
        role="status"
        aria-label={translateUi("Loading {{value1}}", { value1: alt.toLowerCase() })}
        className="h-40 w-64 animate-pulse rounded-lg border border-hairline bg-overlay/35"
      />
    );
  }
  return (
    <div className="space-y-1">
      <a href={url} target="_blank" rel="noopener noreferrer" className="block">
        <img
          src={url}
          alt={alt}
          className="max-h-80 max-w-full rounded-lg border border-hairline object-contain"
        />
      </a>
      {image.imageInput === "unavailable" && (
        <p role="status" className="max-w-sm text-13 text-muted-foreground">
          {image.imageInputReason === "model_text_only" || image.imageInputReason === "image_input_unsupported"
            ? translateUi("This model can’t view images. Choose an image-capable model or describe the image in text.")
            : image.imageInputReason === "guest_media_unavailable"
              ? translateUi("This guest image was saved in this chat but was unavailable to the model in that turn.")
            : image.origin === "tool" ? translateUi("The agent couldn't view this image.") : <>{translateUi("Image received. This agent version cannot view it, or it exceeds its image limits. Ask your agent to save it to a machine, or try a smaller image.")}</>}
        </p>
      )}
    </div>
  );
}

export function ExpiredAttachment({ source }: { readonly source?: string } = {}) {
  useUiTranslation();
  return <p role="status" className="rounded-lg border border-hairline px-3 py-2 text-13 text-muted-foreground">{source === "cma" ? generatedAttachmentExpired(source) : translateUi("Attachment expired per retention policy. Upload it again to continue.")}</p>;
}
