import {
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react-native";
import type { ContentScreenProps } from "../../app/navigationTypes";
import { ApiError } from "../../lib/api/ApiError";
import { pluginSkillsApi as api } from "../../lib/api/pluginSkillsApi";
import { SkillDraftPage } from "./SkillDraftPage";

jest.mock("@react-navigation/native", () => ({ useIsFocused: () => true }));
jest.mock("@tanstack/react-query", () => ({
  useQueryClient: () => ({ invalidateQueries: jest.fn() }),
}));
jest.mock("../../app/WorkspaceHeader", () => ({ useWorkspaceBack: jest.fn() }));
jest.mock("../../hooks/useNetworkStatus", () => ({
  useNetworkStatus: () => ({ isConnected: true }),
}));
jest.mock("../../i18n/LanguageProvider", () => ({
  useAppLanguage: () => ({ t: (text: string) => text }),
}));
jest.mock("../../lib/env", () => ({
  getFrontendUrl: () => "https://example.test",
}));
jest.mock("../../lib/api/pluginSkillsApi", () => ({
  pluginSkillsApi: {
    draft: jest.fn(),
    validateDraft: jest.fn(),
    saveDraft: jest.fn(),
  },
}));
jest.mock("../account/useAccountSecurityRefresh", () => ({
  useAccountSecurityRefresh(refresh: () => void) {
    const { useEffect } = jest.requireActual<typeof import("react")>("react");
    useEffect(() => {
      refresh();
    }, []);
    return Object.assign(() => true, {
      capture: () => ({ isCurrent: () => true, assertCurrent: () => {} }),
    });
  },
}));
jest.mock("../../components/settings/SettingsList", () => {
  const { Text, View } =
    jest.requireActual<typeof import("react-native")>("react-native");
  return {
    SettingsGroup: View,
    SettingsRow: ({
      label,
      disabled,
      onPress,
    }: {
      label: string;
      disabled: boolean;
      onPress: () => void;
    }) => (
      <Text
        accessibilityRole="button"
        accessibilityState={{ disabled }}
        onPress={disabled ? undefined : onPress}
      >
        {label}
      </Text>
    ),
  };
});
jest.mock("../../components/workspace/WorkspaceUI", () => {
  const { Pressable, Text, TextInput, View } =
    jest.requireActual<typeof import("react-native")>("react-native");
  return {
    WorkspacePage: View,
    Field: ({
      label,
      ...props
    }: import("react-native").TextInputProps & { label: string }) => (
      <TextInput accessibilityLabel={label} {...props} />
    ),
    ActionButton: ({
      label,
      disabled,
      onPress,
    }: {
      label: string;
      disabled: boolean;
      onPress: () => void;
    }) => (
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={label}
        disabled={disabled}
        onPress={onPress}
      />
    ),
    Notice: ({ message }: { message: string }) => <Text>{message}</Text>,
  };
});

const route = {
  params: { agentId: "my-agent", proposalId: "my-proposal" },
} as ContentScreenProps<"SkillDraft">["route"];
const navigation = {
  goBack: jest.fn(),
} as unknown as ContentScreenProps<"SkillDraft">["navigation"];
const original = {
  id: "my-proposal",
  agent_id: "my-agent",
  revision: 4,
  status: "pending",
  evidence_available: true,
  draft: {
    schema_version: 1 as const,
    kind: "new" as const,
    name: "qa-skill",
    description: "Exercise the editor",
    skill_md: "# Original instructions",
    files: [
      { path: "references/checklist.txt", content: "Original checklist" },
    ],
    rationale: "Fixture",
    safety_notes: "No deployment",
    base_skill: null,
  },
};
const draftRead = jest.mocked(api.draft);
const save = jest.mocked(api.saveDraft);
const validate = jest.mocked(api.validateDraft);
const button = (name: string) => screen.getByRole("button", { name });

beforeEach(() => {
  jest.resetAllMocks();
  draftRead.mockResolvedValue(original);
  validate.mockResolvedValue({ valid: true });
  save.mockResolvedValue(undefined);
});

test("saves the selected file against its exact revision and confirms server readback", async () => {
  const updated = {
    ...original.draft,
    files: [{ path: "references/checklist.txt", content: "Updated checklist" }],
  };
  draftRead
    .mockResolvedValueOnce(original)
    .mockResolvedValueOnce({ ...original, revision: 5, draft: updated });
  await render(<SkillDraftPage route={route} navigation={navigation} />);
  await screen.findByDisplayValue(original.draft.skill_md);
  await fireEvent.press(button("references/checklist.txt"));
  await fireEvent.changeText(
    screen.getByLabelText("references/checklist.txt"),
    "Updated checklist",
  );
  await fireEvent.press(button("Save draft file"));
  await screen.findByText("Skill draft file saved.");
  expect(validate).toHaveBeenCalledWith(
    "my-agent",
    "my-proposal",
    updated,
    expect.any(Function),
  );
  expect(save).toHaveBeenCalledWith(
    "my-agent",
    "my-proposal",
    4,
    updated,
    expect.any(Function),
  );
  expect(draftRead).toHaveBeenCalledTimes(2);
  expect(screen.getByDisplayValue("Updated checklist")).toBeOnTheScreen();
});

test("retains local edits on a stale revision and shows the newer server text", async () => {
  save.mockRejectedValueOnce(
    new ApiError({
      errorKey: "conflict",
      errorCode: 1004,
      statusCode: 409,
      message: "Stale revision",
    }),
  );
  draftRead.mockResolvedValueOnce(original).mockResolvedValueOnce({
    ...original,
    revision: 5,
    draft: { ...original.draft, skill_md: "Server edit" },
  });
  await render(<SkillDraftPage route={route} navigation={navigation} />);
  await fireEvent.changeText(
    await screen.findByLabelText("SKILL.md"),
    "My draft edit",
  );
  await fireEvent.press(button("Save draft file"));
  await screen.findByText(
    "The draft changed or can no longer be edited. Reload it to continue.",
  );
  expect(screen.getByDisplayValue("My draft edit")).toBeOnTheScreen();
  await fireEvent.press(button("Reload draft"));
  await screen.findByDisplayValue("Server edit");
  expect(button("Save draft file")).toBeDisabled();
  expect(screen.getByDisplayValue("My draft edit")).toBeOnTheScreen();
  await fireEvent.press(button("Keep my edits"));
  await waitFor(() => expect(button("Save draft file")).toBeEnabled());
});

test("keeps edits and reports the file and line after validation fails", async () => {
  validate.mockRejectedValueOnce(
    new ApiError({
      errorKey: "validation_error",
      errorCode: 1002,
      statusCode: 400,
      message: "Invalid content",
      details: { field: "skill_md", line: 2 },
    }),
  );
  await render(<SkillDraftPage route={route} navigation={navigation} />);
  await fireEvent.changeText(
    await screen.findByLabelText("SKILL.md"),
    "Edited instructions",
  );
  await fireEvent.press(button("Save draft file"));
  await screen.findByText("Invalid content\nSKILL.md:2");
  expect(save).not.toHaveBeenCalled();
  expect(screen.getByDisplayValue("Edited instructions")).toBeOnTheScreen();
});

test("has no save action for a published proposal", async () => {
  draftRead.mockResolvedValueOnce({
    ...original,
    status: "pinned",
    published_skill_id: "published-id",
  });
  await render(<SkillDraftPage route={route} navigation={navigation} />);
  await screen.findByText("This skill draft is read-only.");
  expect(screen.queryByRole("button", { name: "Save draft file" })).toBeNull();
  expect(screen.getByLabelText("SKILL.md").props.editable).toBe(false);
});

test("reconciles an ambiguous save by reading the committed file without writing again", async () => {
  save.mockRejectedValueOnce(new Error("Response lost"));
  draftRead.mockResolvedValueOnce(original).mockResolvedValueOnce({
    ...original,
    revision: 5,
    draft: { ...original.draft, skill_md: "Saved despite response loss" },
  });
  await render(<SkillDraftPage route={route} navigation={navigation} />);
  await fireEvent.changeText(
    await screen.findByLabelText("SKILL.md"),
    "Saved despite response loss",
  );
  await fireEvent.press(button("Save draft file"));
  await screen.findByText(
    "The saved file could not be confirmed. Reload the draft to check.",
  );
  expect(
    screen.getByDisplayValue("Saved despite response loss"),
  ).toBeOnTheScreen();
  expect(button("Save draft file")).toBeDisabled();
  await fireEvent.press(button("Reload draft"));
  await waitFor(() =>
    expect(screen.queryByRole("button", { name: "Discard edits" })).toBeNull(),
  );
  expect(
    screen.getByDisplayValue("Saved despite response loss"),
  ).toBeOnTheScreen();
  expect(save).toHaveBeenCalledTimes(1);
});
