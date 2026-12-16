import { useId, useState } from "react";
import { Terminal } from "lucide-react";
import { Button, ButtonIcon } from "@/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import type { SshTerminalAvailability } from "@/lib/ssh-terminal-availability";

export function SshTerminalAction({
  availability,
  onLaunch,
}: {
  readonly availability: SshTerminalAvailability;
  readonly onLaunch: () => void;
}) {
  const { t } = useUiTranslation();
  const descriptionId = useId();
  const [open, setOpen] = useState(false);
  const label = (
    <>
      <ButtonIcon><Terminal aria-hidden="true" /></ButtonIcon>
      {t("Terminal")}
    </>
  );

  if (availability.status === "available") {
    return (
      <Button type="button" variant="outline" className="text-text-tertiary hover:text-muted-foreground" onClick={onLaunch}>
        {label}
      </Button>
    );
  }

  return (
    <Tooltip open={open} onOpenChange={setOpen}>
      <TooltipTrigger asChild>
        <Button
          type="button"
          variant="outline"
          aria-disabled="true"
          aria-describedby={descriptionId}
          className="cursor-not-allowed opacity-50 focus-visible:ring-2 focus-visible:ring-ring"
          onClick={(event) => {
            // Keep the explanation open after a tap. There is no launch handler.
            event.preventDefault();
            setOpen(true);
          }}
        >
          {label}
        </Button>
      </TooltipTrigger>
      <span id={descriptionId} className="sr-only">{availability.reason}</span>
      <TooltipContent className="max-w-xs">{availability.reason}</TooltipContent>
    </Tooltip>
  );
}
