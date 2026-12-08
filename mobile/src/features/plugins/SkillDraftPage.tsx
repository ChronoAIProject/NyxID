import { useRef, useState } from "react";
import { useIsFocused } from "@react-navigation/native";
import { useQueryClient } from "@tanstack/react-query";
import * as WebBrowser from "expo-web-browser";
import type { ContentScreenProps } from "../../app/navigationTypes";
import { useWorkspaceBack } from "../../app/WorkspaceHeader";
import {
  SettingsGroup,
  SettingsRow,
} from "../../components/settings/SettingsList";
import {
  ActionButton,
  Field,
  Notice,
  WorkspacePage,
} from "../../components/workspace/WorkspaceUI";
import { useNetworkStatus } from "../../hooks/useNetworkStatus";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { localizedError } from "../../i18n/localizedError";
import { ApiError } from "../../lib/api/ApiError";
import { pluginSkillsApi as api } from "../../lib/api/pluginSkillsApi";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { getFrontendUrl } from "../../lib/env";
import { useAccountSecurityRefresh } from "../account/useAccountSecurityRefresh";
import { skillManagementWeb } from "./skillManagementWeb";
import {
  canEditSkillDraft,
  draftFileContent,
  replaceDraftFile,
  sameDraftBase,
  skillDraftDiagnosticSchema,
  skillDraftFiles,
  type SkillProposal,
} from "./skillDraft";

export function SkillDraftPage({
  route,
  navigation,
}: ContentScreenProps<"SkillDraft">) {
  const { agentId, proposalId, basePin } = route.params;
  const { t } = useAppLanguage();
  const { isConnected } = useNetworkStatus();
  const focused = useIsFocused();
  const client = useQueryClient();
  const epoch = useRef(getAuthEpoch());
  const online = useRef(false);
  online.current = isConnected && focused;
  const lock = useRef(false);
  const [proposal, setProposal] = useState<SkillProposal>();
  const [path, setPath] = useState("SKILL.md");
  const [edit, setEdit] = useState<{ original: string; text: string }>();
  const [busy, setBusy] = useState<"read" | "save" | "review">();
  const [reloadRequired, setReloadRequired] = useState(false);
  const [message, setMessage] = useState<{
    tone: "error" | "success";
    text: string;
  }>();
  const currentText = draftFileContent(proposal?.draft, path);
  const fileChanged = edit !== undefined && edit.original !== currentText;
  const editable = proposal && canEditSkillDraft(proposal);
  const scope = useAccountSecurityRefresh(() => {
    void load();
  });

  useWorkspaceBack({
    active: false,
    defaultRole: "back",
    onBack: () => navigation.goBack(),
    disabled: busy === "save",
    discardOnClose: edit
      ? {
          title: t("Discard unsaved changes?"),
          message: t(
            "Your unsaved changes to this skill file will be discarded.",
          ),
        }
      : undefined,
  });

  function begin(operation: NonNullable<typeof busy>) {
    if (lock.current || !online.current || !scope()) return;
    const ticket = scope.capture();
    lock.current = true;
    setBusy(operation);
    setMessage(undefined);
    return {
      ...ticket,
      guard() {
        ticket.assertCurrent();
        if (!online.current) throw localizedError("Reconnect before saving.");
      },
      finish() {
        lock.current = false;
        setBusy(undefined);
      },
    };
  }

  async function read(guard: () => void) {
    const result = await api.draft(agentId, proposalId, guard);
    if (basePin && !sameDraftBase(basePin, result.draft?.base_skill))
      throw localizedError(
        "This draft does not match the selected skill version.",
      );
    return result;
  }

  async function load() {
    const action = begin("read");
    if (!action) return;
    try {
      const result = await read(action.guard);
      setProposal(result);
      setEdit((previous) =>
        previous?.text === draftFileContent(result.draft, path)
          ? undefined
          : previous,
      );
      setReloadRequired(false);
    } catch (cause) {
      if (action.isCurrent()) {
        setReloadRequired(true);
        setMessage({
          tone: "error",
          text:
            cause instanceof ApiError && cause.statusCode === 404
              ? t("This personal skill draft is unavailable.")
              : t("Could not load this skill draft. Try again."),
        });
      }
    } finally {
      action.finish();
    }
  }

  async function save() {
    if (
      !proposal ||
      !canEditSkillDraft(proposal) ||
      !edit ||
      fileChanged ||
      reloadRequired
    )
      return;
    const action = begin("save");
    if (!action) return;
    const draft = replaceDraftFile(proposal.draft, path, edit.text);
    let putAttempted = false;
    let putAcknowledged = false;
    try {
      await api.validateDraft(agentId, proposalId, draft, action.guard);
      action.guard();
      // A failed response can follow a committed edit if the server could not
      // post the authored review card. Read the draft before allowing a retry.
      putAttempted = true;
      setReloadRequired(true);
      await api.saveDraft(
        agentId,
        proposalId,
        proposal.revision,
        draft,
        action.guard,
      );
      putAcknowledged = true;
      action.guard();
      const result = await read(action.guard);
      if (
        result.revision !== proposal.revision + 1 ||
        draftFileContent(result.draft, path) !== edit.text
      )
        throw localizedError(
          "The saved file could not be confirmed. Reload the draft to check.",
        );
      setProposal(result);
      setEdit(undefined);
      setReloadRequired(false);
      setMessage({ tone: "success", text: t("Skill draft file saved.") });
    } catch (cause) {
      if (!action.isCurrent()) return;
      if (cause instanceof ApiError && cause.statusCode === 409) {
        setReloadRequired(true);
        setMessage({
          tone: "error",
          text: t(
            "The draft changed or can no longer be edited. Reload it to continue.",
          ),
        });
      } else if (
        !putAcknowledged &&
        cause instanceof ApiError &&
        cause.statusCode === 400
      ) {
        setReloadRequired(false);
        const diagnostic = skillDraftDiagnosticSchema.safeParse(cause.details);
        const field = diagnostic.data?.field;
        const fileIndex = /^files\[(\d+)\]\.content$/.exec(field ?? "")?.[1];
        const file =
          fileIndex !== undefined
            ? draft.files[Number(fileIndex)]?.path
            : field === "skill_md"
              ? "SKILL.md"
              : undefined;
        const line = diagnostic.data?.line;
        const location = file && line ? `${file}:${line}` : (file ?? field);
        setMessage({
          tone: "error",
          text: location ? `${cause.message}\n${location}` : cause.message,
        });
      } else {
        setMessage({
          tone: "error",
          text: putAttempted
            ? t(
                "The saved file could not be confirmed. Reload the draft to check.",
              )
            : t("Could not validate this skill draft. Try again."),
        });
      }
    } finally {
      if (putAttempted && getAuthEpoch() === epoch.current) {
        void client.invalidateQueries({
          queryKey: [
            "workspace",
            "agent-learning",
            epoch.current,
            agentId,
            "proposals",
          ],
        });
        void client.invalidateQueries({
          queryKey: ["workspace", "plugins", "skills", "history", agentId],
        });
        void client.invalidateQueries({
          queryKey: [
            "workspace",
            "plugins",
            "authored-review",
            agentId,
            proposalId,
          ],
        });
      }
      action.finish();
    }
  }

  async function review() {
    if (!proposal || edit || reloadRequired) return;
    const action = begin("review");
    if (!action) return;
    try {
      await WebBrowser.openBrowserAsync(
        skillManagementWeb(getFrontendUrl(), agentId, proposalId),
      );
      action.finish();
      if (scope()) void load();
    } catch {
      if (action.isCurrent())
        setMessage({
          tone: "error",
          text: t("Could not open the Web review. Try again."),
        });
      action.finish();
    }
  }

  const canInteract = isConnected && focused && !busy && !reloadRequired;
  const showFile = currentText !== undefined || edit !== undefined;
  const files = proposal?.draft ? skillDraftFiles(proposal.draft) : [];
  return (
    <WorkspacePage
      title={proposal?.draft?.name ?? t("Edit skill draft")}
      showHeading={Boolean(proposal?.draft?.name)}
    >
      {!isConnected && (
        <Notice message={t("Reconnect to load or save this skill draft.")} />
      )}
      {busy === "read" && (
        <Notice message={t("Loading complete skill draft")} />
      )}
      {message && <Notice tone={message.tone} message={message.text} />}
      {proposal && !editable && (
        <Notice message={t("This skill draft is read-only.")} />
      )}
      {(!proposal || reloadRequired) && (
        <ActionButton
          label={t("Reload draft")}
          variant="secondary"
          disabled={!isConnected || Boolean(busy)}
          onPress={() => void load()}
        />
      )}
      {files.length > 0 && (
        <SettingsGroup
          title={t("Draft files")}
          footer={
            edit
              ? t("Save or discard your edits before opening another file.")
              : undefined
          }
        >
          {files.map((file) => (
            <SettingsRow
              key={file}
              label={file}
              disabled={file === path || Boolean(busy) || Boolean(edit)}
              onPress={() => setPath(file)}
            />
          ))}
        </SettingsGroup>
      )}
      {showFile && (
        <Field
          label={path}
          multiline
          autoCorrect={false}
          spellCheck={false}
          value={edit?.text ?? currentText ?? ""}
          editable={Boolean(
            editable && !busy && !fileChanged && !reloadRequired,
          )}
          onChangeText={(text) => {
            if (
              editable &&
              currentText !== undefined &&
              !lock.current &&
              !fileChanged &&
              !reloadRequired
            )
              setEdit(
                text === currentText
                  ? undefined
                  : { original: currentText, text },
              );
          }}
        />
      )}
      {fileChanged && (
        <>
          <Notice
            message={
              currentText === undefined
                ? t(
                    "This file is no longer in the draft. You can copy your edits above.",
                  )
                : t(
                    "This file also changed on the server. Compare both versions before continuing.",
                  )
            }
          />
          {currentText !== undefined && (
            <Field
              label={t("Current saved text")}
              value={currentText}
              multiline
              editable={false}
            />
          )}
          {currentText !== undefined && editable && (
            <ActionButton
              label={t("Keep my edits")}
              variant="secondary"
              disabled={!canInteract}
              onPress={() => {
                if (edit) setEdit({ original: currentText, text: edit.text });
              }}
            />
          )}
        </>
      )}
      {edit && (
        <ActionButton
          label={t("Discard edits")}
          variant="secondary"
          disabled={Boolean(busy)}
          onPress={() => {
            setEdit(undefined);
            setMessage(undefined);
            if (currentText === undefined) setPath("SKILL.md");
          }}
        />
      )}
      {editable && showFile && (
        <ActionButton
          label={t("Save draft file")}
          loading={busy === "save"}
          disabled={!canInteract || !edit || fileChanged}
          onPress={() => void save()}
        />
      )}
      {proposal && !edit && (
        <ActionButton
          label={t("Open draft review on the web")}
          variant="secondary"
          disabled={!canInteract}
          onPress={() => void review()}
        />
      )}
    </WorkspacePage>
  );
}
