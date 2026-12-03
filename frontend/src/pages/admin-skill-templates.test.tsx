import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { catalogCards } from "@/test/skill-template-catalog";
import { adminSkillTemplateSchema } from "@/schemas/skill-template-catalog";
import { AdminSkillTemplatesPage } from "./admin-skill-templates";
const calls = vi.hoisted(() => ({
  write: vi.fn(),
  preview: vi.fn(),
  reload: vi.fn(),
  items: [] as unknown[],
}));
vi.mock("@/hooks/use-admin-skill-templates", () => ({
  useAdminSkillTemplates: () => ({
    data: { items: calls.items },
    isPending: false,
    refetch: calls.reload,
  }),
  useCatalogWrite: () => ({
    mutate: calls.write,
    isPending: false,
    error: null,
  }),
  useCatalogSourcePreview: () => ({
    mutate: calls.preview,
    isPending: false,
    error: null,
  }),
}));
beforeEach(() => {
  calls.write.mockReset();
  calls.preview.mockReset();
  const card = catalogCards[0]!;
  calls.items = [
    adminSkillTemplateSchema.parse({
      id: "10000000-0000-4000-8000-000000000001",
      slug: card.slug,
      revision: 12,
      binding_revision: 7,
      status: "draft",
      source: null,
      projection: null,
      staged: null,
      curated: {
        category: card.category,
        featured: false,
        rank: 0,
        locales: { en: { ...card.locales.en, override_reason: null } },
      },
      reconcile: {
        mechanical: { state: "never" },
        editorial: { state: "unreviewed" },
        drift_signals: [],
        last_error_code: null,
        last_success_at: null,
      },
    }),
  ];
});
it("saves against the observed revision and never infers a human review", async () => {
  render(<AdminSkillTemplatesPage />);
  fireEvent.click(
    screen.getByRole("button", { name: /Fixture research task/ }),
  );
  fireEvent.change(screen.getAllByLabelText("Title")[0]!, {
    target: { value: "Changed fixture promise" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Save draft" }));
  await waitFor(() => expect(calls.write).toHaveBeenCalledTimes(1));
  const request = calls.write.mock.calls[0]![0];
  expect(request).toMatchObject({
    slug: catalogCards[0]!.slug,
    action: "set",
    body: {
      expected_revision: 12,
      curated: { locales: { en: { title: "Changed fixture promise" } } },
    },
  });
  expect(request.body).not.toHaveProperty("review");
  expect(request.body).not.toHaveProperty("projection");
  expect(request.body).not.toHaveProperty("binding_revision");
});
it("submits only explicit review parts, suitability note and publisher attestation", async () => {
  render(<AdminSkillTemplatesPage />);
  fireEvent.click(
    screen.getByRole("button", { name: /Fixture research task/ }),
  );
  fireEvent.click(screen.getByLabelText("Record an explicit review"));
  fireEvent.click(screen.getByLabelText("Source", { exact: true }));
  fireEvent.click(screen.getByLabelText("Metadata", { exact: true }));
  fireEvent.click(screen.getByLabelText("Card promises"));
  fireEvent.change(screen.getByLabelText("Suitability note"), {
    target: { value: "TEST DATA ONLY: explicit human suitability decision." },
  });
  fireEvent.click(
    screen.getByLabelText(
      "I attest that this person or unknown publisher is suitable for this template.",
    ),
  );
  fireEvent.click(screen.getByRole("button", { name: "Save draft" }));
  await waitFor(() => expect(calls.write).toHaveBeenCalledTimes(1));
  expect(calls.write.mock.calls[0]![0].body.review).toEqual({
    parts: ["source", "meta", "curated"],
    suitability_note: "TEST DATA ONLY: explicit human suitability decision.",
    person_publisher_attested: true,
  });
});
it("keeps publish and retire separate from saving editor fields", () => {
  render(<AdminSkillTemplatesPage />);
  fireEvent.click(
    screen.getByRole("button", { name: /Fixture research task/ }),
  );
  fireEvent.click(screen.getByRole("button", { name: "Publish" }));
  expect(calls.write).toHaveBeenLastCalledWith({
    slug: catalogCards[0]!.slug,
    action: "publish",
    body: { expected_revision: 12 },
  });
  fireEvent.click(screen.getByRole("button", { name: "Retire" }));
  expect(calls.write).toHaveBeenLastCalledWith({
    slug: catalogCards[0]!.slug,
    action: "set",
    body: { expected_revision: 12, status: "retired" },
  });
});

it.each([false, true])(
  "retains the working revision's publisher attestation (staged=%s)",
  async (staged) => {
    const entry = calls.items[0] as Record<string, unknown>;
    calls.items = [
      adminSkillTemplateSchema.parse({
        ...entry,
        review: { person_publisher_attested: !staged },
        staged: staged
          ? { ...entry, review: { person_publisher_attested: true } }
          : null,
      }),
    ];
    render(<AdminSkillTemplatesPage />);
    fireEvent.click(
      screen.getByRole("button", { name: /Fixture research task/ }),
    );
    fireEvent.click(screen.getByLabelText("Record an explicit review"));
    expect(
      screen.getByLabelText(
        "I attest that this person or unknown publisher is suitable for this template.",
      ),
    ).toBeChecked();
    fireEvent.click(screen.getByLabelText("Metadata", { exact: true }));
    fireEvent.change(screen.getByLabelText("Suitability note"), {
      target: { value: "TEST DATA ONLY: metadata review retains attestation." },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save draft" }));
    await waitFor(() => expect(calls.write).toHaveBeenCalledTimes(1));
    expect(
      calls.write.mock.calls[0]![0].body.review.person_publisher_attested,
    ).toBe(true);
  },
);
