//! A delayed binding cannot recreate a card descendant after source erasure.
use super::*;

pub(super) fn operation_bson(operation: &Value) -> Result<bson::Bson, bson::ser::Error> {
    let managed_path = operation["path"]
        .as_str()
        .is_some_and(super::super::lark_base_attachment_read::is_reader_path);
    if managed_path {
        // Bind the exact request without persisting Base or file tokens.
        return bson::to_bson(&json!({
            "kind": "http",
            "method": "GET",
            "path": super::super::lark_base_attachment_read::PATH,
            "request_digest": digest(operation.clone()),
        }));
    }
    bson::to_bson(operation)
}

pub(crate) async fn publish(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
    fields: Document,
) -> AppResult<()> {
    super::super::transaction_service::run_db_only(db,&(db,chat,id,&fields),|tx,&(db,chat,id,fields)| {
        Box::pin(async move {
            let card=db.collection::<Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
                .find_one_and_update(doc! {"_id":id,"user_id":&chat.user_id,"conversation_id":&chat.conversation_id,
                    "api_key_id":&chat.api_key_id},doc! {"$inc":{"binding_fence":1_i64}})
                .session(&mut *tx).await?.ok_or(AppError::AssistantTurnRequired)?;
            super::super::erasure_admission::fence_in_session(db,&chat.user_id,tx).await?;
            for turn in [card.get_str("creation_turn_id").ok(),card.get_str("requested_turn_id").ok(),chat.turn_id.as_deref()]
                .into_iter().flatten() {
                for proof in super::super::channel_meta_service::scopes::assistant_turn_references(db,tx,&chat.user_id,&chat.conversation_id,turn).await? {
                    super::super::channel_meta_service::scopes::fence_reference(db,tx,&proof,true).await?;
                }
            }
            db.collection::<Document>(COLLECTION).update_one(doc! {"_id":id},doc! {"$setOnInsert":fields.clone()})
                .upsert(true).session(tx).await?;
            Ok(())
        })
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_card_exactly_binds_private_parameters_without_persisting_them() {
        let base = "privateBase";
        let file = "privateFile";
        let mut operation = json!({
            "kind": "http",
            "method": "GET",
            "path": format!("/nyxid/managed/bitable/apps/{base}/tables/t/records/r/fields/f/attachment"),
            "query": format!("file_token={file}&page=1"),
            "endpoint_id": "attachment-operation"
        });
        let binding = operation_bson(&operation).unwrap();
        let response = binding.to_string();
        assert!(!response.contains(base));
        assert!(!response.contains(file));
        assert_eq!(operation_bson(&operation).unwrap(), binding);
        operation["query"] = json!(format!("file_token={file}&page=2"));
        assert_ne!(operation_bson(&operation).unwrap(), binding);
    }
}
