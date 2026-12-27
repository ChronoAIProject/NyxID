use crate::errors::AppResult;
use crate::models::downstream_service::{
    COLLECTION_NAME, DownstreamService, InferenceWireProtocol, ServiceCapabilities,
    ServiceInference, VoiceChoice, VoiceInference,
};
use crate::models::service_billing::{BillingMetric, LanePricing, PricingSyncStatus};
use mongodb::bson::{self, doc};
use serde::Serialize;
use utoipa::ToSchema;

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct InferenceView {
    pub wire_protocol: InferenceWireProtocol,
    pub accepts_own_keys: bool,
    pub model_list: bool,
    pub binding: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub status_slug: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    #[schema(required = false)]
    pub realtime: bool,
    #[schema(required)]
    pub voice: Option<VoiceInference>,
}

#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct LanePricingView {
    pub metric: BillingMetric,
    pub credits_per_unit: String,
    pub sync_status: PricingSyncStatus,
    pub components: Vec<LaneComponentView>,
    pub operations: Vec<OperationPricingView>,
}
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct LaneComponentView {
    pub metric: BillingMetric,
    pub credits_per_unit: String,
    pub sync_status: PricingSyncStatus,
}
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct OperationPricingView {
    pub operation: String,
    pub label: String,
    pub credits_per_unit: String,
    pub sync_status: PricingSyncStatus,
}
impl From<&LanePricing> for LanePricingView {
    fn from(price: &LanePricing) -> Self {
        Self {
            metric: price.metric,
            credits_per_unit: price.credits_per_unit.clone(),
            sync_status: price.sync_status,
            operations: price
                .operations
                .iter()
                .map(|o| OperationPricingView {
                    operation: o.operation.clone(),
                    label: crate::services::channel_billing_service::operation_label(&o.operation),
                    credits_per_unit: o.credits_per_unit.clone(),
                    sync_status: o.sync_status,
                })
                .collect(),
            components: price
                .components
                .iter()
                .map(|component| LaneComponentView {
                    metric: component.metric,
                    credits_per_unit: component.credits_per_unit.clone(),
                    sync_status: component.sync_status,
                })
                .collect(),
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, ToSchema)]
pub struct PlatformKeyView {
    pub available: bool,
    #[schema(required)]
    pub pricing: Option<LanePricingView>,
}

pub fn view(
    service: &DownstreamService,
    provider_slug: Option<&str>,
    available: bool,
) -> Option<InferenceView> {
    service.inference.as_ref().map(|inference| InferenceView {
        wire_protocol: inference.wire_protocol,
        accepts_own_keys: inference.accepts_own_keys,
        model_list: inference.model_list,
        realtime: inference.realtime || inference.voice.is_some(),
        voice: inference.voice.clone(),
        binding: if available { "platform" } else { "user" }.to_string(),
        status_slug: (!available).then(|| provider_slug.unwrap_or(&service.slug).to_string()),
    })
}

pub fn default_inference(slug: &str) -> Option<ServiceInference> {
    use InferenceWireProtocol::*;
    let (wire_protocol, realtime, accepts_own_keys) = match slug {
        "llm-openai" => (OpenaiResponses, true, true),
        "llm-openai-codex" => (OpenaiResponses, false, true),
        "llm-anthropic" => (AnthropicMessages, false, true),
        "llm-xai" => (OpenaiCompletions, true, true),
        "llm-deepseek" | "llm-mistral" | "llm-openrouter" => (OpenaiCompletions, false, true),
        "chrono-llm" | "chrono-llm-public" => (OpenaiCompletions, false, false),
        _ => return None,
    };
    Some(ServiceInference {
        wire_protocol,
        accepts_own_keys,
        model_list: slug != "llm-openai-codex",
        realtime,
        voice: super::inference_voice::default_voice(slug),
    })
}

/// Frozen original seed, including its labels and order. Only that exact list
/// receives appended choices automatically; an edited catalog remains the
/// admin's choice.
fn legacy_openai_voice_choices() -> Vec<VoiceChoice> {
    [
        "marin", "alloy", "ash", "aube", "ballad", "beacon", "bossa", "brise", "cedar", "cinder",
        "coral", "delta", "echo", "flitz", "gleam", "harema", "juni", "meridian", "nira", "noeul",
        "nuri", "quartz", "ripple", "sage", "shimmer", "shitan", "sillage", "stone", "tempo",
        "verse", "vesper", "willow",
    ]
    .into_iter()
    .map(|id| VoiceChoice {
        id: id.into(),
        label: format!("{}{}", id[..1].to_uppercase(), &id[1..]),
    })
    .collect()
}

pub async fn backfill(db: &mongodb::Database) -> AppResult<()> {
    for slug in [
        "llm-openai",
        "llm-openai-codex",
        "llm-anthropic",
        "llm-deepseek",
        "llm-mistral",
        "llm-openrouter",
        "llm-xai",
        "chrono-llm",
        "chrono-llm-public",
    ] {
        let defaults = default_inference(slug).expect("known inference service");
        let services = db.collection::<DownstreamService>(COLLECTION_NAME);
        services.update_many(
            doc! { "slug": slug, "inference": bson::Bson::Null, "inference_admin_modified": { "$ne": true } },
            doc! { "$set": { "inference": bson::to_bson(&defaults).expect("inference serialization") } },
        ).await?;
        if !defaults.accepts_own_keys {
            services
                .update_many(
                    doc! {
                        "slug": slug,
                        "inference": { "$type": "object" },
                        // The field is new, so its absence is never an admin
                        // choice; explicit values and cleared blocks stay.
                        "inference.accepts_own_keys": { "$exists": false },
                    },
                    doc! { "$set": { "inference.accepts_own_keys": false } },
                )
                .await?;
        }
        if let Some(voice) = defaults.voice {
            if slug == "llm-openai" {
                // Additive only: append the seed's new choices to the exact
                // historical array (labels/order included), so a concurrent
                // admin edit invalidates the predicate and no stored choice is
                // ever removed or reordered. Sibling metadata is untouched.
                let legacy = legacy_openai_voice_choices();
                let appended: Vec<_> = voice
                    .voices
                    .iter()
                    .filter(|choice| !legacy.iter().any(|old| old.id == choice.id))
                    .collect();
                if !appended.is_empty() {
                    db.collection::<DownstreamService>(COLLECTION_NAME)
                        .update_many(
                            doc! {
                                "slug": slug,
                                "inference.voice.protocol": "openai_live",
                                "inference_admin_modified": { "$ne": true },
                                "inference.voice.voices": bson::to_bson(&legacy)
                                    .expect("legacy voice choices serialization"),
                            },
                            doc! { "$push": { "inference.voice.voices": {
                                "$each": bson::to_bson(&appended)
                                    .expect("voice choices serialization"),
                            } } },
                        )
                        .await?;
                }
            }
            // Do not replace an existing inference block or resurrect an admin clear.
            db.collection::<DownstreamService>(COLLECTION_NAME).update_many(
                doc! { "slug": slug, "inference": { "$type": "object" }, "inference.voice": bson::Bson::Null, "inference_admin_modified": { "$ne": true } },
                doc! { "$set": { "inference.voice": bson::to_bson(&voice).expect("voice serialization") } },
            ).await?;
            // This new required conversation field had no previous admin choice.
            // Fill only absent fields, including older customized catalogs; keep
            // explicit null (dictation-only) and explicit model choices intact.
            if let Some(model) = &voice.delegation_model {
                db.collection::<DownstreamService>(COLLECTION_NAME)
                    .update_many(
                        doc! {"slug":slug,"inference.voice.protocol":"openai_live",
                        "inference.voice.delegation_model":{"$exists":false}},
                        doc! {"$set":{"inference.voice.delegation_model":model}},
                    )
                    .await?;
                db.collection::<DownstreamService>(COLLECTION_NAME).update_many(
                    doc! {"slug":slug,"inference.voice.protocol":"openai_live",
                        "inference_admin_modified":{"$ne":true}},
                    doc! {"$set":{"inference.voice.billing_metrics":bson::to_bson(&voice.billing_metrics).expect("voice metrics serialization")}},
                ).await?;
            }
        }
    }
    Ok(())
}

/// Response-only projection: the derived voice flag is never persisted or accepted on writes.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct ServiceCapabilitiesView {
    #[serde(flatten)]
    pub transport: ServiceCapabilities,
    pub supports_realtime_voice: bool,
}

pub fn capabilities(service: &DownstreamService) -> Option<ServiceCapabilitiesView> {
    let voice = service.inference.as_ref().and_then(|i| i.voice.as_ref());
    (service.capabilities.is_some() || voice.is_some()).then(|| ServiceCapabilitiesView {
        transport: service.capabilities.clone().unwrap_or_default(),
        supports_realtime_voice: voice.is_some(),
    })
}

pub fn normalized(inference: &ServiceInference) -> ServiceInference {
    let mut inference = inference.clone();
    inference.realtime |= inference.voice.is_some();
    inference
}

#[cfg(test)]
mod tests {
    use super::LanePricingView;
    use crate::models::service_billing::{
        BillingMetric, LanePricing, OperationPrice, PricingSyncStatus,
    };

    #[test]
    fn operation_labels_describe_only_channel_operations() {
        let price = |operation: &str| OperationPrice {
            operation: operation.into(),
            credits_per_unit: "1".into(),
            lago_metric_code: format!("op_{operation}"),
            sync_status: PricingSyncStatus::Synced,
            sync_error: None,
        };
        // A non-X service, such as an overlay with its own `get_me`.
        let view = LanePricingView::from(&LanePricing {
            model_prices: Vec::new(),
            metric: BillingMetric::Requests,
            credits_per_unit: "1".into(),
            lago_metric_code: "platform_svc_api-reddit_byok".into(),
            sync_status: PricingSyncStatus::Synced,
            sync_error: None,
            components: vec![],
            operations: ["get_me", "create_tweet", "channel_dm_send"]
                .map(price)
                .to_vec(),
        });
        assert_eq!(
            view.operations
                .iter()
                .map(|operation| operation.label.as_str())
                .collect::<Vec<_>>(),
            ["get_me", "create_tweet", "Channel direct message sent"]
        );
        assert!(
            crate::services::channel_billing_service::declared_operations("api-reddit").is_empty()
        );
    }
}
