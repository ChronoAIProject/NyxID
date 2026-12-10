import assert from "node:assert/strict";
import test from "node:test";
import {
  canReplayWebhookDelivery,
  createAutomationWebhookDeliveriesApi,
} from "./automationWebhookDeliveriesTransport";

const id = "edeb649c-c1bc-4811-a57b-af7f5debaf4c";
const now = "2026-12-08T00:00:00Z";
const delivery = {
  event_id: "fixture/a?b",
  status: "failed" as const,
  attempts: 1,
  last_status_code: 503,
  replay_available: true,
  created_at: now,
  updated_at: now,
};
const webhook = {
  trigger_label: "Synthetic destination",
  destination_origin: "https://receiver.example.test",
  revision: 123,
  can_redeliver: true,
};
const page = {
  deliveries: [delivery],
  webhook,
  page: 1,
  per_page: 20,
  total: 1,
};
const guard = () => {};

test("only write-authorized retained, completed attempts can replay", () => {
  assert.equal(canReplayWebhookDelivery(page, delivery), true);
  assert.equal(
    canReplayWebhookDelivery(
      { ...page, webhook: { ...webhook, can_redeliver: false } },
      delivery,
    ),
    false,
  );
  assert.equal(
    canReplayWebhookDelivery({ ...page, webhook: undefined }, delivery),
    false,
  );
  assert.equal(
    canReplayWebhookDelivery(page, { ...delivery, replay_available: false }),
    false,
  );
  assert.equal(
    canReplayWebhookDelivery(page, { ...delivery, status: "pending" }),
    false,
  );
});

test("replay binds the event to the selected trigger, revision and attempt count", async () => {
  const api = createAutomationWebhookDeliveriesApi(async (path, options) => {
    assert.equal(options.authorityGuard, guard);
    if (!options.method) {
      assert.equal(options.body, undefined);
      assert.equal(path, `/triggers/${id}/deliveries?page=1&per_page=20`);
      return page;
    }
    assert.equal(path, `/triggers/${id}/deliveries/replay`);
    assert.deepEqual(options.body, {
      event_id: delivery.event_id,
      expected_revision: 123,
      expected_attempts: 1,
    });
    assert.equal(options.method, "POST");
    assert.equal(options.retryOnAuthFailure, false);
    return {
      delivery: {
        ...delivery,
        status: "delivered",
        attempts: 2,
        last_status_code: 204,
      },
    };
  });
  assert.deepEqual(await api.list(id, 1, guard), page);
  assert.equal(
    (await api.replay(id, delivery, webhook.revision, guard)).attempts,
    2,
  );
});

test("replacement accounts and mismatched delivery results never get a successful replay receipt", async () => {
  let epoch = 1;
  const authorityGuard = () => {
    if (epoch !== 1) throw new Error("account replaced");
  };
  const api = createAutomationWebhookDeliveriesApi(async (_path, options) => {
    await Promise.resolve();
    options.authorityGuard?.();
    return { delivery: { ...delivery, event_id: "other" } };
  });
  await assert.rejects(
    api.replay(id, delivery, 123, authorityGuard),
    /Could not confirm/,
  );
  const inFlight = api.replay(id, delivery, 123, authorityGuard);
  epoch++;
  await assert.rejects(inFlight, /account replaced/);
});
