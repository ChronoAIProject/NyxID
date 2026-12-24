import { useChannelPlatforms } from "@/hooks/use-channel-platforms";
import { Label } from "@/components/ui/label";
import { ArrowLeft, ExternalLink } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Link } from "@tanstack/react-router";
import { Button } from "@/components/ui/button";
import { useManagedOnboarding } from "@/hooks/use-channel-managed";
import type { NyxbotChannel } from "@/schemas/nyxbot-onboarding";
import {
  OnboardingNotice,
  OnboardingShell,
  StepHelp,
} from "./onboarding-shell";
import { BrandIcon } from "./brand-icon";

const CHANNEL_DEFAULTS: Record<NyxbotChannel, boolean> = {
  telegram: true,
  whatsapp: false,
  messenger: false,
  instagram: false,
};

export function ChannelStep({
  channel: preferredChannel,
  referral,
  onSelect,
  onBack,
  onSpendingCap,
}: {
  readonly channel: NyxbotChannel | null;
  readonly referral?: NyxbotChannel;
  readonly onSelect: (channel: NyxbotChannel) => void;
  readonly onBack: () => void;
  readonly onSpendingCap: () => void;
}) {
  const { t } = useTranslation();
  const catalog = useChannelPlatforms();
  const CHANNEL_AVAILABILITY = { ...CHANNEL_DEFAULTS, messenger: catalog.data?.platforms.some((p) => p.platform === "messenger" && p.enabled) ?? false, instagram: catalog.data?.platforms.some((p) => p.platform === "instagram" && p.enabled) ?? false };
  const channel =
    preferredChannel && CHANNEL_AVAILABILITY[preferredChannel]
      ? preferredChannel
      : null;
  const managed = useManagedOnboarding("whatsapp", channel === "whatsapp");
  return (
    <OnboardingShell
      title={t("channelTitle")}
      subtitle={t("channelIntro")}
      step={3}
      variant="setup"
      actions={
        <>
          <Button
            type="button"
            className="nb-secondary"
            onClick={onBack}
          >
            <ArrowLeft size={18} aria-hidden="true" />
            {t("back")}
          </Button>
          {channel === "whatsapp" ? (
            <Button
              type="button"
              className="nb-primary"
              onClick={onSpendingCap}
            >
              {t("reviewCap")}
            </Button>
          ) : channel === "telegram" ? (
            <Link className="nb-primary" to="/channel-bots/connect/$platform" params={{ platform: "telegram" }}>
              {t("connectChannel")}
            </Link>
          ) : !channel ? (
            <Button type="button" className="nb-primary" disabled>
              {t("connectChannel")}
            </Button>
          ) : null}
        </>
      }
    >
      <fieldset
        className="nb-tiles nb-channel-tiles"
      >
        <Label asChild><legend className="sr-only">{t("channelTitle")}</legend></Label>
        {(["telegram", "whatsapp", "messenger", "instagram"] as const).map((option) => (
          <Label
            className={
              CHANNEL_AVAILABILITY[option]
                ? "nb-tile"
                : "nb-tile nb-tile-unavailable"
            }
            data-selected={channel === option}
            key={option}
          >
            <input
              type="radio"
              name="channel"
              value={option}
              disabled={!CHANNEL_AVAILABILITY[option]}
              checked={channel === option}
              onChange={() => {
                onSelect(option);
              }}
            />
            <BrandIcon brand={option} />
            <strong>{t(option)}</strong>
            <span>
              {t(
                !CHANNEL_AVAILABILITY[option]
                  ? "comingSoon"
                  : channel === option
                    ? referral === option
                      ? "preselected"
                      : "selected"
                    : "available",
              )}
            </span>
          </Label>
        ))}
      </fieldset>
      {(channel === "messenger" || channel === "instagram") && <OnboardingNotice>
        <p>{t("Connect your business inbox, choose a support specialist, and explicitly enable customer conversations.")}</p>
        <Link className="nb-primary" to="/channel-bots/connect/$platform" params={{ platform: channel }}>{t("Set up customer inbox")}</Link>
      </OnboardingNotice>}
      {channel === "telegram" && (
        <OnboardingNotice>{t("telegramSetup")}</OnboardingNotice>
      )}
      {channel === "whatsapp" && (
        <>
          <p className="nb-intro">
            {t("whatsappIntro")} <StepHelp>{t("whatsappHelp")}</StepHelp>
          </p>
          <ol className="nb-instructions">
            <li>{t("whatsappLogin")}</li>
            <li>{t("whatsappNumber")}</li>
            <li>{t("whatsappVerify")}</li>
          </ol>
          <OnboardingNotice>{t("capUnavailable")}</OnboardingNotice>
          {managed.isPending && (
            <p role="status" className="nb-small">
              {t("loading")}
            </p>
          )}
          {(managed.isError || (managed.data && !managed.data.available)) && (
            <OnboardingNotice>{t("whatsappUnavailable")}</OnboardingNotice>
          )}
          <Button type="button" className="nb-secondary nb-full" disabled>
            <ExternalLink size={14} />
            {t("connectWhatsapp")}
          </Button>
        </>
      )}
    </OnboardingShell>
  );
}
