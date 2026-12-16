use super::*;
use crate::{
    models::billing_tax_profile::COLLECTION_NAME as TAX_PROFILES, services::billing::taxes,
};

pub(super) async fn check_tax_proof(f: &Fixture, stream: &Stream, event: &Value) {
    let owner = doc! {"owner_id":&f.owner};
    set_fields(
        f,
        TAX_PROFILES,
        owner.clone(),
        doc! {"fetched_at":bson::DateTime::from_millis(0)},
    )
    .await;
    f.provider.tax_available.store(false, Ordering::SeqCst);
    check_hold(f, stream, event, Reason::ProviderUnproven).await;
    let profile =
        f.db.collection::<Document>(TAX_PROFILES)
            .find_one(owner)
            .await
            .unwrap()
            .unwrap();
    assert!(profile.get_datetime("refresh_failed_at").is_ok());
    f.provider.tax_available.store(true, Ordering::SeqCst);
    taxes::seed_test_profiles(&f.db).await;
}

pub(super) async fn check_pinned_proof(
    f: &Fixture,
    stream: &Stream,
    correction: &Value,
    application_id: &str,
) {
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let epoch_key = doc! {"policy_epoch":SECOND_EPOCH};
    let epoch = epochs
        .find_one_and_delete(epoch_key.clone())
        .await
        .unwrap()
        .unwrap();
    check_hold(f, stream, correction, Reason::PolicyUnproven).await;
    epochs.insert_one(&epoch).await.unwrap();
    let future = (bson::DateTime::now().timestamp_millis() / 1_000 + 86_400) * 1_000;
    set_fields(
        f,
        POLICY_EPOCHS,
        epoch_key.clone(),
        doc! {"effective_at_ms":future},
    )
    .await;
    check_hold(f, stream, correction, Reason::PolicyUnproven).await;
    set_fields(
        f,
        POLICY_EPOCHS,
        epoch_key,
        doc! {"effective_at_ms":epoch.get_i64("effective_at_ms").unwrap()},
    )
    .await;

    let key = doc! {"_id":application_id};
    let application =
        f.db.collection::<Application>(APPLICATIONS)
            .find_one(key.clone())
            .await
            .unwrap()
            .unwrap();
    let target = application.target.unwrap();
    let card_version = application.cumulative[0].price.rate_card_version;
    for (invalid, restored) in [
        (
            doc! {"target.provider_wallet_id":"different-previous-wallet"},
            doc! {"target.provider_wallet_id":target.provider_wallet_id},
        ),
        (
            doc! {"cumulative.0.price.rate_card_version":card_version + 1},
            doc! {"cumulative.0.price.rate_card_version":card_version},
        ),
    ] {
        set_fields(f, APPLICATIONS, key.clone(), invalid).await;
        check_hold(f, stream, correction, Reason::LineageInvalid).await;
        set_fields(f, APPLICATIONS, key.clone(), restored).await;
    }
}
