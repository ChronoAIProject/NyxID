//! Snapshot and write fences for the rows selecting a credential and destination.
//! Refreshable OAuth material is deliberately excluded; replacement epochs are not.
use super::*;

type RowSet = (&'static str, Document, Vec<Document>);
pub(crate) struct Snapshot(Vec<RowSet>);

// Each dependency level uses one cursor outside transactions. Keep empty
// slots and the original selectors in the digest. A tagged stream avoids
// packing the entire authority set into a single size-limited BSON document.
async fn read_group<const N: usize>(
    db: &Database,
    specs: [(&'static str, Document); N],
) -> AppResult<[RowSet; N]> {
    let mut sets = specs.map(|(name, filter)| (name, filter, Vec::new()));
    let mut pipeline = Vec::new();
    for (index, (collection, filter, _)) in sets.iter().enumerate() {
        if filter
            .get_document("_id")
            .ok()
            .and_then(|id| id.get_array("$in").ok())
            .is_some_and(Vec::is_empty)
        {
            continue;
        }
        let mut branch = vec![
            doc! {"$match":filter},
            doc! {"$project":projection(collection)},
        ];
        if *collection == "org_memberships" {
            // The caller rejects overflow, so no partial set enters the digest.
            branch.push(doc! {"$limit":257});
        }
        branch.push(doc! {"$replaceWith":{"slot":index as i32,"row":"$$ROOT"}});
        if index == 0 {
            pipeline.extend(branch);
        } else {
            pipeline.push(doc! {"$unionWith":{"coll":*collection,"pipeline":branch}});
        }
    }
    // MongoDB does not guarantee union order. Match the transaction's
    // per-selector _id order even for sets spread across cursor batches.
    pipeline.push(doc! {"$sort":{"slot":1,"row._id":1}});
    let mut cursor = db
        .collection::<Document>(sets[0].0)
        .aggregate(pipeline)
        .await?;
    while let Some(mut entry) = cursor.try_next().await? {
        let slot = entry.get_i32("slot").map_err(encoding)? as usize;
        let Some(bson::Bson::Document(row)) = entry.remove("row") else {
            return Err(refused());
        };
        sets.get_mut(slot).ok_or_else(refused)?.2.push(row);
    }
    Ok(sets)
}

pub(super) fn key_digest(key: &crate::models::api_key::ApiKey) -> String {
    let mut value = serde_json::to_value(key).expect("key serialization");
    for field in [
        "key_hash",
        "key_prefix",
        "last_used_at",
        // Authentication itself advances this CAS version; compare authority fields.
        "state_version",
        "created_at",
        "updated_at",
        "name",
        "description",
    ] {
        value.as_object_mut().expect("key object").remove(field);
    }
    super::super::mcp_service::canonical_sha256(value)
}

fn projection(collection: &str) -> Document {
    if collection == "api_key_credentials" {
        return doc! {"_id":1,"api_key_id":1,"user_id":1,"is_active":1,"revoked_at":1,
        "expires_at":1,"machine_external_fence":1};
    }
    if collection == "users" {
        return doc! {"_id":1,"is_active":1,"user_type":1};
    }
    if collection == "user_api_keys" {
        return doc! {"_id":1,"user_id":1,"credential_epoch":1,"deleted_at":1,"provider_config_id":1};
    }
    if collection == "notification_channels" {
        return doc! {"_id":1,"user_id":1,"approval_required":1};
    }
    let mut projection = doc! {"last_used_at":0,"updated_at":0,"created_at":0,"execution_dispatch_fence":0,
    "execution_task_fence":0,"mutation_fence":0,"reference_fence":0};
    // Source checks write this lock counter in the same transaction. It is
    // not authority drift; the actual policy fields and row fences remain.
    projection.insert("execution_source_fence", 0);
    if collection == "org_memberships" {
        // Live collaboration admission writes this lock counter in the same
        // transaction. It is not a membership/role revision; those authority
        // fields remain compared and the row remains transactionally fenced.
        projection.insert("collaboration_fence", 0);
    }
    // Keep the required shape for typed normalization of legacy defaults. The
    // snapshot stays private and never implements Debug or leaves the process.
    if collection == "api_keys" {
        projection.remove("created_at");
        // validate_api_key records usage through the mutation helper, which also
        // increments state_version. Actual authorization fields remain fenced.
        projection.insert("state_version", 0);
    }
    projection
}

fn require_live_credential(rows: &[Document]) -> AppResult<()> {
    let row = rows
        .first()
        .filter(|_| rows.len() == 1)
        .ok_or_else(refused)?;
    let unexpired = match row.get("expires_at") {
        None | Some(bson::Bson::Null) => true,
        Some(bson::Bson::DateTime(end)) => end.to_chrono() > Utc::now(),
        _ => false,
    };
    if row.get_bool("is_active").ok() != Some(true)
        || !matches!(row.get("revoked_at"), None | Some(bson::Bson::Null))
        || !unexpired
    {
        return Err(refused());
    }
    Ok(())
}

impl Snapshot {
    pub(super) fn require_key(&self, expected: &str) -> AppResult<()> {
        let row = self
            .0
            .iter()
            .find(|(name, _, _)| *name == "api_keys")
            .and_then(|(_, _, rows)| rows.first())
            .ok_or_else(refused)?;
        let key = bson::from_document(row.clone()).map_err(encoding)?;
        if key_digest(&key) != expected {
            return Err(refused());
        }
        Ok(())
    }
    pub(crate) async fn load(
        db: &Database,
        connection: &str,
        key: &str,
        credential: Option<&str>,
    ) -> AppResult<Self> {
        let [bindings, services] = Box::pin(read_group(
            db,
            [
                (
                    "agent_service_bindings",
                    doc! {"api_key_id":key,"user_service_id":connection},
                ),
                ("user_services", doc! {"_id":connection}),
            ],
        ))
        .await?;
        let service = services.2.first().ok_or_else(refused)?;
        let endpoint = service.get_str("endpoint_id").map_err(|_| refused())?;
        let catalog = service.get_str("catalog_service_id").ok();
        let mut credentials = Vec::new();
        if let Ok(id) = service.get_str("api_key_id") {
            credentials.push(id.to_owned());
        }
        for binding in &bindings.2 {
            if let Ok(id) = binding.get_str("user_api_key_id") {
                credentials.push(id.to_owned());
            }
        }
        let specs = [
            ("api_keys", doc! {"_id":key}),
            ("user_endpoints", doc! {"_id":endpoint}),
            (
                "downstream_services",
                doc! {"_id":{"$in":catalog.into_iter().collect::<Vec<_>>()}},
            ),
            ("user_api_keys", doc! {"_id":{"$in":credentials}}),
        ];
        let mut rows = Vec::from(Box::pin(read_group(db, specs)).await?);
        let key_row = rows
            .iter()
            .find(|(name, _, _)| *name == "api_keys")
            .and_then(|(_, _, rows)| rows.first())
            .ok_or_else(refused)?;
        if !crate::services::key_service::client_keys::allowed(db, key_row, None).await? {
            return Err(refused());
        }
        let actor = key_row
            .get_str("user_id")
            .map_err(|_| refused())?
            .to_owned();
        if let Some(credential) = credential {
            let filter = doc! {"_id":credential,"api_key_id":key,"user_id":&actor};
            let current = db
                .collection::<Document>("api_key_credentials")
                .find(filter.clone())
                .projection(projection("api_key_credentials"))
                .await?
                .try_collect::<Vec<_>>()
                .await?;
            require_live_credential(&current)?;
            rows.push(("api_key_credentials", filter, current));
        }
        let owner = service.get_str("user_id").map_err(|_| refused())?;
        let policies = [
            ("org_memberships", doc! {"member_user_id":&actor}),
            ("users", doc! {"_id":{"$in":[&actor,owner]}}),
            (
                "service_approval_configs",
                doc! {"user_id":{"$in":[&actor,owner]},"service_id":{"$in":[connection,catalog.unwrap_or(connection)]}},
            ),
            (
                "notification_channels",
                doc! {"user_id":{"$in":[&actor,owner]}},
            ),
        ];
        let policies = Box::pin(read_group(db, policies)).await?;
        if policies[0].2.len() > 256 {
            return Err(refused());
        }
        rows.extend(policies);
        rows.push(services);
        rows.push(bindings);
        Ok(Self(rows))
    }

    /// Indexed lookups for the bounded Machine response fence. Reuse the same
    /// projection and row-set comparison as admission; OAuth refresh stays inert.
    pub(super) fn delivery_lookups(&self) -> Vec<Document> {
        self.0.iter().enumerate().map(|(i,(collection,filter,_))| doc!{"$lookup":{"from":*collection,"pipeline":[{"$match":filter.clone()},{"$project":projection(collection)},{"$sort":{"_id":1}},{"$limit":2049}],"as":format!("authority_{i}")}}).collect()
    }
    pub(super) fn validate_delivery(&self, row: &Document) -> AppResult<()> {
        for (i, (_, _, expected)) in self.0.iter().enumerate() {
            let values = row
                .get_array(format!("authority_{i}"))
                .map_err(|_| refused())?;
            let actual = values
                .iter()
                .map(|v| v.as_document().cloned().ok_or_else(refused))
                .collect::<AppResult<Vec<_>>>()?;
            if actual != *expected {
                return Err(refused());
            }
        }
        Ok(())
    }
    pub(super) fn memberships(
        &self,
    ) -> AppResult<Vec<(String, crate::models::org_membership::OrgRole)>> {
        self.0
            .iter()
            .find(|(name, _, _)| *name == "org_memberships")
            .map(|(_, _, rows)| {
                rows.iter()
                    .filter(|r| matches!(r.get("revoked_at"), None | Some(bson::Bson::Null)))
                    .map(|r| {
                        let member: crate::models::org_membership::OrgMembership =
                            bson::from_document(r.clone()).map_err(encoding)?;
                        Ok((member.org_user_id, member.role))
                    })
                    .collect()
            })
            .unwrap_or_else(|| Ok(Vec::new()))
    }

    pub(crate) async fn fence(&self, db: &Database, session: &mut ClientSession) -> AppResult<()> {
        for (collection, filter, expected) in &self.0 {
            let mut cursor = db
                .collection::<Document>(collection)
                .find(filter.clone())
                .projection(projection(collection))
                .sort(doc! {"_id":1})
                .session(&mut *session)
                .await?;
            let rows = crate::db::read_documents(&mut cursor, session).await?;
            if *collection == "api_key_credentials" {
                require_live_credential(&rows)?;
            }
            if *collection == "api_keys"
                && !crate::services::key_service::client_keys::allowed(
                    db,
                    rows.first().ok_or_else(refused)?,
                    Some(&mut *session),
                )
                .await?
            {
                return Err(refused());
            }
            if &rows != expected {
                return Err(refused());
            }
            if db
                .collection::<Document>(collection)
                .update_many(
                    filter.clone(),
                    doc! {"$inc":{"execution_dispatch_fence":1_i64}},
                )
                .session(&mut *session)
                .await?
                .matched_count
                != expected.len() as u64
            {
                return Err(refused());
            }
        }
        Ok(())
    }

    pub(crate) fn digest(&self) -> String {
        super::super::mcp_service::canonical_sha256(
            serde_json::to_value(&self.0).expect("snapshot encoding"),
        )
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
