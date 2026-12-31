import { onboardingText } from "../../../../../shared/onboardingCopy";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import { useState, type ReactNode } from "react";
import { useFeature } from "@/hooks/use-feature-flag";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useNyxAgentModels } from "@/hooks/use-nyxbot-agents";
import { OwnModels } from "../own-models";
import { NextStepConnect } from "./next-step-connect";
import { ArrowRight } from "lucide-react";
import { GroupedList, GroupedRow } from "@/components/ui/grouped-list";
import { OnboardingIcon } from "./onboarding-icons";
import { cn } from "@/lib/utils";
import type { NextStep } from "@/schemas/assistant-onboarding";
import { ASSISTANT_CONTACT_SHADOW, ASSISTANT_LIST } from "../ui/surfaces";
import { ChipScroller } from "./chip-scroller";

/**
 * Connection suggestions open hosted setup first; other next steps send
 * their prompt to NyxBot with its normal tools and confirmations.
 */
export function NextStepCards({
  steps,
  onStart,
  disabled,
  className,
  variant = "cards",
  controls,
}: {
  readonly steps: readonly NextStep[];
  readonly onStart: (step: NextStep) => void;
  readonly disabled?: boolean;
  readonly className?: string;
  /**
   * `cards` (first-run intro) gives each step its own box; `list` puts every
   * step in one list box; `chips` is Home's row of chips (DESIGN.md "Assistant Home").
   */
  readonly variant?: "cards" | "list" | "chips";
  /** `chips` only: small controls that end the row, or go under it when it is full. */
  readonly controls?: ReactNode;
}) {
  const enabled = useFeature(FEATURE_FLAG.OWN_MODEL_KEYS);
  if (enabled) return <PersonalSteps steps={steps} onStart={onStart} disabled={disabled} className={className} variant={variant} controls={controls} />;
  return <Cards steps={steps} onStart={onStart} disabled={disabled} className={className} variant={variant} controls={controls} />;
}

type Props = Parameters<typeof NextStepCards>[0];

function PersonalSteps(props: Props) {
  const { ownProviders } = useNyxAgentModels();
  const [open,setOpen] = useState(false);
  const { i18n } = useUiTranslation();
  const names = ownProviders?.flatMap(p => p.slug ? [p.name] : [translateUi("Custom endpoint")]) ?? [];
  const show = ownProviders && !ownProviders.some(p => p.connections.some(c => c.models.length));
  const step: NextStep = {
    id: "own-model-key",
    icon: "key",
    title: translateUi("Use your own model key"),
    description: new Intl.ListFormat(i18n.resolvedLanguage, { type: "disjunction" }).format(names),
    prompt: "",
    connect: false,
  };
  const steps = show && props.steps.length ? [step,...props.steps.slice(0,-1)] : props.steps;
  return <>
    <Cards {...props} steps={steps} onStart={s => s.id === step.id ? setOpen(true) : props.onStart(s)} />
    {ownProviders && <OwnModels providers={ownProviders} open={open} onClose={() => setOpen(false)} />}
  </>;
}

function Cards({steps, onStart, disabled, className, variant, controls}:Props) {
  const { i18n } = useUiTranslation();
  const text = (source: string) => onboardingText(i18n.resolvedLanguage, source);
  const [connecting, setConnecting] = useState<NextStep>();
  const displayed = connecting && !steps.some((step) => step.id === connecting.id)
    ? [connecting, ...steps] : steps;
  if (variant === "chips") {
    // Home: one row of chips under the composer.
    const open = displayed.find((step) => step.id === connecting?.id);
    return (
      <div className={className}>
        <ChipScroller label={translateUi("Suggested next steps")} controls={controls}>
          {displayed.map((step) => (
            <li key={step.id} className="shrink-0">
              <button
                type="button"
                disabled={disabled}
                title={text(step.description)}
                aria-expanded={step.connect ? connecting?.id === step.id : undefined}
                onClick={() => {
                  if (step.connect) setConnecting(connecting?.id === step.id ? undefined : step);
                  else onStart({ ...step, prompt: text(step.prompt) });
                }}
                className={cn(ASSISTANT_CONTACT_SHADOW, "assistant-ui flex h-11 max-w-[22rem] items-center gap-2.5 rounded-full border border-line bg-box px-4 text-left transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-linear-to-b hover:from-overlay hover:to-overlay active:scale-[0.97] active:duration-100 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep disabled:cursor-not-allowed disabled:opacity-60 motion-reduce:transition-none dark:shadow-none dark:backdrop-blur-[18px]")}
              >
                <span aria-hidden="true" className="shrink-0 text-violet-deep">
                  <OnboardingIcon name={step.icon} className="size-4" />
                </span>
                <span className="truncate type-assistant-row-title text-foreground">{text(step.title)}</span>
              </button>
            </li>
          ))}
        </ChipScroller>
        {open ? <NextStepConnect key={open.id} step={open} onStart={onStart} onClose={() => setConnecting(undefined)} /> : null}
      </div>
    );
  }
  if (variant === "list") {
    return (
      <ul aria-label={translateUi("Suggested next steps")} className={cn(ASSISTANT_LIST, className)}>
        {displayed.map((step) => (
          <li key={step.id} className="border-line [&+&]:border-t">
            <button
              type="button"
              disabled={disabled}
              onClick={() => {
                if (step.connect) setConnecting(step);
                else onStart({ ...step, prompt: text(step.prompt) });
              }}
              className="assistant-ui group flex w-full items-start gap-3 px-4 py-3.5 text-left transition-[background-color,transform,translate,scale] duration-150 ease-out-strong hover:bg-overlay active:scale-[0.985] active:duration-100 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-violet-deep disabled:cursor-not-allowed disabled:opacity-60 motion-reduce:transition-none"
            >
              <span aria-hidden="true" className="mt-0.5 shrink-0 text-muted-foreground">
                <OnboardingIcon name={step.icon} className="size-4" />
              </span>
              <span className="min-w-0 flex-1">
                <span className="block break-words type-assistant-row-title text-foreground">{text(step.title)}</span>
                <span className="mt-0.5 block type-body text-muted-foreground">{text(step.description)}</span>
              </span>
              <ArrowRight
                aria-hidden="true"
                className="mt-1.5 size-4 shrink-0 text-faint transition-transform group-hover:translate-x-0.5 motion-reduce:transition-none"
              />
            </button>
            {connecting?.id === step.id ? <NextStepConnect key={step.id} step={step} onStart={onStart} onClose={() => setConnecting(undefined)} /> : null}
          </li>
        ))}
      </ul>
    );
  }
  return (
    <ul
      aria-label={translateUi("Suggested next steps")}
      className={cn("grid gap-2", className)}
    >
      {displayed.map((step, index) => {
        return (
          <li
            key={step.id}
            className="group relative animate-in fade-in-0 slide-in-from-bottom-1 duration-300 motion-reduce:animate-none"
            style={{
              animationDelay: `${index * 60}ms`,
              animationFillMode: "both",
            }}
          >
            <GroupedList>
              <GroupedRow asChild interactive className="group">
                <button
                  type="button"
                  disabled={disabled}
                  onClick={() => {
                    if (step.connect) setConnecting(step);
                    else onStart({ ...step, prompt: text(step.prompt) });
                  }}
                  className={cn(
                    "flex w-full items-center gap-3 text-left transition-colors",
                    "disabled:cursor-not-allowed disabled:opacity-60 motion-reduce:transition-none",
                  )}
                >
                  <span
                    aria-hidden="true"
                    className="shrink-0 text-text-tertiary"
                  >
                    <OnboardingIcon
                      name={step.icon}
                      className="size-[1.125em]"
                    />
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block break-words type-row-title text-foreground">
                      {text(step.title)}
                    </span>
                    <span className="block type-secondary text-muted-foreground">
                      {text(step.description)}
                    </span>
                  </span>
                  <ArrowRight
                    aria-hidden="true"
                    className="size-[1.125em] shrink-0 text-text-tertiary transition-transform group-hover:translate-x-0.5 motion-reduce:transition-none"
                  />
                </button>
              </GroupedRow>
            </GroupedList>
            {connecting?.id === step.id ? <NextStepConnect key={step.id} step={step} onStart={onStart} onClose={() => setConnecting(undefined)} /> : null}
          </li>
        );
      })}
    </ul>
  );
}
