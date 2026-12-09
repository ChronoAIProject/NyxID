export const pricingModel = {
  id: "nyxid/test-model",
  display_name: "Published Model",
  description: "Public model pricing",
  capabilities: {
    protocols: ["openai_chat"],
    input_modalities: ["text"],
    output_modalities: ["text"],
  },
  availability: "available",
  retail_prices: [
    {
      available: true,
      variant: { quality: "standard" },
      components: [
        {
          metric: "input_tokens",
          selector: { kind: "input" },
          credits_per_unit: "0.000000000001",
          explicit_free: false,
        },
        {
          metric: "output_tokens",
          selector: { kind: "output" },
          credits_per_unit: "0.000012",
          explicit_free: false,
        },
      ],
    },
  ],
};
export const paidServiceBilling = {
  platform_billable: true,
  platform_key_pricing: {
    metric: "requests",
    credits_per_unit: "0.01",
    sync_status: "synced" as const,
    components: [
      {
        metric: "voice_seconds",
        credits_per_unit: "0.000000000001",
        sync_status: "synced" as const,
      },
    ],
    operations: [
      {
        operation: "send_dm",
        credits_per_unit: "0.015",
        sync_status: "synced" as const,
      },
      {
        operation: "read_user",
        credits_per_unit: "0.02",
        sync_status: "failed" as const,
      },
    ],
  },
  byok_pricing: {
    metric: "requests",
    credits_per_unit: "0",
    sync_status: "synced" as const,
  },
};
