use super::*;

/// Reconstruct the prepared artifact independently of the runtime reader.
pub(crate) async fn archive(
    state: &crate::AppState,
    row: &AssistantAgentLearningProposal,
) -> Vec<u8> {
    let publication = row.publication.as_ref().unwrap();
    let bytes = record::body(&state.encryption_keys, row).await.unwrap();
    let draft: GeneratedProposal = serde_json::from_slice(&bytes).unwrap();
    let snapshot: Option<super::publication::InterfaceSnapshot> =
        record::interface(&state.encryption_keys, row, publication)
            .await
            .unwrap()
            .map(|bytes| serde_json::from_slice(&bytes).unwrap());
    super::publication::package_with_snapshot(
        &draft,
        &publication.operation_id,
        &publication.name,
        &publication.version,
        snapshot.as_ref(),
    )
    .unwrap()
}
