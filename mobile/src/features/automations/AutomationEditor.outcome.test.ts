import assert from "node:assert/strict";
import test from "node:test";
import { ApiError } from "../../lib/api/ApiError";
import {
  setupAutomationEditor,
  editorRow,
} from "./automationEditorTestHarness";

for (const failure of [
  new Error("Response lost"),
  new ApiError({
    errorKey: "internal",
    errorCode: 1000,
    statusCode: 500,
    message: "Unavailable",
  }),
  new SyntaxError("Invalid response"),
]) {
  test(`an uncertain create cannot be resubmitted after ${failure.name}`, async () => {
    let accepted = 0;
    const editor = setupAutomationEditor({
      api: {
        create: async (_input, context) => {
          context.beforeSend();
          accepted++;
          throw failure;
        },
      },
    });
    editor.field("Name", "Reminder");
    editor.select("Delivery type", "notification");
    const submit = editor.control("Create automation", "ActionButton").props
      .onPress;
    submit();
    await editor.settle();
    // Even an already-captured callback cannot replay the create intent.
    submit();
    await editor.settle();
    assert.equal(accepted, 1);
    assert(
      !editor
        .nodes()
        .some(
          (node) =>
            node.type === "ActionButton" &&
            node.props.label === "Create automation",
        ),
    );
    editor.press("Review automations");
    assert.equal(editor.uncertain, 1);
    assert.equal(editor.saved.length, 0);
    editor.harness.unmount();
  });
}

test("a confirmed validation refusal permits correction and retry", async () => {
  let calls = 0;
  const editor = setupAutomationEditor({
    api: {
      create: async (_input, context) => {
        context.beforeSend();
        if (++calls === 1)
          throw new ApiError({
            errorKey: "validation_error",
            errorCode: 1001,
            statusCode: 400,
            message: "Schedule invalid",
          });
        return { trigger: editorRow };
      },
    },
  });
  editor.field("Name", "Reminder");
  editor.select("Delivery type", "notification");
  editor.press("Create automation");
  await editor.settle();
  editor.field("Name", "Corrected reminder");
  editor.press("Create automation");
  await editor.settle();
  assert.equal(calls, 2);
  assert.equal(editor.saved.length, 1);
  editor.harness.unmount();
});

test("a local failure before dispatch remains retryable", async () => {
  const editor = setupAutomationEditor({
    api: {
      create: async () => {
        throw new Error("Native session read unavailable");
      },
    },
  });
  editor.field("Name", "Reminder");
  editor.select("Delivery type", "notification");
  editor.press("Create automation");
  await editor.settle();
  assert(editor.control("Create automation", "ActionButton"));
  assert.equal(editor.uncertain, 0);
  editor.harness.unmount();
});
