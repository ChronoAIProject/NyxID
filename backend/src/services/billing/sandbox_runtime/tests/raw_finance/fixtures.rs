use super::*;
use crate::{
    models::security_capability_activation,
    services::{
        billing::{sandbox_usage::Config, usage_comparison::coverage},
        security_readiness_service::{ready_test_replica, stop_test_replica},
    },
};

pub(in crate::services::billing::sandbox_runtime::tests) async fn setup_authority(
    f: &Fixture,
) -> (sandbox_usage::Producer, BillingService) {
    ready_test_replica(&f.db).await;
    crate::services::billing::sandbox_runtime::tests::select_payer(f).await;
    stop_test_replica(&f.db).await;
    let mut config = (*f.billing.config).clone();
    config.jwt_issuer = ISSUER.into();
    config.sandbox_usage = Config::test_ingest(NAMESPACE);
    config.sandbox_usage.debit = true;
    let actor = f.producer.id();
    let jti = &f.producer.token_jti;
    let scope = sandbox_usage::WRITE_SCOPE;
    f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME)
        .update_one(doc! {"_id":actor}, doc! {"$set":{"allowed_scopes":scope}})
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
        .update_one(doc! {"jti":jti}, doc! {"$set":{"scope":scope}})
        .await
        .unwrap();
    let producer = sandbox_usage::authorize(&f.db, &config, actor, scope, jti, scope)
        .await
        .unwrap();
    let billing = BillingService::new_with_lago(f.db.clone(), Arc::new(config), f.provider.clone());
    (producer, billing)
}

pub(in crate::services::billing::sandbox_runtime::tests) async fn isolate_wallet_readback(
    db: &Database,
) {
    // The fleet fixture activates comparison too. Leave it inactive in this case
    // so the wallet outage cannot also fail the diagnostic provider read.
    let removed = db
        .collection::<Document>(security_capability_activation::COLLECTION_NAME)
        .delete_one(doc! {"capability":coverage::READINESS})
        .await
        .unwrap();
    assert_eq!(removed.deleted_count, 1);
}
