import { useUiTranslation } from "@/i18n/use-ui-translation";
import { useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useService } from "@/hooks/use-services";
import { usePublicConfig } from "@/hooks/use-public-config";
import { getSshTerminalAvailability } from "@/lib/ssh-terminal-availability";
import { SshWebTerminal } from "@/components/dashboard/ssh-web-terminal";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { Skeleton } from "@/components/ui/skeleton";
import { ArrowLeft, Terminal, X, AlertCircle } from "lucide-react";
import { useCallback } from "react";

export function SshTerminalPage() {
  const { t } = useUiTranslation();
  const { serviceId } = useParams({ strict: false }) as { serviceId: string };
  const search = useSearch({ strict: false }) as {
    principal?: string;
    returnKeyId?: string;
  };
  const navigate = useNavigate();

  const availability = getSshTerminalAvailability(useService(serviceId));
  const { data: publicConfig } = usePublicConfig();

  const handleBack = useCallback(() => {
    if (search.returnKeyId) {
      void navigate({
        to: "/keys/$keyId",
        params: { keyId: search.returnKeyId },
      });
    } else {
      void navigate({ to: "/keys" });
    }
  }, [navigate, search.returnKeyId]);

  const handleDisconnect = useCallback(() => {
    // No-op for now; the terminal shows its own reconnect button.
  }, []);

  if (availability.status === "loading") {
    return (
      <div className="flex h-dvh flex-col bg-[#0f172a]">
        <div className="flex items-center gap-3 border-b border-border/30 bg-[#0f172a] px-4 py-2">
          <Skeleton className="h-8 w-8" />
          <Skeleton className="h-5 w-48" />
        </div>
        <div className="flex flex-1 flex-col items-center justify-center gap-3">
          <p role="status" className="text-12 text-slate-300">{availability.reason}</p>
          <Skeleton className="h-96 w-full max-w-4xl" />
        </div>
      </div>
    );
  }

  if (availability.status !== "available") {
    return (
      <div className="flex h-dvh flex-col items-center justify-center bg-background">
        <AlertCircle className="mb-4 h-12 w-12 text-muted-foreground/50" />
        <h3 className="mb-2 text-lg font-semibold">{t("Terminal not available")}</h3>
        <p className="mb-4 max-w-md text-center text-12 text-muted-foreground">
          {availability.reason}
        </p>
        <Button variant="outline" onClick={handleBack}>{t("Back to Service")}</Button>
      </div>
    );
  }

  const { service } = availability;
  const principal =
    search.principal ?? service.ssh_config?.allowed_principals[0] ?? "ubuntu";
  const targetHost = service.ssh_config
    ? `${service.ssh_config.host}:${String(service.ssh_config.port)}`
    : null;

  return (
    <div className="flex h-dvh flex-col bg-[#0f172a]">
      {/* Header bar */}
      <div className="flex shrink-0 items-center gap-3 border-b border-border/30 px-3 py-1.5">
        <Button
          variant="ghost"
          size="icon"
          onClick={handleBack}
          className="h-7 w-7 text-slate-400 hover:text-slate-200"
        >
          <ArrowLeft className="h-4 w-4" />
        </Button>

        <div className="flex items-center gap-2">
          <Terminal className="h-4 w-4 text-slate-400" />
          <span className="text-12 font-medium text-slate-200">
            {service.name}
          </span>
          {targetHost !== null && (
            <span className="text-xs text-slate-500">{targetHost}</span>
          )}
        </div>

        <Badge variant="accent" className="text-9 unthemed:text-9">
          {principal}
        </Badge>

        <div className="flex-1" />

        <Button
          variant="ghost"
          onClick={handleBack}
          className="h-7 gap-1 text-xs unthemed:text-xs text-slate-400 hover:text-slate-200"
        >
          <X className="h-3 w-3" />{t("Close")}</Button>
      </div>

      {/* Terminal area */}
      <div className="flex-1 overflow-hidden">
        <SshWebTerminal
          serviceId={serviceId}
          principal={principal}
          nodeWsUrl={publicConfig?.node_ws_url}
          onDisconnect={handleDisconnect}
        />
      </div>
    </div>
  );
}
