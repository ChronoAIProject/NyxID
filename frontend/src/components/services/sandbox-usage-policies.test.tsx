import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { SandboxUsagePolicies } from "./sandbox-usage-policies";

const api = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", () => ({ api }));
const person = "00000000-0000-4000-8000-000000000002";
vi.mock("@/hooks/use-admin", () => ({
  useAdminUsers: () => ({
    data: { users: [{ id: person, display_name: "Ada", email: "a@example.com", is_active: true }] },
    isPending: false,
    isError: false,
  }),
}));

const service = "00000000-0000-4000-8000-000000000001";
const path = `/admin/billing/services/${service}/sandbox/policies`;
const streams = ["3", "4"].map((end) => ({
  stream_id: `00000000-0000-4000-8000-00000000000${end}`,
  sequence: Number(end),
  digest: end.repeat(64),
}));
const preview = {
  version: 0,
  account_id: person,
  earliest_effective_from: "2030-01-08T00:05:37Z",
  latest_effective_from: "2030-02-07T23:59:41Z",
  streams_truncated: false,
  low_limit_credits: "5",
  peak_credits_per_minute: "0.001330236",
  minimum_buffer_credits: "0.007981416",
  streams,
};
const published = {
  version: 1,
  account_id: person,
  effective_from: "2030-01-08T00:15:37Z",
  buffer_credits: "0.007981416",
  stream_count: 1,
  created_at: "2029-12-31T00:00:00Z",
};
let history: unknown[];
const fixedPerson = "For now, you cannot change the selected person after publishing.";

function localTime(instant: string) {
  const date = new Date(instant);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function show() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <SandboxUsagePolicies serviceId={service} />
    </QueryClientProvider>,
  );
  return userEvent.setup();
}

async function askForPreview(user: ReturnType<typeof userEvent.setup>) {
  for (const [label, value] of [
    ["Sandboxes at the same time", "2"],
    ["Largest CPU (millicores)", "1000"],
    ["Largest memory (MiB)", "1024"],
    ["Largest disk (GiB)", "10"],
    ["Reporting and processing lag (seconds)", "60"],
    ["Time to stop, with one retry (seconds)", "61"],
  ] as const) {
    fireEvent.change(await screen.findByLabelText(label), { target: { value } });
  }
  await user.click(screen.getByRole("button", { name: "Preview policy" }));
}

describe("Sandbox usage policy", () => {
  beforeEach(() => {
    history = [];
    api.get.mockReset().mockImplementation(async () => history);
    api.post.mockReset().mockImplementation(async (to: string) => {
      if (to === `${path}/preview`) return preview;
      history = [published];
      return published;
    });
  });

  it("selects nobody by default and sends nothing until a person is chosen", async () => {
    const user = show();
    expect(await screen.findByLabelText("Person")).toHaveValue("");
    expect(screen.queryByText(fixedPerson)).not.toBeInTheDocument();
    await askForPreview(user);
    expect(await screen.findByText("Choose a person.")).toBeInTheDocument();
    expect(api.post).not.toHaveBeenCalled();
  });

  it("publishes exactly what the preview showed, without the stream left out", async () => {
    const user = show();
    await user.selectOptions(await screen.findByLabelText("Person"), person);
    await askForPreview(user);
    expect(await screen.findByText("0.001330236")).toBeInTheDocument();
    const sizing = {
      concurrent_sandboxes: 2,
      cpu_millis: 1000,
      memory_mib: 1024,
      disk_gib: 10,
      reporting_lag_ms: 60_000,
      stop_ms: 61_000,
    };
    expect(api.post).toHaveBeenCalledWith(`${path}/preview`, { account_id: person, sizing });
    expect(screen.getByLabelText("Prepaid buffer (credits)")).toHaveValue("0.007981416");
    const button = screen.getByRole("button", { name: "Publish policy version" });
    expect(button.previousElementSibling).toHaveTextContent(fixedPerson);
    expect(screen.queryByText(/Only the 1,000 streams/)).not.toBeInTheDocument();
    expect(screen.getByText("Earliest start").nextElementSibling).toHaveTextContent(/Jan .*\d{2}:\d{2}:37 GMT/);
    expect(screen.getByText("Latest start").nextElementSibling).toHaveTextContent(/Feb .*\d{2}:\d{2}:41 GMT/);
    await user.click(screen.getByRole("checkbox", { name: new RegExp(streams[1]!.stream_id) }));
    await user.click(screen.getByRole("button", { name: "Publish policy version" }));
    await waitFor(() =>
      expect(api.post).toHaveBeenCalledWith(path, {
        account_id: person,
        sizing,
        expected_version: 0,
        effective_from: "2030-01-08T00:15:37.000Z",
        buffer_credits: "0.007981416",
        streams: [streams[0]],
      }),
    );
    // The history moved on: the person is fixed now and the old preview is gone.
    await waitFor(() => expect(screen.getByLabelText("Person")).toHaveAttribute("readonly"));
    expect(screen.getByRole("cell", { name: /Jan .*\d{2}:\d{2}:37 GMT/ })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Publish policy version" })).not.toBeInTheDocument();
  });

  it("shows a shortened list and limits later versions to the server's last second", async () => {
    history = [published];
    const latest = "2030-02-07T23:59:41Z";
    api.post.mockResolvedValueOnce({
      ...preview,
      version: 1,
      earliest_effective_from: "2030-02-07T23:59:40Z",
      latest_effective_from: latest,
      streams_truncated: true,
    });
    const user = show();
    await askForPreview(user);
    expect(await screen.findByText(/Only the 1,000 streams/)).toBeInTheDocument();
    expect(screen.queryByText(fixedPerson)).not.toBeInTheDocument();
    const input = screen.getByLabelText("Effective from (local time)");
    expect(input).toHaveAttribute("max", localTime(latest));
    expect(input).toHaveAttribute("step", "1");
    expect(input).toHaveValue(localTime(latest));
    fireEvent.change(input, { target: { value: localTime("2030-02-07T23:59:42Z") } });
    const button = screen.getByRole("button", { name: "Publish policy version" });
    await user.click(button);
    expect(await screen.findByText("Choose a start no later than the latest allowed time.")).toBeInTheDocument();
    expect(api.post).toHaveBeenCalledTimes(1);
    fireEvent.change(input, { target: { value: localTime(latest) } });
    await user.click(button);
    await waitFor(() => expect(api.post).toHaveBeenCalledWith(path, expect.objectContaining({
      expected_version: 1,
      effective_from: "2030-02-07T23:59:41.000Z",
    })));
  });

  it("drops the preview when a value changes", async () => {
    const user = show();
    await user.selectOptions(await screen.findByLabelText("Person"), person);
    await askForPreview(user);
    await screen.findByRole("button", { name: "Publish policy version" });
    fireEvent.change(screen.getByLabelText("Largest disk (GiB)"), { target: { value: "20" } });
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Publish policy version" })).not.toBeInTheDocument(),
    );
  });

  it("refuses an empty selection and a start that is too early before sending", async () => {
    const user = show();
    await user.selectOptions(await screen.findByLabelText("Person"), person);
    await askForPreview(user);
    await screen.findByRole("button", { name: "Publish policy version" });
    for (const stream of streams) {
      await user.click(screen.getByRole("checkbox", { name: new RegExp(stream.stream_id) }));
    }
    await user.click(screen.getByRole("button", { name: "Publish policy version" }));
    expect(await screen.findByText("Select at least one usage stream.")).toBeInTheDocument();
    await user.click(screen.getByRole("checkbox", { name: new RegExp(streams[0]!.stream_id) }));
    fireEvent.change(screen.getByLabelText("Effective from (local time)"), {
      target: { value: "2029-12-01T00:00:00" },
    });
    await user.click(screen.getByRole("button", { name: "Publish policy version" }));
    expect(
      await screen.findByText("Choose a start at or after the earliest allowed time."),
    ).toBeInTheDocument();
    expect(api.post).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["a later version", [published]],
    ["the first version", []],
  ])("keeps the refusal visible when someone else has published %s", async (_, before) => {
    history = before;
    api.post.mockImplementation(async (to: string) => {
      if (to === `${path}/preview`) return { ...preview, version: before.length };
      history = [{ ...published, version: before.length + 1 }, ...before];
      throw new Error("Sandbox policy history changed; reload before publishing");
    });
    const user = show();
    const who = await screen.findByLabelText("Person");
    if (!before.length) await user.selectOptions(who, person);
    expect(who).toHaveValue(person);
    await askForPreview(user);
    await user.click(await screen.findByRole("button", { name: "Publish policy version" }));
    expect(
      await screen.findByText("Sandbox policy history changed; reload before publishing"),
    ).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Publish policy version" })).not.toBeInTheDocument(),
    );
    expect(
      screen.getByText("Sandbox policy history changed; reload before publishing"),
    ).toBeInTheDocument();
  });
});
