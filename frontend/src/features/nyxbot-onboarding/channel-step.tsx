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
  const enabled = (id: string) =>
    catalog.data?.platforms.some((platform) => platform.platform === id && platform.enabled) ?? false;
  // Match the server's setup_platform. Registration can be enabled before
  // an administrator has configured the Telegram manager.
  const telegramAvailable = (id: "telegram-new" | "telegram") =>
    catalog.data?.platforms.some((platform) =>
      platform.platform === id && platform.enabled && platform.platform_credentials?.configured !== false,
    ) ?? false;
  const createTelegram = telegramAvailable("telegram-new");
  const tokenTelegram = telegramAvailable("telegram");
  const available = {
    telegram: createTelegram || tokenTelegram,
    whatsapp: false,
    messenger: enabled("messenger"),
    instagram: enabled("instagram"),
  };
  const channel =
    preferredChannel && available[preferredChannel]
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
            <Link className="nb-primary" to="/channel-bots/connect/$platform" params={{ platform: createTelegram ? "telegram-new" : "telegram" }} search={{ onboarding: "nyxbot" }}>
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
      {catalog.isPending && <p role="status">{t("loading")}</p>}
      {catalog.isError && (
        <OnboardingNotice>
          <p role="alert">{t("loadError")}</p>
          <Button type="button" variant="outline" onClick={() => void catalog.refetch()}>
            {t("retry")}
          </Button>
        </OnboardingNotice>
      )}
      {catalog.data && <fieldset className="nb-tiles nb-channel-tiles">
        <Label asChild><legend className="sr-only">{t("channelTitle")}</legend></Label>
        {(["telegram", "whatsapp", "messenger", "instagram"] as const).map((option) => (
          <Label
            className={
              available[option]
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
              disabled={!available[option]}
              checked={channel === option}
              onChange={() => {
                onSelect(option);
              }}
            />
            <BrandIcon brand={option} />
            <strong>{t(option)}</strong>
            <span>
              {t(
                !available[option]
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
      </fieldset>}
      {(channel === "messenger" || channel === "instagram") && <OnboardingNotice>
        <p>{t("Connect your business inbox, choose a support specialist, and explicitly enable customer conversations.")}</p>
        <Link className="nb-primary" to="/channel-bots/connect/$platform" params={{ platform: channel }}>{t("Set up customer inbox")}</Link>
      </OnboardingNotice>}
      {channel === "telegram" && (
        <OnboardingNotice>
          <p>{t(createTelegram ? "telegramSetup" : "telegramTokenSetup")}</p>
          {createTelegram && tokenTelegram && (
            <Link
              className="underline"
              to="/channel-bots/connect/$platform"
              params={{ platform: "telegram" }}
              search={{ onboarding: "nyxbot" }}
            >
              {t("telegramExisting")}
            </Link>
          )}
        </OnboardingNotice>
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
