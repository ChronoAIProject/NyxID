import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { MachineDesktopPanel } from "./machine-desktop-panel";
import { Socket, desktopSession, drawFullFrame, installDesktopSocketFixtures } from "./machine-desktop-panel.test-fixtures";

vi.mock("@/hooks/use-machine-access", () => ({
  useMachineContexts: () => ({ data: [], isError: false }),
  useMachineAccess: () => ({ data: [] }),
}));

installDesktopSocketFixtures();

const taking = { controller: "taking", controls: false };
const lease = { kind: "lease_active", retry_after_ms: 1_500 };
const inputRecovery = {
  version: 1,
  runtime_id: "runtime-1",
  session_id: desktopSession,
  delivery_state: "confirmed",
};

async function admit(socket: Socket, controlWait: typeof lease | { kind: "none" }) {
  socket.message({
    type: "connected",
    session_id: desktopSession,
    ...taking,
    input_recovery: inputRecovery,
    control_wait: controlWait,
  });
  await drawFullFrame(socket, screen.getByLabelText(/Machine screen/));
}

function expectExplicitTakeover(socket: Socket) {
  const canvas = screen.getByLabelText(/Machine screen/);
  const take = screen.getByRole("button", { name: "Take control" });
  expect(socket.send).not.toHaveBeenCalled();
  expect(canvas).toHaveAttribute("tabindex", "-1");
  expect(take).toBeEnabled();

  fireEvent.click(take);
  expect(take).toBeDisabled();
  fireEvent.click(take);
  expect(socket.send.mock.calls.map(([message]) => message)).toEqual([
    JSON.stringify({ type: "take_control" }),
  ]);
  expect(canvas).toHaveAttribute("tabindex", "-1");
  socket.message({ type: "state", controller: "owner", controls: true });
  expect(canvas).toHaveAttribute("tabindex", "0");
}

it("allows an explicit takeover when the lease expires with the controller still taking", async () => {
  render(<MachineDesktopPanel nodeId="stalled-takeover" />);
  const socket = Socket.instances[0]!;
  await admit(socket, lease);
  const take = screen.getByRole("button", { name: "Take control" });
  expect(take).toBeDisabled();
  fireEvent.click(take);
  act(() => vi.advanceTimersByTime(1_500));
  expect(screen.getByText(/You can try Take control again/)).toBeVisible();
  expectExplicitTakeover(socket);
});

it("allows an explicit takeover after reopening with taking and no lease wait", async () => {
  const first = render(<MachineDesktopPanel nodeId="reopened-takeover" />);
  await admit(Socket.instances[0]!, lease);
  expect(screen.getByRole("button", { name: "Take control" })).toBeDisabled();
  first.unmount();

  render(<MachineDesktopPanel nodeId="reopened-takeover" />);
  const reopened = Socket.instances[1]!;
  await admit(reopened, { kind: "none" });
  expect(screen.queryByText(/A previous desktop control session/)).not.toBeInTheDocument();
  expectExplicitTakeover(reopened);
});
