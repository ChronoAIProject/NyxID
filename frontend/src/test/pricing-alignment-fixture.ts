export const runtimeRate = {
  rate_version: "runtime-rate-1",
  profile_version: "remote-machine",
  profile: {
    profile_version: "remote-machine",
    cpu_millis: 2000,
    memory_mib: 2048,
    workspace_gib: 20,
    ephemeral_gib: null,
  },
  metric: "machine_running_seconds",
  credits_per_second: "0.000040",
  sync_status: "pending",
  retired: false,
  verified_at: null,
  created_at: "2026-12-01T00:00:00Z",
} as const;
export const runtimeBilling = {
  sku: "remote-machine-runtime",
  allowance_service_ref: "remote-machine-runtime",
  allowance_metrics: ["machine_running_seconds"],
  credential_service: false,
  no_instance_cap: true,
  paused_storage_free: true,
  rates: [runtimeRate],
};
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
