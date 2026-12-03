import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { deferred, hookHarness } from "./assistantHookTestHarness";
import { acknowledgementSchema } from "./assistantTypes";

type Element = { type: unknown; props: Record<string, any> };
function nodes(value: any): Element[] {
  return value?.props
    ? [value, ...[value.props.children].flat(Infinity).flatMap(nodes)]
    : [];
}

function setup(onDecision: (choice: "allow" | "deny") => Promise<void>) {
  const props = {
    row: acknowledgementSchema.parse({
      id: "d9428888-122b-41e1-85c5-61cd3cbb3210",
      kind: "action", status: "pending", summary: "Create the issue",
      service_slug: "github", service_name: "GitHub", tool_name: "create_issue",
      created_at: "2026-12-01T00:00:00Z", expires_at: "2099-01-01T00:00:00Z",
    }),
    selected: false, disabled: false, deciding: false, onDecision,
  };
  const h = hookHarness<Element>({
    "react/jsx-runtime": {
      jsx: (type: unknown, props: unknown) => ({ type, props }),
      jsxs: (type: unknown, props: unknown) => ({ type, props }),
    },
    "react-native": { View: "View", StyleSheet: { create: (styles: unknown) => styles } },
    "../../components/ServiceIcon": { ServiceIcon: "ServiceIcon" },
    "../../components/workspace/WorkspaceUI": { Card: "Card", Label: "Label", ActionButton: "Button" },
    "../../theme/ThemeContext": { useTheme: () => ({ colors: {} }) },
  }, { Error });
  const Component = h.load(fileURLToPath(new URL("./AssistantAcknowledgementCard.tsx", import.meta.url)))
    .AssistantAcknowledgementCard as (input: typeof props) => Element;
  h.mount(() => Component(props));
  const button = (label: string) => nodes(h.value()).find((node) => node.props.label === label);
  const alert = () => nodes(h.value()).find((node) => node.props.accessibilityRole === "alert");
  return { h, props, button, alert };
}

test("a confirmation sends one decision per tap sequence and shows request failures beside retryable buttons", async (context) => {
  let request = deferred<void>();
  const choices: string[] = [];
  const x = setup(async (choice) => { choices.push(choice); await request.promise; });
  context.after(() => x.h.unmount());
  const press = x.button("Allow")!.props.onPress;
  press();
  press();
  x.h.flush();
  assert.deepEqual(choices, ["allow"]);
  assert.equal(x.button("Allow")!.props.loading, true);
  assert.equal(x.button("Deny")!.props.disabled, true);
  request.reject(new Error("Connection lost. Try again."));
  await x.h.settle();
  assert.equal(x.alert()?.props.children, "Connection lost. Try again.");
  assert.equal(x.button("Allow")!.props.disabled, false);

  request = deferred<void>();
  x.button("Deny")!.props.onPress();
  x.h.flush();
  assert.equal(x.alert(), undefined);
  assert.equal(x.button("Deny")!.props.loading, true);
  request.resolve();
  await x.h.settle();
  assert.deepEqual(choices, ["allow", "deny"]);
  assert.equal(x.button("Allow"), undefined);
  assert.equal(x.button("Deny"), undefined);
  assert.ok(nodes(x.h.value()).some((node) => node.props.children === "Denied"));
  press();
  await x.h.settle();
  assert.equal(choices.length, 2, "a retained old handler cannot resend a committed decision");
});

test("stale confirmation buttons recheck disabled, pending and expiry state before sending", async (context) => {
  let writes = 0;
  const x = setup(async () => { writes++; });
  context.after(() => x.h.unmount());
  const press = x.button("Allow")!.props.onPress;
  x.props.disabled = true;
  x.h.render();
  press();
  x.props.disabled = false;
  x.props.row.status = "used";
  x.h.render();
  press();
  x.props.row.status = "pending";
  for (const expires_at of ["invalid", "2000-01-01T00:00:00Z"]) {
    x.props.row.expires_at = expires_at;
    x.h.render();
    press();
    assert.equal(x.button("Allow")!.props.disabled, true);
  }
  x.h.unmount();
  press();
  await x.h.settle();
  assert.equal(writes, 0);
});
