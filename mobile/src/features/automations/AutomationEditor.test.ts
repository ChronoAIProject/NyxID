import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import test from "node:test";
import { deferred } from "../assistant/assistantHookTestHarness";
import {
  editorRow,
  setupAutomationEditor,
} from "./automationEditorTestHarness";

for (const [thread, confirmation, expectedWarnings] of [
  ["default", "changes", 0],
  ["home", "changes", 1],
  ["dedicated", "destructive", 1],
  ["home", "destructive", 2],
] as const) {
  test(`webhook warnings cover ${thread} thread with ${confirmation} confirmation`, () => {
    const editor = setupAutomationEditor();
    editor.select("Source", "webhook");
    editor.select("Thread", thread);
    editor.select("Confirm webhook actions", confirmation);
    const warnings = editor
      .nodes()
      .filter(
        (node) =>
          node.type === "Notice" &&
          node.props.message?.startsWith("Webhook content"),
      );
    assert.equal(warnings.length, expectedWarnings);
    if (confirmation === "destructive")
      assert(
        warnings.some((node) =>
          node.props.message.includes("without confirmation"),
        ),
      );
    editor.harness.unmount();
  });
}

test("create submits a reviewed schedule once and navigates to the saved task", async () => {
  const editor = setupAutomationEditor();
  editor.field("Name", "Morning reminder");
  editor.select("Delivery type", "notification");
  editor.press("Create automation");
  editor.press("Create automation");
  await editor.settle();
  assert.equal(
    editor.calls.filter((call) => call.method === "create").length,
    1,
  );
  assert.deepEqual(editor.saved, [editorRow]);
  editor.harness.unmount();
});

test("invalid drafts do not dispatch", async () => {
  const editor = setupAutomationEditor();
  editor.press("Create automation");
  await editor.settle();
  assert.equal(editor.calls.length, 0);
  assert(
    editor
      .nodes()
      .some((node) => node.props.message === "Enter a name of up to 128 bytes"),
  );
  editor.harness.unmount();
});

test("a new editor adopts a late owner timezone without marking a draft dirty", () => {
  const editor = setupAutomationEditor();
  editor.updateProps({ defaultTimezone: "America/Los_Angeles" });
  assert.equal(
    editor.control("IANA timezone", "Field").props.value,
    "America/Los_Angeles",
  );
  editor.press("Cancel");
  assert.equal(editor.alerts.length, 0);
  editor.harness.unmount();
});

test("a late owner timezone preserves the person's edited timezone", () => {
  const editor = setupAutomationEditor();
  editor.field("IANA timezone", "Europe/Berlin");
  editor.updateProps({ defaultTimezone: "America/Los_Angeles" });
  assert.equal(
    editor.control("IANA timezone", "Field").props.value,
    "Europe/Berlin",
  );
  editor.harness.unmount();
});

test("existing schedules keep their timezone when the owner's preference differs", () => {
  const editor = setupAutomationEditor({
    row: editorRow,
    defaultTimezone: "America/Los_Angeles",
  });
  assert.equal(editor.control("IANA timezone", "Field").props.value, "UTC");
  editor.harness.unmount();
});

test("editing reads the current revision and patches only the changed name", async () => {
  const editor = setupAutomationEditor({ row: editorRow });
  editor.field("Name", "New name");
  editor.press("Save changes");
  await editor.settle();
  assert.deepEqual(
    editor.calls.map((call) => call.method),
    ["detail", "update"],
  );
  assert.deepEqual(JSON.parse(JSON.stringify(editor.calls[1]!.args[1])), {
    label: "New name",
  });
  assert.equal(editor.saved.length, 1);
  editor.harness.unmount();
});

test("a stale server revision prevents the update", async () => {
  const editor = setupAutomationEditor({
    row: editorRow,
    api: {
      detail: async () => ({
        ...editorRow,
        updated_at: "2026-12-11T00:00:00Z",
      }),
    },
  });
  editor.field("Name", "New name");
  editor.press("Save changes");
  await editor.settle();
  assert.deepEqual(
    editor.calls.map((call) => call.method),
    ["detail"],
  );
  assert(
    editor
      .nodes()
      .some(
        (node) =>
          node.props.message ===
          "This automation changed. Reopen it before saving.",
      ),
  );
  editor.harness.unmount();
});

test("account replacement before native dispatch prevents creation", async () => {
  const ready = deferred<void>();
  let dispatched = 0;
  const editor = setupAutomationEditor({
    api: {
      create: async (_input, context) => {
        await ready.promise;
        context.beforeSend();
        dispatched++;
        return { trigger: editorRow };
      },
    },
  });
  editor.field("Name", "Reminder");
  editor.select("Delivery type", "notification");
  editor.press("Create automation");
  editor.setAccount();
  ready.resolve();
  await editor.settle();
  assert.equal(dispatched, 0);
  assert.equal(editor.saved.length, 0);
  editor.harness.unmount();
});

test("issued secrets require explicit reveal or copy and hide on background", async () => {
  const secret = randomUUID();
  const editor = setupAutomationEditor({
    api: {
      create: async () => ({
        trigger: {
          ...editorRow,
          source: "webhook",
          inbound_url: "https://fixture.example/trigger",
        },
        secret,
      }),
    },
  });
  editor.field("Name", "Webhook");
  editor.select("Source", "webhook");
  editor.select("Delivery type", "notification");
  editor.press("Create automation");
  await editor.settle();
  const reveals = () =>
    editor
      .nodes()
      .filter(
        (node) => node.type === "ActionButton" && node.props.label === "Reveal",
      );
  assert(!editor.nodes().some((node) => node.props.children === secret));
  reveals()[1]!.props.onPress();
  assert(editor.nodes().some((node) => node.props.children === secret));
  editor.moveTo("background");
  assert(!editor.nodes().some((node) => node.props.children === secret));
  editor.moveTo("active");
  editor
    .nodes()
    .filter(
      (node) => node.type === "ActionButton" && node.props.label === "Copy",
    )[1]!
    .props.onPress();
  await editor.settle();
  assert.deepEqual(editor.copied, [secret]);
  editor.press("Done");
  assert.equal(editor.saved.length, 1);
  editor.harness.unmount();
});
