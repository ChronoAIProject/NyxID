import { expect, it } from "vitest";
import { adapterSetupProfile, initialAdapterValues } from "./channel-adapter-setup";
import { channelCredentialPayload } from "./channel-platforms";

it("projects only declared, nonblank credentials in descriptor order", () => {
  const fields = [{ name: "app_id" }, { name: "bot_token" }, { name: "app_secret" }];
  const payload = channelCredentialPayload(
    { app_secret: "  ", bot_token: " abc ", app_id: " 42", encrypt_key: "hidden" },
    fields,
  );
  expect(Object.keys(payload)).toEqual(["app_id", "bot_token"]);
  expect(payload).toEqual({ app_id: "42", bot_token: "abc" });
});

it("preserves the initial values and profile change defaults", () => {
  expect(initialAdapterValues).toEqual({ voice: "Telnyx.Ultra.Callie", account_id: "", application_id: "" });
  for (const kind of ["conversation_relay", "messaging"]) {
    const telnyx = adapterSetupProfile("telnyx." + kind);
    const twilio = adapterSetupProfile("twilio." + kind);
    expect(telnyx.needsWebhookKey).toBe(true);
    expect(twilio.needsWebhookKey).toBe(false);
    expect(twilio.voice).toBe("en-US-Standard-A");
    expect(telnyx.voice).toBe(initialAdapterValues.voice);
    expect(telnyx.fields).toEqual(["account_id", "phone_number", "application_id", "resource_id"]);
    expect(twilio.fields).toEqual(telnyx.fields);
    expect(twilio.account).toBeUndefined();
  }
  const custom = adapterSetupProfile("elevenlabs.custom_llm");
  expect(custom.fields).toEqual(["resource_id"]);
  expect(custom.account).toEqual({ account_id: "elevenlabs", application_id: "external-speech" });
});
