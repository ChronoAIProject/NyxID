const numberFields = ["account_id", "phone_number", "application_id", "resource_id"] as const;
const speechFields = ["resource_id"] as const;

// Initial rendering historically uses these defaults even before a profile change.
export const initialAdapterValues = {
  account_id: "",
  application_id: "",
  voice: "Telnyx.Ultra.Callie",
} as const;

export function adapterSetupProfile(id: string) {
  const provider = id.split(".")[0] ?? "";
  const custom = provider === "elevenlabs";
  return {
    provider,
    custom,
    fields: custom ? speechFields : numberFields,
    needsWebhookKey: provider === "telnyx",
    voice: id.startsWith("twilio.") ? "en-US-Standard-A" : initialAdapterValues.voice,
    account: id.startsWith("elevenlabs.")
      ? { account_id: "elevenlabs", application_id: "external-speech" }
      : undefined,
  };
}
