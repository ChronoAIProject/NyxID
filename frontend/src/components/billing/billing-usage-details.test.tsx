import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { TooltipProvider } from "@/components/ui/tooltip";
import { afterEach, describe, expect, it } from "vitest";
import { appI18n } from "@/i18n";
import { AllowanceFunding, ExpandableUsage, ServiceUsage } from "./billing-usage-details";
import { billingCatalog, billingRow } from "@/test/billing-fixture";

afterEach(async () => {
  cleanup();
  await appI18n.changeLanguage("en");
});

const operationCatalog = [...billingCatalog, { slug: "event-gateway", name: "Agent Event Gateway", inference: null }];
const operationRows = [
  billingRow({ operation: null }),
  billingRow({ operation: "Base price" }),
  billingRow({ operation: "dispatch_event" }),
  billingRow({ service_slug: "event-gateway", service_id: "gateway", operation: null }),
];

it("localizes missing operation labels while keeping the open group and named operations", async () => {
  await appI18n.changeLanguage("zh-CN");
  render(<ExpandableUsage catalog={operationCatalog} rows={operationRows} dimension="operation" />);
  const label = screen.getByText("Example LLM · 基础价格", { selector: "summary strong" });
  expect(screen.getByText("Agent Event Gateway · 基础价格", { selector: "summary strong" })).toBeVisible();
  const named = screen.getByText("Example LLM · Base price", { selector: "summary strong" });
  expect(screen.getByText("Example LLM · dispatch_event", { selector: "summary strong" })).toBeVisible();
  const details = label.closest("details");
  await userEvent.click(label);
  expect(details).toHaveAttribute("open");

  await act(() => appI18n.changeLanguage("zh-TW"));
  expect(screen.getByText("Example LLM · 基礎價格", { selector: "summary strong" }).closest("details")).toBe(details);
  expect(details).toHaveAttribute("open");
  expect(named).toHaveTextContent("Example LLM · Base price");

  await act(() => appI18n.changeLanguage("en"));
  expect(details).toHaveTextContent("Example LLM · Base price");
  expect(details).toHaveAttribute("open");
  expect(named).toHaveTextContent("Example LLM · Base price");
});

it("matches the localized base-price display name in operation search", async () => {
  await appI18n.changeLanguage("zh-CN");
  const { container } = render(
    <ExpandableUsage catalog={operationCatalog} rows={operationRows} dimension="operation" search="Example LLM · 基础价格" />,
  );
  expect(screen.getByText("Example LLM · 基础价格", { selector: "summary strong" })).toBeVisible();
  expect(container.querySelectorAll("details")).toHaveLength(1);
});

describe("retained and permanent usage", () => {
  it("renders separate recent and older lines while counting one service", () => {
    const recent = billingRow({ service_slug: "svc", service_id: "svc", detail_retained: true, lago_acked: false, events: 2 });
    const older = billingRow({ ...recent, detail_retained: false, events: 3 });
    const { container } = render(<ServiceUsage catalog={[]} rows={[recent, older]} />);
    expect(container.querySelectorAll("details")).toHaveLength(2);
    expect(Array.from(container.querySelectorAll(".usage-status"), (node) => node.textContent)).toEqual(["Pending", "Unavailable"]);
    expect(screen.getByText("svc · Older than 30 days")).toBeInTheDocument();
    expect(container.querySelector("h4 span")?.textContent).toBe("1 service");
  });
  it("labels the meter count consistently when a service is opened, closed and reopened", async () => {
    const rows = ["requests", "images", "bytes"].map((metric) => billingRow({ metric }));
    const { container } = render(<TooltipProvider><ServiceUsage catalog={[]} rows={rows} /></TooltipProvider>);
    const summary = container.querySelector("summary")!;
    const user = userEvent.setup();
    for (const open of [true, false, true]) {
      await user.click(summary);
      expect(summary.parentElement).toHaveProperty("open", open);
      expect(summary.querySelector("small")?.textContent).toBe("3 metered units");
    }
  });
  it("keeps one service in one category when its rows carry a connection slug", () => {
    const catalog = [
      { slug: "llm-one", name: "LLM One", inference: { protocol: "openai" } },
      { slug: "connected-app", name: "Connected App", inference: null },
    ] as unknown as Parameters<typeof ServiceUsage>[0]["catalog"];
    const rows = [
      billingRow({ service_id: "catalog-llm", service_slug: "llm-one", metric: "input_tokens" }),
      billingRow({ service_id: "catalog-llm", service_slug: "my-llm-connection", metric: "requests" }),
      billingRow({ service_id: "catalog-app", service_slug: "connected-app" }),
    ];
    const { container } = render(<ServiceUsage catalog={catalog} rows={rows} />);
    const headings = Array.from(container.querySelectorAll("h4"), (node) => node.textContent);
    expect(headings).toEqual(["AI models1 service", "Connected apps1 service"]);
    expect(Array.from(container.querySelectorAll(".expandable-name strong"), (node) => node.textContent).sort())
      .toEqual(["Connected App", "LLM One"]);
    expect(screen.queryByText("my llm connection")).not.toBeInTheDocument();
  });
  it("does not display zero allowance units when older units were not retained", () => {
    render(<AllowanceFunding rows={[billingRow({ detail_retained: false, allowance_quantity: 0 })]} />);
    expect(screen.getByText("Unavailable")).toBeInTheDocument();
  });
});
