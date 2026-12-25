use super::*;
use crate::services::{
    assistant_authority_tests::{fixture, orchestrator_fixture},
    assistant_team_service as team,
};
use std::{io::Write, sync::Mutex};

#[tokio::test]
async fn history_serialization_omits_toggle_fields_for_ordinary_events_when_system_skills_off() {
    use crate::services::{audit_service, feature_flag_service as flags};
    let f = fixture("agent_skill_history_toggle_serialization").await;
    flags::set_platform_override(
        &f.state.db,
        flags::SYSTEM_SKILLS_FLAG_KEY,
        &flags::FlagTarget::User(f.owner.clone()),
        false,
        &f.owner,
    )
    .await
    .unwrap();
    let actor =
        audit_service::AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&f.owner));
    for (event, enabled) in [
        ("assistant_skills_updated", Some(true)),
        ("assistant_skill_preload_updated", Some(false)),
        ("assistant_system_skill_toggled", None),
        ("assistant_system_skill_toggled", Some(false)),
        ("assistant_system_skill_toggled", Some(true)),
    ] {
        audit_service::log_actor_event(
            f.state.db.clone(),
            &actor,
            event,
            Some(serde_json::json!({
                "agent_id":f.chat.agent_id, "skill_id":"skill", "enabled":enabled,
            })),
        )
        .await
        .unwrap();
    }
    let agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    let serialized = serde_json::to_value(history(&f.state.db, &agent).await.unwrap()).unwrap();
    let entries = serialized["items"].as_array().unwrap();
    assert_eq!(entries.len(), 5);
    let mut toggle_values = Vec::new();
    for entry in entries {
        if entry["event_type"] == "assistant_system_skill_toggled" {
            assert_eq!(entry["skill_id"], "skill");
            toggle_values.push(
                entry
                    .get("enabled")
                    .expect("inherit is explicit null")
                    .clone(),
            );
        } else {
            assert!(entry.get("skill_id").is_none());
            assert!(entry.get("enabled").is_none());
        }
    }
    for value in [Value::Null, Value::Bool(false), Value::Bool(true)] {
        assert!(toggle_values.contains(&value));
    }
    f.state.db.drop().await.unwrap();
}

#[test]
fn problem_body_reads_only_the_root_code_and_never_detail() {
    assert_eq!(
        OrnnCode::from_problem_body(
            br#"{"code":"BREAKING_CHANGE_WITHOUT_MAJOR_BUMP","detail":"private skill text"}"#
        ),
        OrnnCode::BreakingChangeWithoutMajorBump
    );
    assert_eq!(
        OrnnCode::from_problem_body(br#"{"error":{"code":"forbidden"},"detail":"private"}"#),
        OrnnCode::Unknown
    );
    assert_eq!(
        OrnnCode::from_problem_body(br#"{"code":"unexpected","detail":"private"}"#),
        OrnnCode::Unknown
    );
    assert_eq!(OrnnCode::from_problem_body(b"not json"), OrnnCode::Unknown);
}

#[test]
fn validation_rules_keep_only_fixed_ids_and_drop_provider_prose() {
    let body = br#"{"data":{"valid":false,"violations":[{"rule":"allowed-root-items","value":"SECRET"},{"rule":"frontmatter.name","message":"PRIVATE"},{"rule":"unknown-rule","detail":"TOKEN"}]},"detail":"DO NOT RETURN"}"#;
    assert_eq!(
        parse_validation_rules(body),
        vec![
            OrnnValidationRule::AllowedRootItems,
            OrnnValidationRule::FrontmatterName,
            OrnnValidationRule::Other
        ]
    );
    assert!(
        !serde_json::to_string(&parse_validation_rules(body))
            .unwrap()
            .contains("SECRET")
    );
    for (path, expected) in [
        (
            "frontmatter.metadata.tool-list.0",
            OrnnValidationRule::FrontmatterToolList,
        ),
        (
            "frontmatter.metadata.runtime-env-var.1",
            OrnnValidationRule::FrontmatterRuntimeEnvVar,
        ),
        (
            "frontmatter.description",
            OrnnValidationRule::FrontmatterDescription,
        ),
        ("frontmatter.PRIVATE_SENTINEL", OrnnValidationRule::Other),
    ] {
        let value =
            serde_json::json!({"errors":[{"code":"frontmatter","path":path,"detail":"SECRET"}]});
        assert_eq!(
            crate::services::assistant_learning_publication::validation_rules(&value),
            vec![expected]
        );
        assert!(
            !serde_json::to_string(
                &crate::services::assistant_learning_publication::validation_rules(&value)
            )
            .unwrap()
            .contains("SENTINEL")
        );
    }
    let problem = br#"{"errors":[{"code":"no-readme-md","path":"README.md","title":"SECRET"}]}"#;
    assert_eq!(
        parse_validation_rules(problem),
        vec![OrnnValidationRule::NoReadmeMd]
    );
}

/// Non-publication readers keep the pre-classification contract exactly:
/// each row is the error the unclassified fetch returned for that case.
#[test]
fn classified_outcomes_keep_native_read_error_contract() {
    type Expect = Box<dyn Fn(&AppError) -> bool>;
    fn forbidden(message: &'static str) -> Expect {
        Box::new(move |error| matches!(error, AppError::Forbidden(m) if m == message))
    }
    fn validation(message: &'static str) -> Expect {
        Box::new(move |error| matches!(error, AppError::ValidationError(m) if m == message))
    }
    const NOT_VISIBLE: &str = "Skill unavailable or not visible through your Ornn access";
    let cases: Vec<(OrnnOutcome, Expect)> = vec![
        (
            OrnnOutcome::LocalRefusal(OrnnLocalRefusal::OperationNotAllowed),
            forbidden("This Ornn operation is not available to agent learning"),
        ),
        (
            OrnnOutcome::LocalRefusal(OrnnLocalRefusal::InvalidPath),
            validation("Invalid skill path"),
        ),
        (
            OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ServiceUnavailable),
            forbidden("Ornn is unavailable; connect your Ornn access and retry"),
        ),
        (
            OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ScopeForbidden("scope detail".into())),
            Box::new(|e| matches!(e, AppError::ApiKeyScopeForbidden(m) if m == "scope detail")),
        ),
        (
            OrnnOutcome::LocalError(AppError::NotFound("Conversation not found".into())),
            Box::new(|e| matches!(e, AppError::NotFound(m) if m == "Conversation not found")),
        ),
        (
            OrnnOutcome::ProxyError,
            forbidden("Skill unavailable through your Ornn access; check the connection and retry"),
        ),
        (
            OrnnOutcome::Response {
                status: 404,
                code: OrnnCode::SkillNotFound,
                rules: vec![],
            },
            forbidden(NOT_VISIBLE),
        ),
        (
            OrnnOutcome::Response {
                status: 403,
                code: OrnnCode::Forbidden,
                rules: vec![],
            },
            forbidden(NOT_VISIBLE),
        ),
        (
            OrnnOutcome::Response {
                status: 409,
                code: OrnnCode::SkillVersionExists,
                rules: vec![],
            },
            forbidden(NOT_VISIBLE),
        ),
        (
            OrnnOutcome::Response {
                status: 503,
                code: OrnnCode::Unknown,
                rules: vec![],
            },
            forbidden(NOT_VISIBLE),
        ),
        (
            OrnnOutcome::Interrupted,
            validation("Ornn response exceeded the skill size limit or was interrupted"),
        ),
        (
            OrnnOutcome::Uncertain,
            Box::new(|e| matches!(e, AppError::ServicePoolInfrastructureUnavailable)),
        ),
    ];
    for (index, (outcome, expected)) in cases.into_iter().enumerate() {
        let error = outcome.into_app_result().unwrap_err();
        assert!(expected(&error), "case {index}: {error:?}");
    }
    assert_eq!(OrnnOutcome::Ok(vec![1]).into_app_result().unwrap(), vec![1]);
}

#[test]
fn bound_skill_refusals_distinguish_principal_denial_from_upstream_failure() {
    use crate::errors::skill_read::SkillReadReason;
    for status in [401, 403, 404, 429, 500, 503] {
        let error = OrnnOutcome::Response {
            status,
            code: OrnnCode::Unknown,
            rules: vec![],
        }
        .into_skill_read_result()
        .unwrap_err();
        assert_eq!(
            matches!(
                error,
                AppError::SkillRead(SkillReadReason::OrnnPrincipalDenied)
            ),
            matches!(status, 401 | 403 | 404)
        );
    }
    assert!(matches!(
        OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ServiceUnavailable).into_skill_read_result(),
        Err(AppError::SkillRead(
            SkillReadReason::OwnerConnectionUnavailable
        ))
    ));
    assert!(matches!(
        OrnnOutcome::LocalRefusal(OrnnLocalRefusal::ScopeForbidden(
            "operation restricted".into()
        ))
        .into_skill_read_result(),
        Err(AppError::ApiKeyScopeForbidden(_))
    ));
}

const ID: &str = "128393f3-d528-4ce2-b197-f1b13cb8fd5b";
fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
struct Registry {
    bytes: Vec<u8>,
    calls: Mutex<Vec<String>>,
    deny: bool,
    bad_hash: bool,
    closure: Vec<Value>,
    /// Extra Ornn metadata fields, such as the publisher.
    meta: Value,
}
impl Registry {
    fn new() -> Self {
        Self {
            bytes: archive(&[
                ("bundle/SKILL.md", b"Use the existing tools.\n"),
                ("bundle/scripts/run.py", b"print('guidance only')"),
            ]),
            calls: Mutex::new(vec![]),
            deny: false,
            bad_hash: false,
            closure: vec![],
            meta: json!({}),
        }
    }
    fn reference(&self) -> SkillReference {
        SkillReference {
            source: "ornn".into(),
            skill_id: ID.into(),
            name: "example".into(),
            version: "1.0".into(),
            sha256: hex::encode(Sha256::digest(&self.bytes)),
            dependencies: vec![],
            disabled: false,
        }
    }
}
#[async_trait::async_trait]
impl OrnnReader for Registry {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        self.calls.lock().unwrap().push(path.into());
        if self.deny {
            return Err(inaccessible());
        }
        if path.ends_with("/download") {
            return Ok(self.bytes.clone());
        }
        if path.contains("/closure") {
            return Ok(serde_json::to_vec(&json!({"data":{"items":self.closure}})).unwrap());
        }
        let hash = if self.bad_hash {
            "0".repeat(64)
        } else {
            self.reference().sha256
        };
        let mut data = json!({"guid":ID,"name":"example","description":"Useful\nguidance","version":"1.0","skillHash":hash});
        if let Some(extra) = self.meta.as_object() {
            for (key, value) in extra {
                data[key] = value.clone();
            }
        }
        Ok(serde_json::to_vec(&json!({ "data": data })).unwrap())
    }
}
#[tokio::test]
async fn skill_card_labels_use_only_matching_reader_metadata() {
    let mut registry = Registry::new();
    let fallback = format!("{ID} @ 1.0");
    assert_eq!(
        review_label(&registry, ID, Some("1.0")).await,
        format!("example @ 1.0\n  {ID}")
    );
    registry.meta = json!({"items":[{"version":"1.0"}]});
    assert_eq!(
        review_label(&registry, ID, None).await,
        format!("example\n  {ID}")
    );
    for bad in [
        json!({"guid":"another"}),
        json!({"version":"2.0"}),
        json!({"name":"spoof\n  Disabled"}),
    ] {
        registry.meta = bad;
        assert_eq!(review_label(&registry, ID, Some("1.0")).await, fallback);
    }
    registry.deny = true;
    assert_eq!(review_label(&registry, ID, Some("1.0")).await, fallback);
    assert_eq!(review_label(&registry, ID, None).await, ID);
    assert!(
        registry
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.ends_with("?version=1.0") || p.ends_with("/versions"))
    );
}

#[tokio::test]
async fn agent_skill_pin_integrity_and_exact_guid_version() {
    let registry = Registry::new();
    let p = preview(&registry, ID, "1.0").await.unwrap();
    assert_eq!(p.reference, registry.reference());
    assert_eq!(p.description, "Useful guidance");
    assert_eq!(p.size_bytes, registry.bytes.len());
    assert!(
        registry
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|p| p.contains(ID))
    );
    let broken = Registry {
        bad_hash: true,
        ..Registry::new()
    };
    assert!(matches!(
        preview(&broken, ID, "1.0").await,
        Err(AppError::SkillRead(
            crate::errors::skill_read::SkillReadReason::PinnedVersionMismatch
        ))
    ));
    let other_id = uuid::Uuid::new_v4().to_string();
    for (id, version) in [(other_id.as_str(), "1.0"), (ID, "2.0")] {
        assert!(matches!(
            preview(&registry, id, version).await,
            Err(AppError::SkillRead(
                crate::errors::skill_read::SkillReadReason::PinnedVersionMismatch
            ))
        ));
    }
    assert!(preview(&registry, ID, "latest").await.is_err());
}

#[tokio::test]
async fn inspect_pinned_files_preserves_identity_and_binary_files_without_mutations() {
    let mut registry = Registry::new();
    registry.bytes = archive(&[
        ("bundle/SKILL.md", "# 核验\n完整正文".as_bytes()),
        ("bundle/references/rules.md", b"<script>untrusted</script>"),
        ("bundle/assets/data.bin", &[0xff, 0xfe]),
    ]);
    registry.meta = json!({"createdBy":"publisher-id","createdByDisplayName":"Publisher"});
    let mut pin = registry.reference();
    pin.disabled = true;
    let view = inspect_pinned(&registry, &pin).await.unwrap();
    assert_eq!(view.reference, pin);
    assert_eq!(view.author.unwrap().id.as_deref(), Some("publisher-id"));
    assert_eq!(view.files.len(), 3);
    assert_eq!(view.files[0].path, "SKILL.md");
    assert_eq!(view.files[0].content.as_deref(), Some("# 核验\n完整正文"));
    assert_eq!(view.files[1].path, "assets/data.bin");
    assert!(view.files[1].content.is_none());
    assert_eq!(
        view.files[2].content.as_deref(),
        Some("<script>untrusted</script>")
    );
    assert!(
        registry
            .calls
            .lock()
            .unwrap()
            .iter()
            .all(|path| path.contains(ID) && path.contains("1.0"))
    );
}

#[tokio::test]
async fn inspect_pinned_files_refuses_hidden_changed_and_unsafe_packages() {
    let hidden = Registry {
        deny: true,
        ..Registry::new()
    };
    assert!(inspect_pinned(&hidden, &hidden.reference()).await.is_err());
    let changed = Registry {
        bad_hash: true,
        ..Registry::new()
    };
    assert!(
        inspect_pinned(&changed, &changed.reference())
            .await
            .is_err()
    );
    let unsafe_package = Registry {
        bytes: archive(&[("SKILL.md", b"guide"), ("../private", b"private")]),
        ..Registry::new()
    };
    assert!(
        inspect_pinned(&unsafe_package, &unsafe_package.reference())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn agent_skill_invisible_cannot_be_pinned_and_removal_needs_no_ornn() {
    let f = orchestrator_fixture("agent_skill_visibility").await;
    let registry = Registry::new();
    let selection = Selection {
        expected_revision: 0,
        skills: vec![registry.reference()],
    };
    let denied = Registry {
        deny: true,
        ..Registry::new()
    };
    assert!(
        set(
            &f.state.db,
            &denied,
            &f.owner,
            &f.chat.agent_id,
            &selection,
            true
        )
        .await
        .is_err()
    );
    assert_eq!(
        team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
            .await
            .unwrap()
            .skills_revision,
        0
    );
    let result = set(
        &f.state.db,
        &registry,
        &f.owner,
        &f.chat.agent_id,
        &selection,
        true,
    )
    .await
    .unwrap();
    assert_eq!(result.revision, 1);
    assert_eq!(
        f.state
            .db
            .collection::<mongodb::bson::Document>(
                crate::models::assistant_agent_learning::ROOTS_COLLECTION_NAME,
            )
            .count_documents(mongodb::bson::doc! {})
            .await
            .unwrap(),
        0,
        "ordinary B2 pinning must not touch dormant learning provenance"
    );
    let remove = Selection {
        expected_revision: 1,
        skills: vec![],
    };
    assert!(
        set(
            &f.state.db,
            &denied,
            &f.owner,
            &f.chat.agent_id,
            &remove,
            false
        )
        .await
        .unwrap()
        .skills
        .is_empty()
    );
    assert!(denied.calls.lock().unwrap().len() == 1);
    f.state.db.drop().await.unwrap();
}
#[tokio::test]
async fn agent_skill_stale_revision_and_other_owner_refused() {
    let f = fixture("agent_skill_revision").await;
    let registry = Registry::new();
    let selection = Selection {
        expected_revision: 0,
        skills: vec![registry.reference()],
    };
    assert!(
        set(
            &f.state.db,
            &registry,
            &f.owner,
            &f.chat.agent_id,
            &selection,
            false
        )
        .await
        .is_err()
    );
    set(
        &f.state.db,
        &registry,
        &f.owner,
        &f.chat.agent_id,
        &selection,
        true,
    )
    .await
    .unwrap();
    assert!(matches!(
        set(
            &f.state.db,
            &registry,
            &f.owner,
            &f.chat.agent_id,
            &selection,
            true
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(
        set(
            &f.state.db,
            &registry,
            &uuid::Uuid::new_v4().to_string(),
            &f.chat.agent_id,
            &selection,
            true
        )
        .await
        .is_err()
    );
    let granted = team::set_grants(
        &f.state.db,
        &f.owner,
        &f.chat.agent_id,
        team::GrantChange::Replace {
            grants: Default::default(),
            guests: Default::default(),
        },
    )
    .await
    .unwrap();
    assert_eq!(granted.skills, selection.skills);
    f.state.db.drop().await.unwrap();
}
#[tokio::test]
async fn agent_skill_reader_uses_only_attached_pins_and_never_runs_scripts() {
    let f = fixture("agent_skill_reader").await;
    let registry = Registry::new();
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    assert!(
        read(&registry, &agent, ID, None, "SKILL.md", 0, None)
            .await
            .is_err()
    );
    assert!(registry.calls.lock().unwrap().is_empty());
    agent.skills = vec![registry.reference()];
    let page = read(&registry, &agent, ID, None, "scripts/run.py", 0, None)
        .await
        .unwrap();
    assert_eq!(page["content"], "print('guidance only')");
    assert_eq!(page["untrusted_guidance"], true);
    assert!(
        read(
            &registry,
            &agent,
            "another-agent-skill",
            None,
            "SKILL.md",
            0,
            None
        )
        .await
        .is_err()
    );
    assert!(
        read(
            &registry,
            &agent,
            ID,
            Some("not-attached"),
            "SKILL.md",
            0,
            None
        )
        .await
        .is_err()
    );
    assert!(
        read(&registry, &agent, ID, None, "../private", 0, None)
            .await
            .is_err()
    );
    assert!(
        read(
            &Registry {
                deny: true,
                ..Registry::new()
            },
            &agent,
            ID,
            None,
            "SKILL.md",
            0,
            None
        )
        .await
        .is_err()
    );
    let tampered = Registry {
        bytes: archive(&[("SKILL.md", b"changed after pinning")]),
        ..Registry::new()
    };
    assert!(matches!(
        read(&tampered, &agent, ID, None, "SKILL.md", 0, None).await,
        Err(AppError::SkillRead(
            crate::errors::skill_read::SkillReadReason::PinnedVersionMismatch
        ))
    ));
    let mut dependency = registry.reference();
    dependency.skill_id = uuid::Uuid::new_v4().to_string();
    dependency.name = "dependency".into();
    agent.skills[0].dependencies.push(SkillPin {
        source: dependency.source,
        skill_id: dependency.skill_id,
        name: dependency.name,
        version: dependency.version,
        sha256: dependency.sha256,
    });
    assert!(
        read(
            &registry,
            &agent,
            ID,
            Some("dependency"),
            "SKILL.md",
            0,
            None
        )
        .await
        .is_ok()
    );
    agent.skills.clear();
    assert!(
        read(&registry, &agent, ID, None, "SKILL.md", 0, None)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}
#[test]
fn agent_skill_pages_reconstruct_utf8_within_mcp_budget() {
    let text = "\u{0001}é🙂\\\"\n".repeat(1900);
    let mut offset = 0;
    let mut output = String::new();
    let mut saw_partial = false;
    loop {
        let result = page(&text, ID, "1.0", "SKILL.md", offset).unwrap();
        let wire = json!({"content":[{"type":"text","text":result.to_string()}],"isError":false})
            .to_string();
        assert!(wire.len() < 10_000, "{}", wire.len());
        output.push_str(result["content"].as_str().unwrap());
        if let Some(next) = result["next_offset"].as_u64() {
            saw_partial = true;
            assert_eq!(result["complete"], false);
            assert!(result["continuation_hint"].as_str().is_some());
            assert!(next as usize > offset);
            offset = next as usize;
        } else {
            assert_eq!(result["complete"], true);
            assert!(result["continuation_hint"].is_null());
            break;
        }
    }
    assert_eq!(output, text);
    assert!(saw_partial);
    assert!(page("é", ID, "1.0", "SKILL.md", 1).is_err());
    assert!(page("x", ID, "1.0", "SKILL.md", 10).is_err());
}

#[tokio::test]
async fn agent_skill_source_five_files_match_independent_bytes_and_hashes() {
    let f = fixture("skill_source_bytes").await;
    let registry = Registry {
        bytes: source_fixture::archive(),
        ..Registry::new()
    };
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    agent.skills = vec![registry.reference()];
    let manifest = read(&registry, &agent, ID, None, "/", 0, None)
        .await
        .unwrap();
    let fingerprint = manifest["source_fingerprint"].as_str().unwrap();
    let expected = source_fixture::expected();
    assert_eq!(
        source_fixture::files()
            .iter()
            .map(|(_, b)| b.len())
            .sum::<usize>(),
        49152
    );
    let paths: Vec<_> = manifest["content"].as_str().unwrap().lines().collect();
    assert_eq!(
        paths,
        source_fixture::files()
            .iter()
            .map(|(p, _)| *p)
            .collect::<Vec<_>>()
    );
    for (path, bytes) in source_fixture::files() {
        let mut offset = 0;
        let mut reconstructed = Vec::new();
        loop {
            let value = read(&registry, &agent, ID, None, path, offset, Some(fingerprint))
                .await
                .unwrap();
            assert!(wire_len(&value) <= PAGE_BUDGET);
            assert_eq!(value["offset"], offset);
            assert_eq!(value["source_fingerprint"], fingerprint);
            assert_eq!(value["archive_sha256"], registry.reference().sha256);
            assert_eq!(value["total_bytes"], expected[path]["total_bytes"]);
            assert_eq!(value["sha256"], expected[path]["sha256"]);
            let chunk = value["content"].as_str().unwrap();
            reconstructed.extend_from_slice(chunk.as_bytes());
            if value["complete"] == true {
                assert!(value["next_offset"].is_null());
                break;
            }
            let next = value["next_offset"].as_u64().unwrap() as usize;
            assert_eq!(next, offset + chunk.len());
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(reconstructed, bytes);
        assert_eq!(
            hex::encode(Sha256::digest(&reconstructed)),
            expected[path]["sha256"]
        );
        let eof = read(
            &registry,
            &agent,
            ID,
            None,
            path,
            bytes.len(),
            Some(fingerprint),
        )
        .await
        .unwrap();
        assert_eq!(eof["complete"], true);
        assert_eq!(eof["content"], "");
        assert!(eof["next_offset"].is_null());
        assert!(
            read(
                &registry,
                &agent,
                ID,
                None,
                path,
                bytes.len() + 1,
                Some(fingerprint)
            )
            .await
            .is_err()
        );
        let interior = std::str::from_utf8(&bytes)
            .unwrap()
            .char_indices()
            .find(|(_, c)| c.len_utf8() > 1)
            .unwrap()
            .0
            + 1;
        assert!(
            read(
                &registry,
                &agent,
                ID,
                None,
                path,
                interior,
                Some(fingerprint)
            )
            .await
            .is_err()
        );
    }
    let empty = Registry {
        bytes: archive(&[("SKILL.md", b"")]),
        ..Registry::new()
    };
    agent.skills = vec![empty.reference()];
    let eof = read(&empty, &agent, ID, None, "SKILL.md", 0, None)
        .await
        .unwrap();
    assert_eq!(eof["total_bytes"], 0);
    assert_eq!(eof["complete"], true);
    assert_eq!(eof["sha256"], hex::encode(Sha256::digest(b"")));
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn agent_skill_source_changes_refuse_after_authority_and_integrity() {
    use crate::errors::skill_read::SkillReadReason;
    let f = fixture("skill_source_changes").await;
    let registry = Registry {
        bytes: source_fixture::archive(),
        ..Registry::new()
    };
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    agent.skills = vec![registry.reference()];
    let original = agent.clone();
    let manifest = read(&registry, &agent, ID, None, "/", 0, None)
        .await
        .unwrap();
    let fingerprint = manifest["source_fingerprint"].as_str().unwrap();
    let first_file = read(
        &registry,
        &agent,
        ID,
        None,
        "SKILL.md",
        0,
        Some(fingerprint),
    )
    .await
    .unwrap();
    assert_eq!(first_file["complete"], false);
    assert_eq!(
        first_file["sha256"],
        source_fixture::expected()["SKILL.md"]["sha256"]
    );
    let next_offset = first_file["next_offset"].as_u64().unwrap() as usize;
    assert_eq!(next_offset, first_file["content"].as_str().unwrap().len());
    assert!(next_offset > 0);
    // A later pin edit or preload metadata update cannot invalidate identical source.
    agent.skills_revision += 1;
    let mut unrelated = registry.reference();
    unrelated.skill_id = uuid::Uuid::new_v4().to_string();
    unrelated.name = "unrelated".into();
    agent.skills.push(unrelated);
    assert!(
        read(
            &registry,
            &agent,
            ID,
            None,
            "SKILL.md",
            next_offset,
            Some(fingerprint)
        )
        .await
        .is_ok()
    );
    let missing = read(&registry, &agent, ID, None, "SKILL.md", next_offset, None)
        .await
        .unwrap_err();
    assert!(matches!(
        missing,
        AppError::SkillRead(SkillReadReason::SourceRequired)
    ));
    for mutation in 0..5 {
        let mut changed = original.clone();
        match mutation {
            0 => changed.skills[0].version = "2.0".into(),
            1 => changed.skills[0].skill_id = uuid::Uuid::new_v4().to_string(),
            2 => changed.skills[0].dependencies.push(SkillPin {
                source: "ornn".into(),
                skill_id: uuid::Uuid::new_v4().to_string(),
                name: "dep".into(),
                version: "1.0".into(),
                sha256: registry.reference().sha256,
            }),
            3 => changed.id = uuid::Uuid::new_v4().to_string(),
            _ => changed.skills[0].name = "new-alias".into(),
        }
        for (path, offset) in [("SKILL.md", next_offset), ("missing-file.md", 0)] {
            let error = read(
                &registry,
                &changed,
                &changed.skills[0].name,
                None,
                path,
                offset,
                Some(fingerprint),
            )
            .await
            .unwrap_err();
            assert!(matches!(
                error,
                AppError::SkillRead(SkillReadReason::SourceChanged)
            ));
            let details = error.response_body().details.unwrap();
            assert_eq!(details["complete"], false);
            assert_eq!(details["next_offset"], 0);
            assert!(details.get("content").is_none());
            assert!(details.get("source_fingerprint").is_none());
            assert!(!details.to_string().contains(ID));
        }
    }
    // New manifest/archive bytes at the same literal version are a source change.
    let replacement = Registry {
        bytes: archive(&[("SKILL.md", b"changed"), ("new.md", b"new")]),
        ..Registry::new()
    };
    agent.skills = vec![replacement.reference()];
    assert!(matches!(
        read(&replacement, &agent, ID, None, "/", 0, Some(fingerprint)).await,
        Err(AppError::SkillRead(SkillReadReason::SourceChanged))
    ));
    let denied = Registry {
        deny: true,
        ..Registry::new()
    };
    assert!(
        read(&denied, &agent, ID, None, "/", 0, Some(fingerprint))
            .await
            .unwrap_err()
            .is_forbidden()
    );
    assert!(matches!(
        read(&registry, &agent, ID, None, "/", 0, Some(fingerprint)).await,
        Err(AppError::SkillRead(SkillReadReason::PinnedVersionMismatch))
    ));
    agent.skills[0].disabled = true;
    assert!(matches!(
        read(&replacement, &agent, ID, None, "/", 0, Some(fingerprint)).await,
        Err(AppError::SkillRead(SkillReadReason::SkillNotBound))
    ));
    f.state.db.drop().await.unwrap();
}
#[test]
fn skill_zip_accepts_streamed_entries_and_requires_a_complete_directory() {
    let mut writer = zip::ZipWriter::new_stream(Vec::new());
    writer
        .start_file("SKILL.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"# Review").unwrap();
    let archive = writer.finish().unwrap().into_inner();
    assert_eq!(package(&archive).unwrap()["SKILL.md"], b"# Review");
    assert!(package(&archive[..archive.len() / 2]).is_err());
}

#[test]
fn agent_skill_zip_rejects_traversal_duplicates_bombs_and_binary_text() {
    for bad in [
        "../SKILL.md",
        "/SKILL.md",
        "x/../../SKILL.md",
        "x\\SKILL.md",
    ] {
        assert!(package(&archive(&[(bad, b"x")])).is_err());
    }
    let duplicate = archive(&[("SKILL.md", b"a"), ("SKILX.md", b"b")]);
    let duplicate = duplicate
        .windows(8)
        .enumerate()
        .filter_map(|(i, w)| (w == b"SKILX.md").then_some(i))
        .collect::<Vec<_>>()
        .into_iter()
        .fold(duplicate, |mut bytes, i| {
            bytes[i + 4] = b'L';
            bytes
        });
    let mut reader = zip::ZipArchive::new(std::io::Cursor::new(&duplicate)).unwrap();
    assert!(reader.has_duplicate_names());
    assert!(
        reader
            .validate_header_consistency()
            .unwrap_err()
            .to_string()
            .contains("duplicate file names in central directory")
    );
    assert!(package(&duplicate).is_err());
    assert!(package(&archive(&[("SKILL.md", &vec![b'a'; MAX_EXPANDED + 1])])).is_err());
    assert!(package(b"not a zip").is_err());
}
#[tokio::test]
async fn agent_skill_legacy_documents_and_turn_metadata() {
    let f = fixture("agent_skill_legacy").await;
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    let mut doc = bson::to_document(&agent).unwrap();
    for field in ["skills", "skills_revision", "skill_metadata"] {
        doc.remove(field);
    }
    let old: AssistantAgent = bson::from_document(doc).unwrap();
    assert!(old.skills.is_empty());
    assert_eq!(old.skills_revision, 0);
    assert!(instructions(&old).is_empty());
    agent.skills = vec![Registry::new().reference()];
    agent.skill_metadata.insert(
        ID.into(),
        AgentSkillMetadata {
            description: "bounded description".into(),
            size_bytes: 99,
            preload_paths: vec![],
            preload_bytes: 0,
        },
    );
    let prompt = instructions(&agent);
    assert!(prompt.contains("1.0") && prompt.contains("bounded description"));
    assert!(!prompt.contains(&"0".repeat(64)) && !prompt.contains("scripts/run.py"));
    let mut guest = f.row.clone();
    guest.guest_turn = true;
    assert!(
        !crate::services::assistant_nyxagent::base_prompt(&guest, Some(&agent))
            .contains("bounded description")
    );
    f.state.db.drop().await.unwrap();
}
#[test]
fn agent_skill_bounds_reject_duplicate_and_unpinned_refs() {
    let registry = Registry::new();
    assert!(
        validate(&Selection {
            expected_revision: 0,
            skills: vec![registry.reference(); 17]
        })
        .is_err()
    );
    assert!(
        validate(&Selection {
            expected_revision: 0,
            skills: vec![registry.reference(); 2]
        })
        .is_err()
    );
    let mut r = registry.reference();
    r.source = "elsewhere".into();
    assert!(
        validate(&Selection {
            expected_revision: 0,
            skills: vec![r]
        })
        .is_err()
    );
}

#[tokio::test]
async fn agent_skill_concurrent_pin_changes_do_not_overwrite() {
    let f = fixture("agent_skill_concurrent").await;
    let reader = Registry::new();
    let selection = Selection {
        expected_revision: 0,
        skills: vec![reader.reference()],
    };
    let (a, b) = tokio::join!(
        set(
            &f.state.db,
            &reader,
            &f.owner,
            &f.chat.agent_id,
            &selection,
            true
        ),
        set(
            &f.state.db,
            &reader,
            &f.owner,
            &f.chat.agent_id,
            &selection,
            true
        )
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
            .await
            .unwrap()
            .skills_revision,
        1
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn agent_skill_cannot_pin_an_invisible_dependency() {
    struct DependencyReader(Registry);
    #[async_trait::async_trait]
    impl OrnnReader for DependencyReader {
        async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
            let dependency_id = "338393f3-d528-4ce2-b197-f1b13cb8fd5b";
            if path.contains(dependency_id) {
                return Err(inaccessible());
            }
            if path.contains("/closure") {
                return Ok(serde_json::to_vec(&json!({"data":{"items":[{"guid":dependency_id,"name":"private-dependency","version":"1.0","skillHash":self.0.reference().sha256}]}})).unwrap());
            }
            self.0.get(path).await
        }
    }
    assert!(
        preview(&DependencyReader(Registry::new()), ID, "1.0")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn agent_skill_version_pages_keep_older_pins_available() {
    struct Versions;
    #[async_trait::async_trait]
    impl OrnnReader for Versions {
        async fn get(&self, _: &str) -> AppResult<Vec<u8>> {
            Ok(serde_json::to_vec(&json!({"data":{"items":(0..27).rev().map(|v| json!({"version":format!("1.{v}"),"skillHash":"a".repeat(64),"isDeprecated":false})).collect::<Vec<_>>()}})).unwrap())
        }
    }
    let first = versions(&Versions, ID, 1).await.unwrap();
    let last = versions(&Versions, ID, 2).await.unwrap();
    assert_eq!(first["items"].as_array().unwrap().len(), 20);
    assert_eq!(last["items"].as_array().unwrap().len(), 7);
    assert_eq!(last["items"][6]["version"], "1.0");
    assert_eq!(last["total_pages"], 2);
    assert!(first.to_string().len() < 8000);
}

#[tokio::test]
async fn disabled_pins_are_omitted_from_prompt_instructions() {
    let f = fixture("agent_skill_disabled_prompt").await;
    let reader = Registry::new();
    let selection = Selection {
        expected_revision: 0,
        skills: vec![reader.reference()],
    };
    set(
        &f.state.db,
        &reader,
        &f.owner,
        &f.chat.agent_id,
        &selection,
        true,
    )
    .await
    .unwrap();
    let mut toggled = reader.reference();
    toggled.disabled = true;
    let toggled_selection = Selection {
        expected_revision: 1,
        skills: vec![toggled],
    };
    // Disabling is refused until the rollout flag is on, before any write.
    let refused = set(
        &f.state.db,
        &reader,
        &f.owner,
        &f.chat.agent_id,
        &toggled_selection,
        true,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&refused, AppError::Forbidden(m) if m == "Skill pin disabling is not enabled for this rollout"),
        "{refused:?}"
    );
    let unchanged = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    assert_eq!(unchanged.skills_revision, 1);
    assert!(!unchanged.skills[0].disabled);
    crate::services::feature_flag_service::set_platform_override(
        &f.state.db,
        crate::services::feature_flag_service::SKILL_PIN_DISABLE_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    set(
        &f.state.db,
        &reader,
        &f.owner,
        &f.chat.agent_id,
        &toggled_selection,
        true,
    )
    .await
    .expect("disabling an existing pin must not require a re-preview");
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    assert!(agent.skills[0].disabled);
    // The change is in the agent's skill history with each pin's state.
    let history = history(&f.state.db, &agent).await.unwrap();
    let latest = &history.items[0];
    assert_eq!(latest.event_type, "assistant_skills_updated");
    assert_eq!(latest.revision, Some(2));
    assert_eq!(latest.skills.len(), 1);
    assert_eq!(latest.skills[0].skill_id, reader.reference().skill_id);
    assert!(latest.skills[0].disabled);
    assert!(!history.items[1].skills[0].disabled);
    let mut disabled = reader.reference();
    disabled.skill_id = "disabled-skill".into();
    disabled.name = "Disabled Skill".into();
    agent.skills = vec![reader.reference(), disabled];
    agent.skills[1].disabled = true;
    let prompt = instructions(&agent);
    assert!(prompt.contains(&reader.reference().name));
    assert!(!prompt.contains("Disabled Skill"));
    for pin in &mut agent.skills {
        pin.disabled = true;
    }
    assert!(instructions(&agent).is_empty());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn disabled_pins_are_inaccessible_to_skill_read() {
    let f = fixture("agent_skill_disabled_read").await;
    let reader = Registry::new();
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    agent.skills = vec![reader.reference()];
    assert!(read(&reader, &agent, ID, None, "/", 0, None).await.is_ok());
    agent.skills[0].disabled = true;
    let error = read(&reader, &agent, ID, None, "/", 0, None)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        AppError::SkillRead(crate::errors::skill_read::SkillReadReason::SkillNotBound)
    ));
    let body = serde_json::to_value(error.response_body()).unwrap();
    assert_eq!(body["error"], "forbidden");
    assert_eq!(body["error_code"], 1002);
    assert_eq!(body["details"]["reason"], "skill_not_bound");
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn re_enabling_a_disabled_pin_needs_the_owner_card_but_disabling_does_not() {
    let f = fixture("agent_skill_reenable_card").await;
    let reader = Registry::new();
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    agent.skills = vec![reader.reference()];
    let selection = |disabled: bool| {
        let mut pin = reader.reference();
        pin.disabled = disabled;
        Selection {
            expected_revision: 0,
            skills: vec![pin],
        }
    };
    assert!(!needs_confirmation(&agent, &selection(true)));
    assert!(!needs_confirmation(&agent, &selection(false)));
    agent.skills[0].disabled = true;
    assert!(needs_confirmation(&agent, &selection(false)));
    assert!(!needs_confirmation(&agent, &selection(true)));
    let mut other = reader.reference();
    other.skill_id = "other".into();
    assert!(needs_confirmation(
        &agent,
        &Selection {
            expected_revision: 0,
            skills: vec![other],
        }
    ));
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn full_access_set_agent_skills_attaches_with_receipt_while_auto_asks() {
    use crate::models::assistant_settings::AccessMode;
    use crate::services::{
        assistant_acknowledgement_service as acks, assistant_settings_service as settings,
    };
    for (mode, asks) in [(AccessMode::Autopilot, false), (AccessMode::Nyxmode, true)] {
        let f = orchestrator_fixture("mode_skills_widen").await;
        settings::update(
            &f.state.db,
            &f.owner,
            settings::Update {
                access_mode: Some(mode),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let registry = Registry::new();
        let selection = Selection {
            expected_revision: 0,
            skills: vec![registry.reference()],
        };
        let agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
            .await
            .unwrap();
        let args = json!({"subagent": agent.id, "selection": selection});
        let result = set_for_chat(
            &f.state.db,
            &registry,
            &f.chat,
            &agent,
            &selection,
            &preload::Choices::default(),
            &args,
            "Attach example 1.0 to NyxBot",
        )
        .await
        .unwrap();
        let current = team::agent(&f.state.db, &f.owner, &agent.id).await.unwrap();
        let rows = acks::history(&f.state.db, &f.owner, &f.row.id)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        if asks {
            assert_eq!(result.err().unwrap()["error"], "acknowledgement_required");
            assert!(current.skills.is_empty());
            assert_eq!(rows[0].status, "pending");
            assert!(registry.calls.lock().unwrap().is_empty());
        } else {
            assert_eq!(result.unwrap().revision, 1);
            assert_eq!(current.skills, selection.skills);
            assert_eq!(rows[0].status, "allowed");
            assert_eq!(rows[0].decided_by.as_deref(), Some("access_mode"));
            assert_eq!(
                rows[0].tool_name.as_deref(),
                Some("nyxid__set_agent_skills")
            );
            assert_eq!(rows[0].summary, "Attach example 1.0 to NyxBot");
            assert_eq!(rows[0].confirmation.as_ref().unwrap().risk, "sensitive");
            assert_eq!(rows[0].confirmation.as_ref().unwrap().reason, "access_mode");
        }
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn preload_only_additions_follow_change_mode_and_webhook_policy() {
    use crate::models::{assistant_settings::AccessMode::*, trigger_schedule::ConfirmationPolicy};
    use crate::services::{
        assistant_acknowledgement_service as acks, assistant_settings_service as settings,
    };
    for (mode, webhook, asks) in [
        (Nyxmode, false, false),
        (AskEveryTime, false, true),
        (Autopilot, false, false),
        (Nyxmode, true, true),
    ] {
        let mut f = orchestrator_fixture("preload_change_mode").await;
        let db = &f.state.db;
        settings::update(
            db,
            &f.owner,
            settings::Update {
                access_mode: Some(mode),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        f.chat.confirmation_policy = webhook.then_some(ConfirmationPolicy::Changes);
        let reader = Registry::new();
        let id = &f.chat.agent_id;
        let pin = reader.reference();
        set(
            db,
            &reader,
            &f.owner,
            id,
            &Selection {
                expected_revision: 0,
                skills: vec![pin.clone()],
            },
            true,
        )
        .await
        .unwrap();
        let current = team::agent(db, &f.owner, id).await.unwrap();
        let mut args = json!({"agent": id,"selection":{"expected_revision":1,"skills":[pin]}});
        args["selection"]["skills"][0]["preload"] = json!(["SKILL.md"]);
        let (selection, choices) = preload::Choices::parse(args["selection"].clone()).unwrap();
        let mut proposed = selection.clone();
        proposed.skills[0].name = "unverified-name".into();
        let summary = choices.summary(&reader, &current, &proposed).await;
        assert!(!summary.contains("unverified-name"));
        assert!(summary.contains(&format!("\nexample @ 1.0\n  {ID}\n  Preload ")));
        let result = set_for_chat(
            db, &reader, &f.chat, &current, &selection, &choices, &args, &summary,
        )
        .await
        .unwrap();
        let saved = team::agent(db, &f.owner, id).await.unwrap();
        let rows = acks::history(db, &f.owner, &f.row.id).await.unwrap();
        if asks {
            let card = result.unwrap_err();
            assert_eq!(card["error"], "acknowledgement_required");
            assert!(card["summary"].as_str().unwrap().contains("SKILL.md"));
            assert_eq!(saved.skills_revision, 1);
            assert!(saved.skill_metadata[ID].preload_paths.is_empty());
        } else {
            assert_eq!(result.unwrap().revision, 2);
            assert_eq!(saved.skill_metadata[ID].preload_paths, ["SKILL.md"]);
        }
        if asks || mode == Autopilot {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].status, if asks { "pending" } else { "allowed" });
            assert_eq!(rows[0].confirmation.as_ref().unwrap().risk, "change");
        } else {
            assert!(rows.is_empty());
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn full_access_failed_skill_attach_writes_no_receipt() {
    use crate::services::{
        assistant_acknowledgement_service as acks, assistant_settings_service as settings,
    };
    let f = orchestrator_fixture("mode_skills_failure").await;
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(crate::models::assistant_settings::AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let registry = Registry {
        deny: true,
        ..Registry::new()
    };
    let selection = Selection {
        expected_revision: 0,
        skills: vec![registry.reference()],
    };
    let agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    let args = json!({"subagent": agent.id, "selection": selection});
    assert!(
        set_for_chat(
            &f.state.db,
            &registry,
            &f.chat,
            &agent,
            &selection,
            &preload::Choices::default(),
            &args,
            "Attach example 1.0"
        )
        .await
        .is_err()
    );
    assert!(
        acks::history(&f.state.db, &f.owner, &f.row.id)
            .await
            .unwrap()
            .is_empty()
    );
    f.state.db.drop().await.unwrap();
}

const OUTLINE_SKILL: &str = "---\nname: example\ndescription: Example.\nmetadata:\n  category: plain\n---\n# Example\n\n## Overview\nYou get one tidy summary.\n\n## Approach\n1. **Read.** I read the inputs.\n2. **Summarise.** I write the summary.\n   Asks you\n\n## Needs and produces\nNeeds: the inputs.\nProduces: one summary.\n\n## Details\nScripts are text only.\n";

fn outline_registry(skill_md: &str) -> Registry {
    Registry {
        bytes: archive(&[("SKILL.md", skill_md.as_bytes())]),
        ..Registry::new()
    }
}

/// A valid outline at every hard limit, in CJK (three UTF-8 bytes per character).
fn max_cjk_outline() -> String {
    use crate::services::skill_outline as outline;
    let mut skill = format!(
        "## Overview\n{}\n\n## Approach\n",
        "概".repeat(outline::MAX_OVERVIEW)
    );
    for n in 1..=outline::MAX_STEPS {
        skill.push_str(&format!(
            "{n}. **{}** {}\n",
            "题".repeat(outline::MAX_TITLE),
            "步".repeat(outline::MAX_STEP_TEXT)
        ));
    }
    skill.push_str(&format!(
        "\n## Needs and produces\nNeeds: {}\nProduces: {}\n",
        "需".repeat(outline::MAX_NEEDS),
        "产".repeat(outline::MAX_NEEDS)
    ));
    skill
}

/// Pages `fetch` from offset 0 to completion, checking every page's budget.
async fn collect_pages<F, Fut>(mut fetch: F) -> String
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let mut offset = 0;
    let mut output = String::new();
    let mut pages = 0;
    loop {
        let page = fetch(offset).await;
        assert!(wire_len(&page) <= 9200, "{}", wire_len(&page));
        assert_eq!(page["untrusted_guidance"], true);
        output.push_str(page["content"].as_str().unwrap());
        pages += 1;
        match page["next_offset"].as_u64() {
            Some(next) => offset = next as usize,
            None => break,
        }
    }
    assert!(
        pages > 1,
        "the maximum CJK outline needs more than one page"
    );
    output
}

#[tokio::test]
async fn preview_outline_is_bounded_untrusted_and_absent_without_template() {
    let registry = outline_registry(OUTLINE_SKILL);
    let verified = preview(&registry, ID, "1.0").await.unwrap();
    // The verified SKILL.md never appears in the plain preview response.
    let plain = json!(verified);
    assert!(plain.get("skill_md").is_none());
    assert!(!plain.to_string().contains("tidy summary"));
    let value = preview_with_outline(&verified, None, None).unwrap();
    assert_eq!(value["reference"], plain["reference"]);
    assert!(value.get("skill_md").is_none());
    let outline = &value["outline"];
    assert_eq!(outline["untrusted_guidance"], true);
    assert_eq!(outline["complete"], true);
    let content = outline["content"].as_str().unwrap();
    assert!(content.starts_with("Overview:\nYou get one tidy summary."));
    assert!(content.contains("2. Summarise: I write the summary.\n   Asks you"));
    // outline_offset asks for an outline-only page.
    let only = preview_with_outline(&verified, Some(0), None).unwrap();
    assert!(only.get("reference").is_none());
    assert_eq!(only["content"], outline["content"]);

    // A legacy skill keeps working; it simply has no outline.
    let legacy = preview(&Registry::new(), ID, "1.0").await.unwrap();
    let value = preview_with_outline(&legacy, None, None).unwrap();
    assert_eq!(value["outline"]["outline_available"], false);
    assert!(value["outline"].get("content").is_none());
}

#[tokio::test]
async fn preview_with_maximum_metadata_defers_the_outline_within_budget() {
    let mut registry = outline_registry(OUTLINE_SKILL);
    let hash = registry.reference().sha256;
    // Sixteen dependencies with long accepted names leave too little room.
    registry.closure = (0..16)
        .map(|n| json!({"guid": uuid::Uuid::new_v4().to_string(), "name": format!("{n:02}{}", "n".repeat(240)), "version": "1.0", "skillHash": hash}))
        .collect();
    let verified = preview(&registry, ID, "1.0").await.unwrap();
    assert_eq!(verified.reference.dependencies.len(), 16);
    let value = preview_with_outline(&verified, None, None).unwrap();
    assert!(wire_len(&value) <= 9200, "{}", wire_len(&value));
    assert_eq!(value["outline"]["outline_available"], true);
    assert_eq!(value["outline"]["next_offset"], 0);
    assert!(value["outline"].get("content").is_none());
    let only = preview_with_outline(&verified, Some(0), None).unwrap();
    assert!(wire_len(&only) <= 9200);
    assert!(only["content"].as_str().unwrap().starts_with("Overview:"));

    // A seventeenth dependency is refused before any outline is read.
    registry.closure.push(json!({"guid": uuid::Uuid::new_v4().to_string(), "name": "extra", "version": "1.0", "skillHash": hash}));
    assert!(preview(&registry, ID, "1.0").await.is_err());
}

#[tokio::test]
async fn max_size_cjk_outline_pages_through_skill_read_and_preview() {
    let f = fixture("agent_skill_outline_cjk").await;
    let skill = max_cjk_outline();
    let expected = crate::services::skill_outline::render(
        &crate::services::skill_outline::parse(&skill, &[]).expect("valid at the limits"),
    );
    let registry = outline_registry(&skill);
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    agent.skills = vec![registry.reference()];
    let first = read_outline(&registry, &agent, ID, None, 0, None)
        .await
        .unwrap();
    let read_print = first["outline_fingerprint"].as_str().unwrap().to_owned();
    let via_read = collect_pages(|offset| {
        let (registry, agent, print) = (&registry, &agent, &read_print);
        async move {
            read_outline(registry, agent, ID, None, offset, Some(print))
                .await
                .unwrap()
        }
    })
    .await;
    assert_eq!(via_read, expected);
    // Later pages must name the page they continue.
    let next = first["next_offset"].as_u64().unwrap() as usize;
    let unbound = read_outline(&registry, &agent, ID, None, next, None)
        .await
        .unwrap();
    assert_eq!(unbound["outline_changed"], true);
    assert!(unbound.get("content").is_none());

    let verified = preview(&registry, ID, "1.0").await.unwrap();
    let first = preview_with_outline(&verified, None, None).unwrap();
    assert!(wire_len(&first) <= 9200, "{}", wire_len(&first));
    let print = first["outline"]["outline_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let via_preview = collect_pages(|offset| {
        let (verified, print) = (&verified, &print);
        async move { preview_with_outline(verified, Some(offset), Some(print)).unwrap() }
    })
    .await;
    assert_eq!(via_preview, expected);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn outline_reads_only_attached_pins_and_resolves_uses_in_the_root_closure() {
    let f = fixture("agent_skill_outline_reader").await;
    let dependency_id = uuid::Uuid::new_v4().to_string();
    let root_md = "---\nname: example\nmetadata:\n  depends-on:\n    - helper@1.0\n---\n## Overview\nOne result.\n\n## Approach\n1. **Prepare.** I get ready.\n   Uses: helper\n";
    let registry = outline_registry(root_md);
    let mut agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    assert!(
        read_outline(&registry, &agent, ID, None, 0, None)
            .await
            .is_err()
    );
    assert!(registry.calls.lock().unwrap().is_empty());
    let mut reference = registry.reference();
    reference.dependencies.push(SkillPin {
        source: "ornn".into(),
        skill_id: dependency_id.clone(),
        name: "helper".into(),
        version: "1.0".into(),
        sha256: reference.sha256.clone(),
    });
    agent.skills = vec![reference.clone()];
    let page = read_outline(&registry, &agent, ID, None, 0, None)
        .await
        .unwrap();
    assert_eq!(page["path"], "outline");
    assert_eq!(page["untrusted_guidance"], true);
    assert!(page["content"].as_str().unwrap().contains(&format!(
        "Uses: helper (skill {dependency_id}, version 1.0)"
    )));
    // Re-pinning only the dependency keeps the root's identity but changes
    // the outline, so a page bound to the old one restarts instead of splicing.
    let print = page["outline_fingerprint"].as_str().unwrap().to_owned();
    agent.skills[0].dependencies[0].version = "1.10".into();
    let moved = read_outline(&registry, &agent, ID, None, 0, Some(&print))
        .await
        .unwrap();
    assert_eq!(moved["outline_changed"], true);
    assert_eq!(moved["next_offset"], 0);
    assert!(moved.get("content").is_none());
    agent.skills = vec![reference.clone()];
    // A pinned dependency is readable through its root; same package here.
    assert!(
        read_outline(&registry, &agent, ID, Some("helper"), 0, None)
            .await
            .is_ok()
    );
    // A dependency that is not pinned with this root is refused.
    assert!(
        read_outline(&registry, &agent, ID, Some("not-pinned"), 0, None)
            .await
            .is_err()
    );
    // Disabled pins and tampered packages are refused like ordinary reads.
    let tampered = outline_registry("changed after pinning");
    // The mismatch is typed since #2385; clients still see a validation error naming SHA-256.
    let refused = read_outline(&tampered, &agent, ID, None, 0, None)
        .await
        .unwrap_err();
    let body = refused.response_body();
    assert!(
        body.error == "validation_error" && body.message.contains("SHA-256"),
        "{refused:?}"
    );
    agent.skills[0].disabled = true;
    assert!(
        read_outline(&registry, &agent, ID, None, 0, None)
            .await
            .is_err()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn oversized_previews_stay_identical_to_the_flag_off_response() {
    // Accepted maximums with JSON escaping: the preview alone exceeds the budget.
    let heavy = |hash: String| -> Vec<Value> {
        (0..16)
            .map(|n| json!({"guid": uuid::Uuid::new_v4().to_string(), "name": format!("{n:02}{}", "\"\\".repeat(127)), "version": "1234567890123456.123456789012345", "skillHash": hash}))
            .collect()
    };
    let mut registry = outline_registry(OUTLINE_SKILL);
    registry.closure = heavy(registry.reference().sha256);
    let verified = preview(&registry, ID, "1.0").await.unwrap();
    let plain = json!(verified);
    assert!(wire_len(&plain) > 9200);
    assert_eq!(preview_with_outline(&verified, None, None).unwrap(), plain);
    // The outline remains readable on its own.
    let only = preview_with_outline(&verified, Some(0), None).unwrap();
    assert!(wire_len(&only) <= 9200);
    assert!(only["content"].as_str().unwrap().starts_with("Overview:"));
    // So does the no-outline case.
    let mut legacy = Registry::new();
    legacy.closure = heavy(legacy.reference().sha256);
    let legacy = preview(&legacy, ID, "1.0").await.unwrap();
    assert_eq!(
        preview_with_outline(&legacy, None, None).unwrap(),
        json!(legacy)
    );
}

#[tokio::test]
async fn outline_pages_cannot_splice_two_resolved_closures() {
    let skill = format!(
        "---\nname: example\nmetadata:\n  depends-on:\n    - helper@beta\n---\n## Overview\n{}\n\n## Approach\n1. **Prepare.** I get ready.\n   Uses: helper\n{}",
        "概".repeat(1_200),
        (2..=8)
            .map(|n| format!("{n}. **Write {n}.** {}\n", "步".repeat(300)))
            .collect::<String>()
    );
    let mut registry = outline_registry(&skill);
    let hash = registry.reference().sha256;
    let helper = uuid::Uuid::new_v4().to_string();
    let at = |version: &str| {
        vec![json!({"guid": helper, "name": "helper", "version": version, "skillHash": hash})]
    };
    registry.closure = at("1.9");
    let before = preview(&registry, ID, "1.0").await.unwrap();
    let first = preview_with_outline(&before, Some(0), None).unwrap();
    let next = first["next_offset"].as_u64().expect("more than one page") as usize;
    let print = first["outline_fingerprint"].as_str().unwrap().to_owned();
    assert!(first["content"].as_str().unwrap().contains("version 1.9"));
    // Same resolution: the continuation is served.
    let same = preview_with_outline(&before, Some(next), Some(&print)).unwrap();
    assert!(same.get("content").is_some());
    // The tag moved between calls: the continuation is refused, not spliced.
    registry.closure = at("1.10");
    let after = preview(&registry, ID, "1.0").await.unwrap();
    let moved = preview_with_outline(&after, Some(next), Some(&print)).unwrap();
    assert_eq!(moved["outline_changed"], true);
    assert!(moved.get("content").is_none());
    // A continuation without the fingerprint is refused too.
    assert_eq!(
        preview_with_outline(&before, Some(next), None).unwrap()["outline_changed"],
        true
    );
    // A deferred first page fetched with the preview's fingerprint is checked
    // too, so it can't describe different pins than that preview.
    let deferred = preview_with_outline(&after, Some(0), Some(&print)).unwrap();
    assert_eq!(deferred["outline_changed"], true);
    assert!(deferred.get("content").is_none());
    // Starting again without a fingerprint reads the new resolution.
    let restart = preview_with_outline(&after, Some(0), None).unwrap();
    assert!(
        restart["content"]
            .as_str()
            .unwrap()
            .contains("version 1.10")
    );
}

#[tokio::test]
async fn catalog_preview_adds_the_outline_and_author_only_when_asked() {
    let skill =
        "## Overview\nOne result.\n\n## Approach\n1. **Prepare.** I get ready.\n   Asks you\n";
    let registry = Registry {
        meta: json!({"createdBy": "publisher-1", "createdByDisplayName": "Ada", "isSystemSkill": false}),
        ..outline_registry(skill)
    };
    let verified = preview(&registry, ID, "1.0").await.unwrap();
    // The plain preview (flag off) is unchanged: no outline, no author.
    let plain = json!(verified);
    let mut keys: Vec<_> = plain.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["description", "reference", "size_bytes"]);

    let person = catalog_preview(&verified, Some(PublisherKind::Person));
    assert_eq!(person["outline"]["steps"][0]["title"], "Prepare");
    assert_eq!(person["outline"]["steps"][0]["asks_you"], true);
    assert_eq!(person["author"], json!({"kind": "person", "name": "Ada"}));
    assert_eq!(person["reference"], plain["reference"]);
    let organization = catalog_preview(&verified, Some(PublisherKind::Organization));
    assert_eq!(
        organization["author"],
        json!({"kind": "organization", "name": "Ada"})
    );
    // A service account publishes for the platform; it is not a system skill.
    let platform = catalog_preview(&verified, Some(PublisherKind::ServiceAccount));
    assert_eq!(
        platform["author"],
        json!({"kind": "platform", "name": "Ada", "service": null, "system_skill": false})
    );
    // An account NyxID doesn't know shows no author rather than a guess.
    assert_eq!(catalog_preview(&verified, None)["author"], Value::Null);

    // A system skill belongs to the platform, whoever published it.
    let system = Registry {
        meta: json!({"createdBy": "publisher-1", "createdByDisplayName": "Ada", "isSystemSkill": true, "nyxidServiceSlug": "cma"}),
        ..outline_registry(skill)
    };
    let system = catalog_preview(&preview(&system, ID, "1.0").await.unwrap(), None);
    assert_eq!(
        system["author"],
        json!({"kind": "platform", "name": "Ada", "service": "cma", "system_skill": true})
    );

    // No publisher name, no author; a skill without the template, no outline.
    let plain_skill = catalog_preview(
        &preview(&Registry::new(), ID, "1.0").await.unwrap(),
        Some(PublisherKind::Person),
    );
    assert_eq!(plain_skill["author"], Value::Null);
    assert_eq!(plain_skill["outline"], Value::Null);
}

#[tokio::test]
async fn the_publisher_kind_comes_from_nyxid_accounts() {
    let f = fixture("agent_skill_publisher_kind").await;
    let db = &f.state.db;
    db.collection::<mongodb::bson::Document>(crate::models::user::COLLECTION_NAME)
        .insert_many([
            mongodb::bson::doc! {"_id": "org-publisher", "user_type": "org"},
            mongodb::bson::doc! {"_id": "person-publisher", "user_type": "person"},
            mongodb::bson::doc! {"_id": "legacy-publisher"},
        ])
        .await
        .unwrap();
    db.collection::<mongodb::bson::Document>(crate::models::service_account::COLLECTION_NAME)
        .insert_one(mongodb::bson::doc! {"_id": "platform-publisher", "name": "Skills"})
        .await
        .unwrap();
    let skill = "## Overview\nOne result.\n\n## Approach\n1. **Prepare.** I get ready.\n";
    for (case, expected) in [
        ("org-publisher", Some(PublisherKind::Organization)),
        ("person-publisher", Some(PublisherKind::Person)),
        ("legacy-publisher", Some(PublisherKind::Person)),
        ("platform-publisher", Some(PublisherKind::ServiceAccount)),
        ("unknown-publisher", None),
    ] {
        let registry = Registry {
            meta: json!({"createdBy": case, "createdByDisplayName": "Publisher"}),
            ..outline_registry(skill)
        };
        let verified = preview(&registry, ID, "1.0").await.unwrap();
        assert_eq!(publisher_kind(db, &verified).await, expected, "{case}");
    }
    // Without a publisher there is nothing to look up.
    let anonymous = preview(&outline_registry(skill), ID, "1.0").await.unwrap();
    assert_eq!(publisher_kind(db, &anonymous).await, None);
    f.state.db.drop().await.unwrap();
}

#[test]
fn preload_is_only_a_setter_root_argument_and_legacy_metadata_defaults_off() {
    use crate::services::assistant_team_tools::validate as validate_tool;
    let pin = Registry::new().reference();
    let mut selection = json!({"expected_revision":0,"skills":[pin]});
    selection["skills"][0]["preload"] = json!(["SKILL.md"]);
    let args = json!({"agent":ID,"selection":selection});
    validate_tool("set_agent_skills", &args).unwrap();
    assert!(validate_tool("request_agent_skills", &args).is_err());
    assert!(serde_json::from_value::<Selection>(selection.clone()).is_err());
    let mut dep = json!(pin);
    dep.as_object_mut().unwrap().remove("dependencies");
    dep["preload"] = json!([]);
    let mut nested = selection.clone();
    nested["skills"][0]["dependencies"] = json!([dep]);
    assert!(preload::Choices::parse(nested).is_err());
    for paths in [
        Value::Null,
        json!(["ref.md"]),
        json!(["SKILL.md", "../x.md"]),
        json!(["SKILL.md", "SKILL.md"]),
        json!(vec!["SKILL.md"; 9]),
    ] {
        selection["skills"][0]["preload"] = paths;
        assert!(preload::Choices::parse(selection.clone()).is_err());
    }
    selection["skills"][0]["preload"] = json!(["SKILL.md"]);
    selection["skills"][0]["disabled"] = json!(true);
    assert!(preload::Choices::parse(selection).is_err());
    let old: AgentSkillMetadata =
        bson::from_document(doc! {"description":"old","size_bytes":7}).unwrap();
    assert!(old.preload_paths.is_empty());
    assert_eq!(old.preload_bytes, 0);
}

#[tokio::test]
async fn preload_attach_and_changes_are_atomic_and_old_setter_bytes_match() {
    let f = fixture("preload_attach").await;
    let db = &f.state.db;
    let id = &f.chat.agent_id;
    let registry = Registry {
        bytes: archive(&[
            ("SKILL.md", b"old"),
            ("ref.txt", b"text"),
            ("bad.md", &[0xff]),
            ("huge.txt", &vec![b'a'; 65536]),
        ]),
        ..Registry::new()
    };
    let pin = registry.reference();
    let mut raw = json!({"expected_revision":0,"skills":[pin]});
    let initial = team::agent(db, &f.owner, id).await.unwrap();
    for path in ["missing.md", "bad.md", "huge.txt"] {
        raw["skills"][0]["preload"] = json!(["SKILL.md", path]);
        let (selection, choices) = preload::Choices::parse(raw.clone()).unwrap();
        assert!(
            set_with_preloads(db, &registry, &f.owner, id, &selection, &choices, true)
                .await
                .is_err()
        );
        let agent = team::agent(db, &f.owner, id).await.unwrap();
        assert_eq!(agent.skills_revision, 0);
        assert!(agent.skills.is_empty() && agent.skill_metadata.is_empty());
        assert_eq!(agent.updated_at, initial.updated_at);
    }
    raw["skills"][0].as_object_mut().unwrap().remove("preload");
    let (selection, choices) = preload::Choices::parse(raw.clone()).unwrap();
    let saved = set_with_preloads(db, &registry, &f.owner, id, &selection, &choices, true)
        .await
        .unwrap();
    let old = json!({"agent_id":id,"revision":1,"skills":[pin],"metadata":{(ID):{
        "description":"Useful guidance","size_bytes":registry.bytes.len(),"preload_paths":[],"preload_bytes":0
    }},"skillsets":[],"skillset_metadata":{}});
    assert_eq!(
        serde_json::to_vec(&json!(saved)).unwrap(),
        serde_json::to_vec(&old).unwrap()
    );
    let mut listed = json!(saved);
    preload::add_readback(
        &mut listed,
        &team::agent(db, &f.owner, id).await.unwrap(),
        None,
    );
    assert_eq!(
        serde_json::to_vec(&listed).unwrap(),
        serde_json::to_vec(&old).unwrap()
    );
    raw["expected_revision"] = json!(1);
    raw["skills"][0]["preload"] = json!(["ref.txt", "SKILL.md"]);
    let (selection, choices) = preload::Choices::parse(raw.clone()).unwrap();
    let changed = set_with_preloads(db, &registry, &f.owner, id, &selection, &choices, false)
        .await
        .unwrap();
    assert_eq!(changed.revision, 2);
    assert_eq!(changed.metadata[ID].preload_bytes, 7);
    assert_eq!(changed.metadata[ID].preload_paths, ["SKILL.md", "ref.txt"]);
    assert!(matches!(
        set_with_preloads(db, &registry, &f.owner, id, &selection, &choices, true).await,
        Err(AppError::Conflict(_))
    ));
    let denied = Registry {
        deny: true,
        ..Registry::new()
    };
    raw["expected_revision"] = json!(2);
    let (selection, choices) = preload::Choices::parse(raw.clone()).unwrap();
    assert_eq!(
        set_with_preloads(db, &denied, &f.owner, id, &selection, &choices, false)
            .await
            .unwrap()
            .revision,
        2
    );
    raw["skills"][0]["preload"] = json!([]);
    let (selection, choices) = preload::Choices::parse(raw).unwrap();
    let off = set_with_preloads(db, &denied, &f.owner, id, &selection, &choices, false)
        .await
        .unwrap();
    assert_eq!(off.revision, 3);
    assert_eq!(off.metadata[ID].preload_bytes, 0);
    assert!(off.metadata[ID].preload_paths.is_empty());
    assert!(denied.calls.lock().unwrap().is_empty());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn preload_repin_verifies_new_root_and_closure_carries_by_id_and_counts_utf8() {
    let f = fixture("preload_repin").await;
    let db = &f.state.db;
    let id = &f.chat.agent_id;
    let first = Registry {
        bytes: archive(&[
            ("SKILL.md", b"old"),
            ("ref.txt", b"text"),
            ("obsolete.md", b"obsolete"),
        ]),
        ..Registry::new()
    };
    let mut raw = json!({"expected_revision":0,"skills":[first.reference()]});
    raw["skills"][0]["preload"] = json!(["ref.txt", "SKILL.md", "obsolete.md"]);
    let (selection, choices) = preload::Choices::parse(raw).unwrap();
    let saved = set_with_preloads(db, &first, &f.owner, id, &selection, &choices, true)
        .await
        .unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.metadata[ID].preload_bytes, 15);
    assert_eq!(first.calls.lock().unwrap().len(), 3);
    let mut next = Registry {
        bytes: archive(&[("SKILL.md", "新".as_bytes()), ("ref.txt", b"new reference")]),
        meta: json!({"version":"2.0"}),
        ..Registry::new()
    };
    let dep = "338393f3-d528-4ce2-b197-f1b13cb8fd5b";
    let mut pin = next.reference();
    pin.version = "2.0".into();
    pin.dependencies.push(SkillPin {
        source: "ornn".into(),
        skill_id: dep.into(),
        name: "other".into(),
        version: "1.0".into(),
        sha256: pin.sha256.clone(),
    });
    let mut update = Selection {
        expected_revision: 1,
        skills: vec![pin.clone()],
    };
    assert!(set(db, &next, &f.owner, id, &update, true).await.is_err());
    next.closure
        .push(json!({"guid":dep,"name":"other","version":"1.0","skillHash":pin.sha256}));
    next.bad_hash = true;
    assert!(set(db, &next, &f.owner, id, &update, true).await.is_err());
    next.bad_hash = false;
    let updated = set(db, &next, &f.owner, id, &update, true).await.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.metadata[ID].preload_bytes, 16);
    assert_eq!(updated.metadata[ID].preload_paths, ["SKILL.md", "ref.txt"]);
    assert_eq!(
        json!(updated)["preload_drops"],
        json!([{"skill_id":ID,"paths":["obsolete.md"],"reason":"missing_file"}])
    );
    let other = Registry {
        meta: json!({"guid":dep}),
        ..Registry::new()
    };
    let mut other_pin = other.reference();
    other_pin.skill_id = dep.into();
    update.skills = vec![other_pin];
    update.expected_revision = 2;
    let replaced = set(db, &other, &f.owner, id, &update, true).await.unwrap();
    assert_eq!(replaced.metadata.len(), 1);
    assert!(replaced.metadata[dep].preload_paths.is_empty());
    assert_eq!(replaced.metadata[dep].preload_bytes, 0);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn preload_repin_reserves_disabled_pins_even_when_they_follow_the_update() {
    use crate::services::feature_flag_service as flags;
    let f = fixture("preload_budget").await;
    let db = &f.state.db;
    let id = &f.chat.agent_id;
    flags::set_platform_override(
        db,
        flags::SKILL_PIN_DISABLE_FLAG_KEY,
        &flags::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let reader = Registry::new();
    let mut old = reader.reference();
    old.version = "0.9".into();
    old.disabled = true;
    let mut other = old.clone();
    other.skill_id = uuid::Uuid::new_v4().to_string();
    other.name = "other".into();
    let meta = |size| AgentSkillMetadata {
        preload_paths: vec!["SKILL.md".into()],
        preload_bytes: size,
        ..Default::default()
    };
    let metadata = BTreeMap::from([
        (ID.to_owned(), meta(1)),
        (other.skill_id.clone(), meta(65535)),
    ]);
    db.collection::<bson::Document>(COLLECTION_NAME).update_one(doc!{"_id":id}, doc!{"$set":{"skills":bson::to_bson(&vec![old,other.clone()]).unwrap(),"skill_metadata":bson::to_bson(&metadata).unwrap()}}).await.unwrap();
    let mut pin = reader.reference();
    let mut raw = json!({"expected_revision":0,"skills":[pin,other]});
    raw["skills"][0]["preload"] = json!(["SKILL.md"]);
    let (selection, choices) = preload::Choices::parse(raw).unwrap();
    assert!(
        set_with_preloads(db, &reader, &f.owner, id, &selection, &choices, true)
            .await
            .is_err()
    );
    pin.disabled = true;
    let update = Selection {
        expected_revision: 0,
        skills: vec![pin, other.clone()],
    };
    let saved = set(db, &reader, &f.owner, id, &update, true).await.unwrap();
    assert!(saved.skills[0].disabled);
    assert_eq!(saved.metadata[&other.skill_id].preload_bytes, 65535);
    assert_eq!(saved.metadata[ID].preload_bytes, 0);
    assert!(saved.metadata[ID].preload_paths.is_empty());
    assert_eq!(
        json!(saved)["preload_drops"],
        json!([{"skill_id":ID,"paths":["SKILL.md"],"reason":"byte_limit"}])
    );
    db.drop().await.unwrap();
}
