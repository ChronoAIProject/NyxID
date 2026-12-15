import assert from "node:assert/strict";
import test from "node:test";
import type { VoiceOption, VoicePreferences } from "./voiceContracts";
import { setAppTranslationLanguage } from "../../../i18n/appTranslation";
import {
  chooseVoiceOption,
  composerTrailingControl,
  resolveVoicePreferences,
  voiceElapsed,
  voiceOptionKey,
  voiceTariff,
} from "./voiceSelection";

const serviceId = "11111111-1111-4111-8111-111111111111";
const connectionId = "22222222-2222-4222-8222-222222222222";
function option(patch: Partial<VoiceOption> = {}): VoiceOption {
  return {
    service_id: serviceId,
    connection_id: null,
    key_source: "platform",
    model: "gpt-live-1",
    model_label: "GPT Live",
    default_model: true,
    voice: {
      protocol: "openai_live",
      models: [{ id: "gpt-live-1", label: "GPT Live", default: true }],
      voices: [{ id: "marin", label: "Marin" }],
      usage_source: "provider_reported",
      billing_metrics: ["voice_seconds"],
    },
    available: true,
    unavailable_reason: null,
    billing_owner: "person",
    pricing: null,
    ...patch,
  };
}
function preferences(value: VoiceOption): VoicePreferences {
  return {
    service_id: value.service_id,
    connection_id: value.connection_id,
    key_source: value.key_source,
    model: value.model,
    voice: "marin",
    input_mode: "push_to_talk",
    language: null,
    notify_on_completion: false,
  };
}

test("Chinese voice pricing localizes every composed fragment and retains exact rates", (t) => {
  t.after(() => setAppTranslationLanguage("en"));
  const components = [
    { metric: "input_tokens", credits_per_unit: "0.000000000001", sync_status: "synced" },
    { metric: "cache_read_tokens", credits_per_unit: "0.000000000002", sync_status: "synced" },
    { metric: "output_tokens", credits_per_unit: "0.000000000003", sync_status: "synced" },
  ] as const;
  for (const language of ["zh-CN", "zh-TW"] as const) {
    setAppTranslationLanguage(language);
    const own = voiceTariff(option({
      key_source: "own", pricing: null,
      reported_token_pricing: { ...components[0], components: [...components.slice(1)] },
    }));
    const platform = voiceTariff(option({
      voice: { ...option().voice, protocol: "xai_realtime" },
      pricing: {
        metric: "voice_seconds", credits_per_unit: "0.02", sync_status: "synced",
        components: [{ metric: "requests", credits_per_unit: "0.013", sync_status: "synced" }, ...components],
      },
    }));
    for (const text of [own, platform]) {
      assert.doesNotMatch(text, /credits per|plus |per start|input tokens|output tokens|cache read tokens/);
      for (const amount of ["0.000001", "0.000002", "0.000003"]) assert.ok(text.includes(amount));
      assert.match(text, /100 万词元|100 萬詞元/);
      assert.match(text, language === "zh-CN" ? /输入词元/ : /輸入詞元/);
    }
    assert.match(own, /NyxID/);
    assert.ok(platform.includes("0.02"));
    assert.ok(platform.includes("0.013"));
    assert.match(platform, language === "zh-CN" ? /次启动/ : /次啟動/);
  }
});

test("first-use voice selection matches web: platform default, any default, then first available", () => {
  const disabled = option({ model: "disabled", available: false });
  const first = option({ model: "first", default_model: false });
  const preferred = option({ model: "default" });
  const ownDefault = option({ key_source: "own", connection_id: connectionId });
  assert.equal(
    chooseVoiceOption([disabled, first, ownDefault, preferred], null),
    preferred,
  );
  assert.equal(chooseVoiceOption([disabled, first, ownDefault]), ownDefault);
  assert.equal(chooseVoiceOption([disabled, first]), first);
  assert.equal(chooseVoiceOption([disabled]), undefined);
  assert.equal(chooseVoiceOption([]), undefined);
  assert.notEqual(voiceOptionKey(first), voiceOptionKey(preferred));
  assert.equal(voiceOptionKey(first), voiceOptionKey(preferences(first)));
});

test("saved voice selection matches every source field instead of choosing an available default", () => {
  const savedSource = option({
    key_source: "own",
    connection_id: connectionId,
    default_model: false,
  });
  const mismatches: Partial<VoiceOption>[] = [
    { service_id: "33333333-3333-4333-8333-333333333333" },
    { connection_id: "44444444-4444-4444-8444-444444444444" },
    { key_source: "platform" },
    { model: "different-model" },
  ];
  const alternatives = mismatches.map((patch) => ({
    ...savedSource,
    ...patch,
  }));
  const saved = preferences(savedSource);
  assert.equal(
    chooseVoiceOption([option(), ...alternatives, savedSource], saved),
    savedSource,
  );
  assert.equal(
    chooseVoiceOption([option(), ...alternatives], saved),
    undefined,
  );
});

test("an unavailable saved voice source remains selected and never falls back", () => {
  const unavailable = option({ model: "saved-model", available: false });
  assert.equal(
    chooseVoiceOption([option(), unavailable], preferences(unavailable)),
    unavailable,
  );
  assert.equal(chooseVoiceOption([], preferences(unavailable)), undefined);
});

test("first-use preferences follow the iPad hands-free default and selected source", () => {
  const selected = option({
    connection_id: connectionId,
    key_source: "own",
    model: "selected-model",
  });
  assert.deepEqual(resolveVoicePreferences(selected, null), {
    service_id: selected.service_id,
    connection_id: connectionId,
    key_source: "own",
    model: "selected-model",
    voice: "marin",
    input_mode: "automatic",
    language: null,
    notify_on_completion: false,
  });
});

test("next-call choices preserve saved PTT, missing voices, language and notices without mutating them", () => {
  const selected = option();
  const saved = {
    ...preferences(selected),
    voice: "retired",
    language: "zh-CN",
    notify_on_completion: true,
  };
  const before = { ...saved };
  assert.deepEqual(resolveVoicePreferences(selected, saved), saved);
  assert.deepEqual(
    resolveVoicePreferences(selected, saved, {
      input_mode: "automatic",
      voice: "marin",
    }),
    { ...saved, input_mode: "automatic", voice: "marin" },
  );
  assert.deepEqual(saved, before);
});

test("Grok preferences require hold to talk even when saved or next-call choice is automatic", () => {
  const selected = option();
  const grok = option({
    voice: { ...selected.voice, protocol: "xai_realtime" },
  });
  assert.equal(resolveVoicePreferences(grok).input_mode, "push_to_talk");
  assert.equal(
    resolveVoicePreferences(
      grok,
      { ...preferences(grok), input_mode: "automatic" },
      { input_mode: "automatic" },
    ).input_mode,
    "push_to_talk",
  );
});

test("platform tariffs retain exact decimal rates and only list synced applicable components", () => {
  const text = voiceTariff(
    option({
      pricing: {
        metric: "voice_seconds",
        credits_per_unit: "0.000000000001",
        sync_status: "synced",
        components: [
          {
            metric: "requests",
            credits_per_unit: "0.000000000013",
            sync_status: "synced",
          },
          {
            metric: "tokens",
            credits_per_unit: "0.123456789123",
            sync_status: "synced",
          },
          {
            metric: "voice_seconds",
            credits_per_unit: "99",
            sync_status: "pending",
          },
        ],
      },
    }),
  );
  assert.match(text, /0\.000000000001 credits per second/);
  assert.match(text, /0\.000000000013 per start/);
  assert.doesNotMatch(text, /0\.123456789123|99/);
  assert.doesNotMatch(text, /e-1[0-9]/);
});

test("xAI tariffs include reported token prices even when the duration metric list omits them", () => {
  const source = option();
  const text = voiceTariff(
    option({
      voice: {
        ...source.voice,
        protocol: "xai_realtime",
        usage_source: "server_measured",
      },
      pricing: {
        metric: "voice_seconds",
        credits_per_unit: "0.02",
        sync_status: "synced",
        components: [
          {
            metric: "input_tokens",
            credits_per_unit: "0.000000000021",
            sync_status: "synced",
          },
          {
            metric: "output_tokens",
            credits_per_unit: "0.000000000089",
            sync_status: "synced",
          },
          {
            metric: "cache_read_tokens",
            credits_per_unit: "0.9",
            sync_status: "failed",
          },
        ],
      },
    }),
  );
  assert.match(text, /input tokens: 0\.000021 credits \/ 1M tokens/);
  assert.match(text, /output tokens: 0\.000089 credits \/ 1M tokens/);
  assert.doesNotMatch(text, /0\.9|cache read/);
});

test("declared OpenAI billing metrics show only their synced prices", () => {
  const source = option();
  const text = voiceTariff(
    option({
      voice: {
        ...source.voice,
        billing_metrics: ["voice_seconds", "input_tokens"],
      },
      pricing: {
        metric: "voice_seconds",
        credits_per_unit: "0.02",
        sync_status: "synced",
        components: [
          {
            metric: "input_tokens",
            credits_per_unit: "0.001",
            sync_status: "synced",
          },
          {
            metric: "output_tokens",
            credits_per_unit: "0.009",
            sync_status: "synced",
          },
        ],
      },
    }),
  );
  assert.match(text, /input tokens: 1,000 credits \/ 1M tokens/);
  assert.doesNotMatch(text, /0\.009|output tokens/);
});

test("own-key tariffs disclose provider charges and distinguish no duration from no voice charge", () => {
  const own = option({ key_source: "own", connection_id: connectionId });
  assert.match(voiceTariff(own), /No NyxID voice charge/);
  assert.match(voiceTariff(own), /provider’s charges still apply/);
  const text = voiceTariff({
    ...own,
    reported_token_pricing: {
      metric: "input_tokens",
      credits_per_unit: "0.000000000001",
      sync_status: "synced",
      components: [
        {
          metric: "output_tokens",
          credits_per_unit: "0.000000000002",
          sync_status: "synced",
        },
        { metric: "requests", credits_per_unit: "7", sync_status: "synced" },
        { metric: "tokens", credits_per_unit: "9", sync_status: "pending" },
      ],
    },
  });
  assert.match(text, /No NyxID duration charge/);
  assert.match(text, /input tokens: 0\.000001 credits \/ 1M tokens/);
  assert.match(text, /output tokens: 0\.000002 credits \/ 1M tokens/);
  assert.doesNotMatch(text, /7 credits|9 credits|requests/);
});

test("missing or unsynced platform duration prices never appear free", () => {
  assert.equal(voiceTariff(option()), "Voice tariff unavailable.");
  assert.equal(
    voiceTariff(
      option({
        pricing: {
          metric: "voice_seconds",
          credits_per_unit: "0.02",
          sync_status: "pending",
          components: [],
        },
      }),
    ),
    "Voice tariff unavailable.",
  );
});

const idleComposer = {
  enabled: true,
  running: false,
  text: "",
  attachmentCount: 0,
  uploadBlocked: false,
  canCompose: true,
  canSend: false,
};

for (const conversationId of [undefined, "saved-specialist-thread"]) {
  test(`empty ${conversationId ? "persisted" : "new"} composer offers enabled voice`, () => {
    const control = composerTrailingControl({ ...idleComposer, conversationId });
    assert.equal(control.kind, "voice");
    assert.equal(control.disabled, false);
  });
}

test("whitespace stays empty; typed text and attachments choose Send", () => {
  assert.equal(
    composerTrailingControl({ ...idleComposer, text: "  \n\t" }).kind,
    "voice",
  );
  for (const draft of [{ text: "你好" }, { attachmentCount: 1 }]) {
    assert.deepEqual(
      composerTrailingControl({ ...idleComposer, ...draft, canSend: true }),
      { kind: "send", disabled: false },
    );
  }
});

test("active and settling replies keep Stop even with text or voice disabled", () => {
  for (const enabled of [true, false]) {
    assert.deepEqual(
      composerTrailingControl({
        ...idleComposer,
        enabled,
        conversationId: "thread",
        running: true,
        text: "guidance",
        canCompose: false,
        stopDisabled: false,
      }),
      { kind: "stop", disabled: false },
    );
  }
  assert.deepEqual(
    composerTrailingControl({ ...idleComposer, running: true, canCompose: false }),
    { kind: "send", disabled: true },
    "before adoption there is no thread to stop and voice cannot start",
  );
});

test("Stop protection and pending Stop remain disabled", () => {
  assert.deepEqual(
    composerTrailingControl({
      ...idleComposer,
      conversationId: "thread",
      running: true,
      stopDisabled: true,
    }),
    { kind: "stop", disabled: true },
  );
});

for (const [reason, patch] of [
  ["feature unavailable", { enabled: false }],
  ["recording", { recording: true }],
  ["upload or connection blocked", { uploadBlocked: true }],
  ["channel thread", { channel: { platform: "telegram" } }],
  ["destroyed agent", { destroyed: true }],
  ["voice already open", { voiceOpen: true }],
] as const) {
  test(`${reason} cannot open voice from an empty composer`, () => {
    assert.deepEqual(
      composerTrailingControl({ ...idleComposer, ...patch }),
      { kind: "send", disabled: true },
    );
  });
}

test("disabled composition and voice startup keep the voice control disabled", () => {
  assert.deepEqual(
    composerTrailingControl({ ...idleComposer, canCompose: false }),
    { kind: "voice", disabled: true, busy: undefined },
  );
  assert.deepEqual(
    composerTrailingControl({ ...idleComposer, openingVoice: true }),
    { kind: "voice", disabled: true, busy: true },
  );
});

test("voice timer floors seconds, clamps future starts and freezes at the server close time", () => {
  const start = "2026-10-16T04:00:00Z";
  const now = Date.parse(start);
  assert.equal(voiceElapsed(undefined, null, now), "0:00");
  assert.equal(voiceElapsed(start, null, now - 1000), "0:00");
  assert.equal(voiceElapsed(start, null, now + 1999), "0:01");
  assert.equal(voiceElapsed(start, null, now + 61_000), "1:01");
  assert.equal(
    voiceElapsed(start, "2026-10-16T04:01:05Z", now + 999_000),
    "1:05",
  );
  assert.equal(voiceElapsed(start, null, now + 1800_000), "30:00");
});
