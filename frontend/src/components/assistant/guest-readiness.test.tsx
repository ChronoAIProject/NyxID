import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { guestReadinessSchema } from "@/schemas/assistant-nyxagent";
import { GuestReadiness } from "./guest-readiness";

describe("guest model readiness", () => {
  it("does not invent readiness for an older server", () => {
    const { container } = render(<GuestReadiness />);
    expect(container.textContent).toBe("");
  });
  it("explains ready model and owner billing without widening services", () => {
    render(<GuestReadiness readiness={{ status: "ready" }} />);
    expect(screen.getByText("Model ready for visitors")).toBeTruthy();
    expect(screen.getByText(/Service permissions still apply.*billed to you/)).toBeTruthy();
  });
  it.each([
    { status: "pending", reason: null, fix: null },
    { status: "not_ready", reason: "profile_unknown", fix: "Old server guidance" },
  ])("describes automatic first-visitor setup neutrally for $status", (value) => {
    render(<GuestReadiness readiness={guestReadinessSchema.parse(value)} />);
    expect(screen.getByText("Setup starts automatically when the first visitor sends a message.")).toHaveClass("text-muted-foreground");
    expect(screen.queryByText("Visitor setup needs attention")).toBeNull();
    expect(screen.queryByText("Old server guidance")).toBeNull();
  });
  it.each([
    "connection_not_platform", "connection_override", "catalog_inactive_or_not_master",
    "target_mismatch", "header_mismatch", "route_mismatch", "model_connection_unavailable", "setup_timeout",
  ])("shows the owner fix for %s", (reason) => {
    const { container } = render(<GuestReadiness readiness={{ status: "not_ready", reason, fix: "Send one message to this assistant yourself." }} />);
    expect(screen.getByText("Visitor setup needs attention")).toHaveClass("text-warning");
    expect(screen.getByText("Send one message to this assistant yourself.")).toBeTruthy();
    expect(container.textContent).not.toContain(reason);
  });
  it("shows automatic setup without asking the owner to send a message", () => {
    const { container } = render(<GuestReadiness readiness={{ status: "setting_up" }} />);
    expect(screen.getByText("Setting up for visitors…")).toBeTruthy();
    expect(container.textContent).not.toContain("needs attention");
    expect(container.textContent).not.toContain("Send one message");
  });
});
