import { getFormattingLocale } from "@/lib/formatting-locale";
import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { ChevronDown, Info } from "lucide-react";
import {
  formatAuthDeviceUserCodeInput,
  type PreviewAuthDeviceResponse,
} from "@/schemas/auth-device";
import {
  formatAuthDeviceRelativeTime,
  formatWebAuthDeviceRemaining,
} from "@/lib/auth-device-time";
import { cn } from "@/lib/utils";

export function LoginDeviceShell({
  children,
}: {
  readonly children: React.ReactNode;
}) {
  useUiTranslation();
  return (
    <main className="flex min-h-dvh items-start justify-center bg-background px-4 py-8 text-foreground sm:items-center sm:py-10">
      <div className="flex w-full max-w-xl flex-col gap-5">{children}</div>
    </main>
  );
}

export function ApprovalCaution() {
  const { t } = useUiTranslation();
  return (
    <div className="flex items-start gap-2 px-1 text-12 leading-relaxed text-muted-foreground">
      <Info className="mt-0.5 size-4 shrink-0" />
      <p>{t("Only approve if you started this sign-in.")}{" "}
        <span className="font-medium text-destructive">{t("If anything looks unfamiliar, reject it.")}</span>
      </p>
    </div>
  );
}

export function PreviewPanel({
  preview,
  remainingSeconds,
  userCode,
  requestedProfile,
  detailsOpen,
  onDetailsOpenChange,
}: {
  readonly preview: PreviewAuthDeviceResponse;
  readonly remainingSeconds: number | null;
  readonly userCode: string;
  readonly requestedProfile?: string | null;
  readonly detailsOpen: boolean;
  readonly onDetailsOpenChange: (open: boolean) => void;
}) {
  const { t } = useUiTranslation();
  const expired = remainingSeconds === 0;
  const verifiedIp = preview.client_ip_attribution === "verified";
  const unverifiedIp = preview.client_ip_attribution === "unverified";
  const networkRelation =
    preview.network_relation ??
    (preview.same_ip_as_viewer === true
      ? "same_ip"
      : preview.same_ip_as_viewer === false
        ? "different_ip"
        : null);
  const localTimezone = browserTimezone();
  const reportedTimezoneDiffers =
    preview.client_timezone !== null &&
    localTimezone !== null &&
    preview.client_timezone.toLowerCase() !== localTimezone.toLowerCase();
  const differsFromIp = preview.client_timezone !== null &&
    preview.client_timezone_matches_ip === false;
  const timezoneDiffers = reportedTimezoneDiffers || differsFromIp;
  const timezoneValue = preview.client_timezone
    ? timezoneDiffers
      ? t(reportedTimezoneDiffers
          ? differsFromIp
            ? "{{zone}} · differs from this device and IP location"
            : "{{zone}} · differs from this device"
          : "{{zone}} · differs from IP location", { zone: preview.client_timezone })
      : preview.client_timezone
    : t("Not reported");
  const location = formatVerifiedLocation(preview);
  const screenDescription = formatScreenDescription(preview);
  const originValue = initiatingOriginValue(preview);
  const appDescription =
    preview.client_app ??
    t({
      cli: "CLI client",
      browser: "Browser client",
      mobile: "Mobile client",
      unknown: "Not identified",
    }[preview.client_kind]);
  // Upstream's caution sentence owns one accent. Keep at most one additional
  // value tint, prioritizing the security signal over recognition details.
  const originTone: DetailValueTone = originValue ? "danger" : "default";
  const timezoneTone: DetailValueTone =
    !originValue && timezoneDiffers ? "warning" : "default";
  const expiryTone: DetailValueTone =
    originValue || timezoneDiffers
      ? "default"
      : expired
        ? "danger"
        : remainingSeconds !== null && remainingSeconds <= 60
          ? "warning"
          : "default";

  return (
    <section className="space-y-3" aria-label={t("Request details")}>
      <div
        data-sensitive
        className="rounded-lg border border-border bg-background px-4 py-5 text-center"
      >
        <span className="sr-only">{t("User code: ")}</span>
        <p className="font-mono text-28 font-medium tracking-widest">
          {formatAuthDeviceUserCodeInput(userCode)}
        </p>
        <p
          className={cn(
            "mt-2 text-11 text-muted-foreground",
            expiryTone === "danger" && "text-destructive",
            expiryTone === "warning" && "text-warning",
          )}
        >
          {expired
            ? t("Expired")
            : remainingSeconds === null
              ? t("Checking expiry…")
              : t("Expires in {{value}}", { value: formatWebAuthDeviceRemaining(remainingSeconds) })}
        </p>
      </div>
      <div className="flex flex-wrap items-center justify-center gap-x-2 gap-y-1 text-12">
        <span className="text-muted-foreground">{t("Requester")}</span>
        <span className="min-w-0 break-words font-medium">
          {preview.client_label ?? preview.client_app ?? t("Requesting device")}
        </span>
        <span className="font-mono text-11 text-muted-foreground">
          {verifiedIp && preview.client_ip
            ? preview.client_ip
            : unverifiedIp
              ? t("IP not verified")
              : t("IP unavailable")}
        </span>
      </div>
      {/* Reported origin can be forged: show negative signals, never a trust badge. */}
      {originValue && (
        <div className="rounded-lg border border-destructive/20 bg-destructive/5">
          <ApprovalDetailRow
            label={t("Started from")}
            value={originValue}
            tone={originTone}
          />
        </div>
      )}
      {timezoneDiffers && (
        <ApprovalDetailRow
          label={t("Timezone")}
          value={timezoneValue}
          tone={timezoneTone}
        />
      )}
      <details
        className="group rounded-lg border border-border/50"
        open={detailsOpen}
        onToggle={(event) => onDetailsOpenChange(event.currentTarget.open)}
      >
        <summary className="flex cursor-pointer list-none items-center justify-between gap-3 px-3 py-2.5 text-12 text-muted-foreground hover:text-foreground">{t("Request details")}<ChevronDown
            aria-hidden="true"
            className="size-3.5 transition-transform group-open:rotate-180"
          />
        </summary>
        <div className="divide-y divide-border/30 border-t border-border/50">
          <ApprovalDetailRow
            label={t("Status")}
            value={t(capitalize(preview.status))}
          />
          <ApprovalDetailRow
            label={t("Location")}
            value={verifiedIp ? (location ?? t("Not available")) : t("Not available")}
          />
          <ApprovalDetailRow
            label={t("Network")}
            value={
              verifiedIp
                ? formatNetworkRelation(networkRelation)
                : t("Not available")
            }
          />
          {unverifiedIp && preview.client_ip && (
            <ApprovalDetailRow
              label={t("Reported IP")}
              value={t("{{ip}} · unverified", { ip: preview.client_ip })}
              mono
            />
          )}
          <ApprovalDetailRow
            label={t("Requested")}
            value={`${formatAuthDeviceRelativeTime(preview.initiated_at)} · ${formatAbsoluteDateTime(preview.initiated_at)}`}
          />
          <ApprovalDetailRow
            label={t("Reported model")}
            value={preview.client_model ?? t("Not provided")}
          />
          <ApprovalDetailRow label={t("Reported client")} value={appDescription} />
          <ApprovalDetailRow
            label={t("Platform")}
            value={preview.client_platform ?? t("Not identified")}
          />
          {requestedProfile && (
            <ApprovalDetailRow
              label={t("Requested profile")}
              value={requestedProfile}
            />
          )}
          <ApprovalDetailRow
            label={t("Form factor")}
            value={
              preview.client_form_factor
                ? t(capitalize(preview.client_form_factor))
                : t("Not reported")
            }
          />
          {!timezoneDiffers && (
            <ApprovalDetailRow label={t("Timezone")} value={timezoneValue} />
          )}
          <ApprovalDetailRow
            label={t("Locale")}
            value={preview.client_locale ?? t("Not reported")}
          />
          <ApprovalDetailRow
            label={t("Screen")}
            value={screenDescription ?? t("Not reported")}
          />
          <ApprovalDetailRow
            label={t("Processor")}
            value={
              preview.client_hardware_concurrency === null
                ? t("Not reported")
                : t("{{count}} logical processors", { count: preview.client_hardware_concurrency })
            }
          />
          <ApprovalDetailRow
            label={t("Memory")}
            value={
              preview.client_device_memory === null
                ? t("Not reported")
                : `${preview.client_device_memory} GB`
            }
          />
          <ApprovalDetailRow
            label={t("Raw user agent")}
            value={preview.client_user_agent ?? t("Not provided")}
            mono
          />
        </div>
      </details>
    </section>
  );
}

function initiatingOriginValue(
  preview: PreviewAuthDeviceResponse,
): string | null {
  if (
    preview.initiating_origin_status === "absent" ||
    preview.initiating_origin_status === "matched"
  ) {
    return null;
  }
  if (preview.initiating_origin_status === "mismatched") {
    return originHost(preview.initiating_origin) ?? translateUi("Another site");
  }
  return preview.initiating_origin_status === "non_http"
    ? translateUi("Non-HTTP origin")
    : translateUi("Malformed origin");
}

function originHost(origin: string | null): string | null {
  if (!origin) return null;
  try {
    return new URL(origin).host || null;
  } catch {
    return null;
  }
}

function browserTimezone(): string | null {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone || null;
  } catch {
    return null;
  }
}

function formatVerifiedLocation(
  preview: PreviewAuthDeviceResponse,
): string | null {
  const locality = [preview.client_city, preview.client_region]
    .filter((value): value is string => Boolean(value))
    .join(", ");
  const place =
    locality && preview.client_country
      ? `${locality} (${preview.client_country})`
      : locality || preview.client_country || preview.client_continent;
  if (place && preview.client_ip_timezone) {
    return `${place} · ${preview.client_ip_timezone}`;
  }
  if (place) return place;
  return preview.client_ip_timezone
    ? translateUi("IP timezone: {{timezone}}", { timezone: preview.client_ip_timezone })
    : null;
}

function formatNetworkRelation(
  relation:
    | "same_ip"
    | "same_network"
    | "different_network"
    | "different_ip"
    | null,
): string {
  if (relation === "same_ip") return translateUi("Same IP as this device");
  if (relation === "same_network") return translateUi("Same network as this device");
  if (relation === "different_network") return translateUi("Different network");
  if (relation === "different_ip") return translateUi("Different IP");
  return translateUi("Not available");
}

function formatScreenDescription(
  preview: PreviewAuthDeviceResponse,
): string | null {
  if (
    preview.client_screen_width === null ||
    preview.client_screen_height === null
  ) {
    return null;
  }
  const ratio =
    preview.client_device_pixel_ratio === null
      ? ""
      : translateUi(" at {{ratio}}x", { ratio: preview.client_device_pixel_ratio });
  return `${preview.client_screen_width} x ${preview.client_screen_height} CSS px${ratio}`;
}

function capitalize(value: string): string {
  return `${value[0]?.toUpperCase() ?? ""}${value.slice(1)}`;
}

type DetailValueTone = "default" | "warning" | "danger";

function ApprovalDetailRow({
  label,
  value,
  mono = false,
  tone = "default",
}: {
  readonly label: string;
  readonly value: string;
  readonly mono?: boolean;
  readonly tone?: DetailValueTone;
}) {
  useUiTranslation();
  return (
    <div className="flex items-start justify-between gap-4 px-4 py-2.5 text-12">
      <span className="shrink-0 text-muted-foreground">{label}</span>
      <span
        className={cn(
          "min-w-0 break-words text-right text-foreground",
          mono ? "font-mono text-11" : "font-medium",
          tone === "warning" && "text-warning",
          tone === "danger" && "text-destructive",
        )}
      >
        {value}
      </span>
    </div>
  );
}

function formatAbsoluteDateTime(value: string): string {
  const timestamp = Date.parse(value);
  if (!Number.isFinite(timestamp)) return translateUi("Unknown");
  return new Intl.DateTimeFormat(getFormattingLocale(), {
    dateStyle: "medium",
    timeStyle: "medium",
  }).format(timestamp);
}
