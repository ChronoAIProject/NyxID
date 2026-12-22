import type { ChannelBotItem, ChannelBotDetail, ChannelPlatform, ChannelPlatformDescriptor, ChannelRegistrationField, CreateChannelBotRequest } from "@/types/channels";

export const TELEGRAM_MANAGER_DELETION_NOTE = "Bot creation and the manager webhook will remain available. The manager token stays in Admin → Platform Credentials → Telegram — bot creation.";

export function isMetaInbox(platform: string) {
  return platform === "messenger" || platform === "instagram";
}

export function channelDeletionNote(bot: ChannelBotItem, managedNote?: string) {
  if (bot.credential_source === "telegram_manager") return TELEGRAM_MANAGER_DELETION_NOTE;
  if (isMetaInbox(bot.platform) && bot.credential_source !== "platform") {
    return "After unsubscribe, NyxID erases this inbox’s guest conversations, message records and delivery history.";
  }
  return bot.credential_source !== "user" ? managedNote : undefined;
}

export type ChannelCredentialField = Exclude<Extract<keyof CreateChannelBotRequest, string>, "platform" | "label" | "target_org_id">;
export type ManagedFlow = "meta_embedded_signup" | "oauth_connection" | "meta_oauth";
export interface ChannelFieldDescriptor extends Omit<ChannelRegistrationField, "name"> {
  readonly name: ChannelCredentialField;
  readonly configuredKey?: keyof Pick<ChannelBotDetail, "app_secret_configured" | "lark_verification_token_configured" | "lark_encrypt_key_configured">;
}
const configuredKeys: Record<string, ChannelFieldDescriptor["configuredKey"]> = {
  app_secret_encrypted: "app_secret_configured",
  lark_verification_token_encrypted: "lark_verification_token_configured",
  lark_encrypt_key_encrypted: "lark_encrypt_key_configured",
};

export function platformView(descriptor?: ChannelPlatformDescriptor, id = "") {
  const candidate = descriptor?.managed_onboarding?.flow;
  const flow: ManagedFlow | undefined = candidate === "meta_embedded_signup" || candidate === "oauth_connection" || candidate === "meta_oauth" ? candidate : undefined;
  return {
    label: descriptor?.display_name ?? id,
    activities: descriptor?.activities ?? [],
    enabled: descriptor?.enabled ?? false,
    fields: (descriptor?.registration.fields ?? []).map((field): ChannelFieldDescriptor => ({
      ...field, name: field.name as ChannelCredentialField, configuredKey: configuredKeys[field.storage],
    })),
    managedOnly: descriptor?.managed_only ?? false,
    managedFlow: flow,
    webhookDocs: descriptor?.registration.documentation_url ?? undefined,
    webhookIngestion: descriptor?.registration.webhook_ingestion ?? false,
    identityLabel: descriptor?.registration.fields.find((field) => field.storage === "platform_bot_id")?.label,
    detailFields: (descriptor?.registration.fields ?? []).filter((f) => !f.secret && f.storage !== "platform_bot_id")
      .map((f) => ({ name: f.name as keyof ChannelBotDetail, label: f.label })),
    setupNote: descriptor?.registration.setup_instructions.length ? {
      title: "Setup instructions", text: descriptor.registration.setup_instructions.join(" "),
    } : undefined,
    advancedLabel: "Advanced: use your own credentials",
    connectLabel: `Connect ${descriptor?.display_name ?? id} account`,
    connectedLabel: "Connected account",
    deletionNote: flow === "meta_oauth"
      ? "Disconnecting removes this inbox subscription. Other inboxes connected with the same login stay connected."
      : descriptor?.managed_onboarding ? "The platform account stays connected. Manage it separately in your account's connections." : undefined,
  };
}
export function channelPlatformViews(descriptors: readonly ChannelPlatformDescriptor[]) {
  return Object.fromEntries(descriptors.map((d) => [d.platform, platformView(d)]));
}

/** Search parsing is syntactic. The live catalog decides whether a flow is enabled. */
export function managedConnectPlatform(value: unknown): ChannelPlatform | undefined {
  return typeof value === "string" && /^[a-z][a-z0-9-]{0,63}$/.test(value) ? value as ChannelPlatform : undefined;
}

export function channelCredentialPayload(
  data: Readonly<Record<string, string | undefined>>,
  fields: readonly Pick<ChannelRegistrationField, "name">[],
) {
  return Object.fromEntries(fields.flatMap(({ name }) => {
    const value = data[name]?.trim();
    return value ? [[name, value]] : [];
  }));
}

export function channelBotRegistrationPayload(data: CreateChannelBotRequest, descriptor: ChannelPlatformDescriptor): CreateChannelBotRequest {
  const fields = channelCredentialPayload(data, descriptor.registration.fields);
  return { platform: data.platform, label: data.label.trim(), target_org_id: data.target_org_id || undefined, ...fields };
}
export type ChannelMutableField = Exclude<ChannelCredentialField, "phone_number_id" | "waba_id" | "public_key">;
export function editableChannelFields(descriptor: ReturnType<typeof platformView>) {
  return descriptor.fields.filter((field): field is ChannelFieldDescriptor & { readonly name: ChannelMutableField } => field.patchable);
}
