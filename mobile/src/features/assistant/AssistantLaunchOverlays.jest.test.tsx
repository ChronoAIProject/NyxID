import {
  act,
  cleanup,
  fireEvent,
  render,
  screen,
} from "@testing-library/react-native";
import {
  AppState,
  Platform,
  Pressable,
  View,
  type ModalProps,
} from "react-native";
import { ChatHeaderMenu } from "./ChatHeaderMenu";
import { AssistantImagePreview } from "./AssistantImagePreview";
import { AssistantPendingUploads } from "./AssistantPendingUploads";
import { ComposerDictationNotice } from "./ComposerDictation";
import {
  useLaunchContentLayout,
  useLaunchInput,
} from "../../lib/performance/launchPerformance";
import type { PendingAssistantUpload } from "./AssistantUploadSession";
import type { ComposerDictationState } from "./useComposerDictation";

const mockModals = new Map<string, ModalProps>();
const mockContent = new Set<object>();
const mockInputs = new Set<() => boolean>();
const mockRegisterContent = jest.fn(
  (_route: string, _target: string, eligible = () => true) => {
    const candidate = { eligible };
    mockContent.add(candidate);
    return () => mockContent.delete(candidate);
  },
);
const mockRegisterInput = jest.fn(
  (_key: object, _target: string, eligible: () => boolean) => {
    mockInputs.add(eligible);
    return () => mockInputs.delete(eligible);
  },
);

jest.mock("react-native/Libraries/Modal/Modal", () => {
  const React = require("react");
  return {
    __esModule: true,
    default: (props: ModalProps) => {
      const id = React.useId();
      React.useLayoutEffect(() => {
        mockModals.set(id, props);
        return () => {
          mockModals.delete(id);
        };
      }, [id, props]);
      return props.visible ? React.createElement("Modal", props) : null;
    },
  };
});
jest.mock("react-native/Libraries/Components/View/View", () => {
  const React = require("react");
  return {
    __esModule: true,
    default: React.forwardRef((props: object, ref: unknown) => {
      React.useImperativeHandle(ref, () => ({
        measureInWindow: (callback: (...values: number[]) => void) =>
          callback(280, 50, 88, 44),
      }));
      return React.createElement("View", props);
    }),
  };
});
jest.mock(
  "react-native-safe-area-context",
  () => require("react-native-safe-area-context/jest/mock").default,
);

jest.mock("../../lib/performance/launchRuntime", () => ({
  createLaunchMonitor: () => ({
    content: (route: string, target: string, eligible?: () => boolean) =>
      mockRegisterContent(route, target, eligible),
    input: (key: object, target: string, eligible: () => boolean) =>
      mockRegisterInput(key, target, eligible),
  }),
}));
jest.mock("../../lib/performance/nativePerformance", () => ({
  nativePerformance: null,
}));
jest.mock("../../lib/performance/metrics", () => ({}));
jest.mock("../../i18n/LanguageProvider", () => ({
  useAppLanguage: () => ({
    language: "en",
    t: (text: string, values: Record<string, string> = {}) =>
      text.replace(/\{\{(\w+)\}\}/g, (_, key: string) => values[key] ?? key),
  }),
}));
jest.mock("../../theme/ThemeContext", () => ({
  useTheme: () => ({
    colors: require("../../theme/mobileTheme").lightColors,
    mode: "light",
  }),
}));
jest.mock("../../lib/accessibility/useReducedMotion", () => ({
  useReducedMotion: () => true,
  useReducedMotionPreference: () => false,
}));
jest.mock("../../components/FloatingControl", () => ({
  FloatingCapsule: require("react-native").View,
}));
jest.mock("../../components/workspace/WorkspaceUI", () => {
  const { Pressable, Text } = require("react-native");
  return {
    Label: Text,
    ActionButton: ({ label, onPress }: { label: string; onPress(): void }) => (
      <Pressable
        accessibilityRole="button"
        accessibilityLabel={label}
        onPress={onPress}
      />
    ),
  };
});
jest.mock("../../components/workspace/workspaceFloatingInset", () => ({
  useRailScrollIndicator: () => ({}),
}));
jest.mock("../display/ChatLayoutContext", () => ({
  useComposerHeight: () => 120,
}));
jest.mock("./AssistantPdfThumbnail", () => ({
  AssistantPdfThumbnail: () => null,
}));
jest.mock("./AssistantUploadProgress", () => ({
  AssistantUploadProgress: () => null,
}));
jest.mock("./voice/useDictationLanguage", () => ({
  useDictationLanguage: () => ({
    options: [{ value: "auto", label: "Device language" }],
    suggested: [],
    value: "auto",
    loading: false,
    choose: jest.fn(),
  }),
}));
jest.mock("../../components/settings/SettingsList", () => ({
  SettingsRow: require("react-native").View,
}));

function Home() {
  const content = useLaunchContentLayout(
    "assistant_home_greeting",
    "home-route",
  );
  const input = useLaunchInput("chat_composer", true, "home-draft");
  return (
    <>
      <View testID="home-heading" onLayout={content} />
      <View testID="composer" onLayout={(event) => input(event, () => null)} />
    </>
  );
}

async function frame() {
  await act(async () => {
    jest.advanceTimersByTime(20);
  });
}

async function layoutHome() {
  for (const id of ["home-heading", "composer"]) {
    await fireEvent(screen.getByTestId(id), "layout", {
      nativeEvent: { layout: { width: 300, height: 44 } },
    });
  }
  await frame();
  expect(mockContent.size).toBe(1);
  expect([...mockInputs].some((eligible) => eligible())).toBe(true);
}

async function checkCoveredAndDismiss(close: () => void | Promise<unknown>) {
  expect(mockContent.size).toBe(0);
  expect([...mockInputs].some((eligible) => eligible())).toBe(false);
  const modal = [...mockModals.values()].find((props) => props.visible);
  expect(modal).toBeDefined();
  await act(async () => {
    await close();
  });
  if (Platform.OS === "ios") {
    await frame();
    expect(mockContent.size).toBe(0);
    await act(async () => {
      modal!.onDismiss!();
    });
  }
  await frame();
  expect(mockContent.size).toBe(1);
  expect(mockRegisterContent).toHaveBeenCalledTimes(2);
  expect([...mockInputs].some((eligible) => eligible())).toBe(true);
}

beforeEach(() => {
  jest.useFakeTimers();
  mockContent.clear();
  mockInputs.clear();
  jest.clearAllMocks();
  Platform.OS = "ios";
  AppState.currentState = "active";
});
afterEach(async () => {
  await cleanup();
  jest.useRealTimers();
});

for (const platform of ["ios", "android"] as const) {
  it(`${platform} Chat options withdraws Home and input until dismissal`, async () => {
    Platform.OS = platform;
    await render(
      <>
        <Home />
        <ChatHeaderMenu
          scope="home"
          options={[]}
          controls={(open) => (
            <Pressable accessibilityLabel="Chat options" onPress={open} />
          )}
        />
      </>,
    );
    await layoutHome();
    await fireEvent.press(screen.getByLabelText("Chat options"));
    await frame();
    await checkCoveredAndDismiss(() => {
      [...mockModals.values()].find((props) => props.visible)!.onRequestClose!({
        nativeEvent: null,
      } as Parameters<NonNullable<ModalProps["onRequestClose"]>>[0]);
    });
  });
}

it("a pending image preview withdraws Home and input until native dismissal", async () => {
  const row: PendingAssistantUpload = {
    key: "image",
    handle: "file-1",
    kind: "file",
    previewReady: true,
    file: {
      name: "draft.png",
      uri: "file:///fixture/draft.png",
      mimeType: "image/png",
    },
    progress: 100,
    controller: new AbortController(),
    item: {
      id: "image",
      label: "draft.png",
      content_type: "image/png",
      size: 3,
    },
  };
  await render(
    <>
      <Home />
      <AssistantPendingUploads
        files={[row]}
        disabled={false}
        remove={jest.fn()}
      />
    </>,
  );
  await layoutHome();
  await fireEvent.press(
    screen.getByRole("button", { name: "Preview draft.png" }),
  );
  await frame();
  await checkCoveredAndDismiss(() =>
    fireEvent.press(screen.getByLabelText("Close file preview")),
  );
});

it("the dictation language picker withdraws Home and input until native dismissal", async () => {
  const dictation = {
    error: "Choose a supported language",
    chooseLanguage: true,
    active: false,
  } as ComposerDictationState;
  await render(
    <>
      <Home />
      <ComposerDictationNotice dictation={dictation} />
    </>,
  );
  await layoutHome();
  await fireEvent.press(
    screen.getByRole("button", { name: "Choose language" }),
  );
  await frame();
  await checkCoveredAndDismiss(() =>
    fireEvent.press(screen.getByLabelText("Close")),
  );
});

it("an uncovered Home keeps one content registration across ordinary renders", async () => {
  const view = await render(<Home />);
  await layoutHome();
  await view.rerender(<Home />);
  await frame();
  expect(mockContent.size).toBe(1);
  expect(mockRegisterContent).toHaveBeenCalledTimes(1);
});

it("Android image dismissal retains coverage for native travel and a reopen cancels the old release", async () => {
  Platform.OS = "android";
  const page = (uri?: string) => (
    <>
      <Home />
      <AssistantImagePreview
        uri={uri}
        label="Image"
        closeLabel="Close preview"
        onClose={() => {}}
      />
    </>
  );
  const view = await render(page());
  await layoutHome();
  await view.rerender(page("file:///fixture/image.png"));
  expect(mockContent.size).toBe(0);
  await view.rerender(page());
  await act(async () => {
    jest.advanceTimersByTime(349);
  });
  expect(mockContent.size).toBe(0);
  await view.rerender(page("file:///fixture/image.png"));
  await act(async () => {
    jest.advanceTimersByTime(400);
  });
  expect(mockContent.size).toBe(0);
  await view.rerender(page());
  await act(async () => {
    jest.advanceTimersByTime(350);
  });
  await frame();
  expect(mockContent.size).toBe(1);
});

it("one native dismissal cannot clear another open overlay", async () => {
  const page = (first?: string, second?: string) => (
    <>
      <Home />
      <AssistantImagePreview
        uri={first}
        label="First"
        closeLabel="Close first"
        onClose={() => {}}
      />
      <AssistantImagePreview
        uri={second}
        label="Second"
        closeLabel="Close second"
        onClose={() => {}}
      />
    </>
  );
  const uri = "file:///fixture/image.png";
  const view = await render(page());
  await layoutHome();
  await view.rerender(page(uri, uri));
  const [first, second] = [...mockModals.values()];
  expect(mockContent.size).toBe(0);
  await view.rerender(page(undefined, uri));
  await act(async () => {
    first!.onDismiss!();
  });
  await frame();
  expect(mockContent.size).toBe(0);
  await view.rerender(page());
  await act(async () => {
    second!.onDismiss!();
  });
  await frame();
  expect(mockContent.size).toBe(1);
});
