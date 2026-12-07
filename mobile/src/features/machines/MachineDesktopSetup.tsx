import { useState } from "react";
import { Alert } from "react-native";
import * as Clipboard from "expo-clipboard";
import {
  SettingsGroup,
  SettingsRow,
} from "../../components/settings/SettingsList";
import { translateApp } from "../../i18n/appTranslation";
import { useAppLanguage } from "../../i18n/LanguageProvider";

const enableBrowser = "nyxid node machine enable --browser";
const restartDaemon = "nyxid node daemon restart";
const macPermissions = () =>
  translateApp(
    "On the Mac, open System Settings → Privacy & Security. Grant Screen Recording and Accessibility to the app or executable that launches the NyxID node, then restart the node.",
  );

export function MacDesktopPermissions() {
  useAppLanguage();
  return (
    <SettingsGroup inset={false}>
      <SettingsRow
        label={translateApp("macOS desktop permissions")}
        detail={macPermissions()}
      />
    </SettingsGroup>
  );
}

export function MachineDesktopSetup({
  os,
  installation,
}: {
  os: string;
  installation?: string;
}) {
  useAppLanguage();
  const [expanded, setExpanded] = useState(false);
  const [copiedCommand, setCopiedCommand] = useState<string>();
  const container = installation === "container";

  async function copy(command: string) {
    try {
      if (await Clipboard.setStringAsync(command)) {
        setCopiedCommand(command);
        return;
      }
    } catch {
      // Show the same recovery when the clipboard rejects a write.
    }
    Alert.alert(translateApp("Couldn't copy"));
  }

  return (
    <SettingsGroup title={translateApp("Desktop")} inset={false}>
      <SettingsRow
        label={translateApp("Set up remote desktop")}
        detail={translateApp(
          "Enable desktop access on the machine that runs this NyxID node.",
        )}
        accessibilityState={{ expanded }}
        tone="action"
        onPress={() => setExpanded(!expanded)}
      />
      {expanded && container && (
        <SettingsRow
          label={translateApp("Update the machine container configuration")}
          detail={translateApp(
            "Enable Browser inside the existing container using the node's mounted configuration. Restart the container, then refresh this page when it reconnects.",
          )}
        />
      )}
      {expanded && !container && (
        <SettingsRow
          label={translateApp("Run this command on the target machine")}
          detail={translateApp(
            "Browser enables the desktop viewer. Add --computer if you also want an agent to operate other desktop apps. Use the same --profile or --config as your existing node before enable.",
          )}
        />
      )}
      {expanded && !container && (
        <SettingsRow
          label={enableBrowser}
          value={translateApp(copiedCommand === enableBrowser ? "Copied" : "Copy")}
          mono
          accessibilityHint={translateApp("Copies the command")}
          onPress={() => void copy(enableBrowser)}
        />
      )}
      {expanded && !container && os === "macos" && (
        <SettingsRow
          label={translateApp("macOS desktop permissions")}
          detail={macPermissions()}
        />
      )}
      {expanded && !container && os === "linux" && (
        <SettingsRow
          label={translateApp("Linux desktop requirements")}
          detail={translateApp(
            "The node needs an X11 session. For a headless host, configure Xvfb or use a machine container.",
          )}
        />
      )}
      {expanded && !container && (
        <SettingsRow
          label={translateApp("Restart the node and refresh")}
          detail={translateApp(
            "Restart the node process you launched, or run the command below for a background service. Put any --profile or --config after restart. Pull down to refresh after the node reconnects.",
          )}
        />
      )}
      {expanded && !container && (
        <SettingsRow
          label={restartDaemon}
          value={translateApp(copiedCommand === restartDaemon ? "Copied" : "Copy")}
          mono
          accessibilityHint={translateApp("Copies the command")}
          onPress={() => void copy(restartDaemon)}
        />
      )}
    </SettingsGroup>
  );
}
