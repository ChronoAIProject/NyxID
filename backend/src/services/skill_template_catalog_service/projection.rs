//! Full, positively public verification. No best-effort/capped member enrichment.
use super::{PROJECTION_SCHEMA_VERSION, reader::*};
use crate::{
    models::{catalog_skill_revision::SkillPin, skill_template_catalog::*},
    services::{
        agent_skill_service::{self as skills, OrnnReader},
        agent_skillset_service as sets, skill_outline,
    },
};
use chrono::Utc;
use futures::{StreamExt, TryStreamExt, stream};
use mongodb::Database;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn hash(value: &impl Serialize) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(value).expect("catalog values serialize"),
    ))
}
pub(super) fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn failed(reason: &'static str) -> ReadFailure {
    ReadFailure::Failed(reason)
}
fn bounded(value: &str, max: usize) -> ReadResult<()> {
    if value.chars().count() > max {
        Err(failed("too_large"))
    } else {
        Ok(())
    }
}
fn pin(item: ClosureItem) -> ReadResult<SkillPin> {
    skills::literal(&item.guid, &item.version).map_err(|_| failed("closure_invalid"))?;
    bounded(&item.name, 256)?;
    if !valid_hash(&item.skill_hash) || item.name.is_empty() {
        return Err(failed("closure_invalid"));
    }
    Ok(SkillPin {
        source: "ornn".into(),
        skill_id: item.guid,
        name: item.name,
        version: item.version,
        sha256: item.skill_hash,
    })
}
fn closure(items: Vec<ClosureItem>) -> ReadResult<(Vec<SkillPin>, Vec<String>)> {
    if items.len() > 64 {
        return Err(failed("too_large"));
    }
    let mut pins = BTreeMap::new();
    let mut direct = BTreeSet::new();
    for item in items {
        if item.depth == Some(0) {
            direct.insert(item.guid.clone());
        }
        let pin = pin(item)?;
        if let Some(old) = pins.insert(pin.skill_id.clone(), pin.clone())
            && (old.version != pin.version || old.sha256 != pin.sha256)
        {
            return Err(failed("closure_mismatch"));
        }
    }
    Ok((pins.into_values().collect(), direct.into_iter().collect()))
}

struct CheckedSkill {
    md: String,
    detail: SkillDetail,
    issues: Vec<CompatibilityIssue>,
    advisories: Vec<ToolAdvisory>,
}
async fn check_skill(reader: &impl OrnnReader, pin: &SkillPin) -> ReadResult<CheckedSkill> {
    let detail: SkillDetail = data(
        reader,
        &format!("/api/v1/skills/{}?version={}", pin.skill_id, pin.version),
    )
    .await?;
    if detail.guid != pin.skill_id
        || detail.version != pin.version
        || detail.skill_hash != pin.sha256
    {
        return Err(failed("pin_mismatch"));
    }
    match detail.is_private {
        Some(false) => (),
        Some(true) => return Err(ReadFailure::Unavailable("source_private")),
        None => return Err(failed("visibility_unverified")),
    }
    bounded(&detail.name, 256)?;
    if detail.name.trim().is_empty() {
        return Err(failed("metadata_unreadable"));
    }
    bounded(&detail.description, 1536)?;
    let raw = bytes(
        reader,
        &format!(
            "/api/v1/skills/{}/versions/{}/download",
            pin.skill_id, pin.version
        ),
    )
    .await?;
    if hex::encode(Sha256::digest(&raw)) != pin.sha256 {
        return Err(failed("hash_mismatch"));
    }
    let mut files = skills::package(&raw).map_err(|_| failed("package_invalid"))?;
    let md = String::from_utf8(files.remove("SKILL.md").ok_or(failed("package_invalid"))?)
        .map_err(|_| failed("package_invalid"))?;
    if md.trim().is_empty() {
        return Err(failed("package_invalid"));
    }
    let (issues, advisories) = compatibility(
        &pin.skill_id,
        detail.is_deprecated,
        detail.metadata.as_ref(),
        &md,
    );
    Ok(CheckedSkill {
        md,
        detail,
        issues,
        advisories,
    })
}

/// The only declarations NyxBot supports are runtime-free guidance. Named
/// package runtimes require a reviewed code change to this closed allowlist.
const SUPPORTED_RUNTIMES: &[&str] = &[];
fn declaration(value: Option<&Value>, field: &str, zip: bool) -> Result<Vec<String>, ()> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(vec![]);
    };
    let values = match value {
        Value::Array(values) if values.len() <= 64 => values.iter().collect::<Vec<_>>(),
        Value::String(_) if zip => vec![value],
        _ => return Err(()),
    };
    values
        .into_iter()
        .map(|value| {
            let value = if zip {
                value
                    .as_str()
                    .or_else(|| value.get(field).and_then(Value::as_str))
            } else {
                value.get(field).and_then(Value::as_str)
            }
            .ok_or(())?;
            if value.trim().is_empty() || value.len() > 128 {
                return Err(());
            }
            Ok(value.to_owned())
        })
        .collect()
}
fn frontmatter(md: &str) -> Result<Option<Metadata>, ()> {
    let text = md.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let Some(rest) = text.strip_prefix("---\n") else {
        return Ok(None);
    };
    let front = rest.split_once("\n---").ok_or(())?.0;
    #[derive(Deserialize)]
    struct Front {
        metadata: Option<Metadata>,
    }
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! { max_depth:16, max_documents:1, max_nodes:10_000, max_aliases:0, max_anchors:0, max_merge_keys:0 },
        duplicate_keys: serde_saphyr::options::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::options::MergeKeyPolicy::Error,
        strict_booleans:true, with_snippet:false,
    };
    serde_saphyr::from_str_with_options::<Front>(front, options)
        .map(|front| front.metadata)
        .map_err(|_| ())
}
pub(super) fn compatibility(
    id: &str,
    deprecated: bool,
    api: Option<&Metadata>,
    md: &str,
) -> (Vec<CompatibilityIssue>, Vec<ToolAdvisory>) {
    let mut codes = BTreeSet::new();
    let mut tools = BTreeSet::new();
    let mut runtimes = BTreeSet::new();
    let zip = frontmatter(md);
    if zip.is_err() {
        codes.insert("metadata_unreadable");
    }
    for metadata in [api, zip.as_ref().ok().and_then(Option::as_ref)]
        .into_iter()
        .flatten()
    {
        for (value, field, is_zip, runtime) in [
            (metadata.runtimes.as_ref(), "runtime", false, true),
            (metadata.tools.as_ref(), "tool", false, false),
            (metadata.zip_runtime.as_ref(), "runtime", true, true),
            (metadata.zip_tools.as_ref(), "tool", true, false),
        ] {
            match declaration(value, field, is_zip) {
                Ok(values) => {
                    if runtime {
                        runtimes.extend(values);
                    } else {
                        tools.extend(values);
                    }
                }
                Err(()) => {
                    codes.insert("metadata_unreadable");
                }
            }
        }
    }
    if runtimes
        .iter()
        .any(|runtime| !SUPPORTED_RUNTIMES.contains(&runtime.as_str()))
    {
        codes.insert("unsupported_runtime");
    }
    if tools.iter().any(|tool| tool.starts_with("aevatar_")) {
        codes.insert("unavailable_tool");
    }
    if deprecated {
        codes.insert("source_deprecated");
    }
    let issues = codes
        .into_iter()
        .map(|code| CompatibilityIssue {
            skill_id: id.into(),
            code: match code {
                "unsupported_runtime" => CompatibilityCode::UnsupportedRuntime,
                "unavailable_tool" => CompatibilityCode::UnavailableTool,
                "source_deprecated" => CompatibilityCode::SourceDeprecated,
                _ => CompatibilityCode::MetadataUnreadable,
            },
        })
        .collect();
    let advisories = tools
        .into_iter()
        .filter(|tool| !tool.starts_with("aevatar_"))
        .map(|tool| ToolAdvisory {
            tool,
            skill_id: id.into(),
        })
        .collect();
    (issues, advisories)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn inspect(
    db: &Database,
    reader: &impl OrnnReader,
    origin: &str,
    kind: &str,
    id: &str,
    version: &str,
    expected: Option<&SourceBinding>,
    lane: ReaderLane,
) -> ReadResult<(SourceBinding, SourceProjection)> {
    skills::literal(id, version).map_err(|_| failed("invalid_pin"))?;
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        inspect_inner(db, reader, origin, kind, id, version, expected, lane),
    )
    .await
    .unwrap_or(Err(ReadFailure::Transient("ornn_timeout")))
}

#[allow(clippy::too_many_arguments)]
async fn inspect_inner(
    db: &Database,
    reader: &impl OrnnReader,
    origin: &str,
    kind: &str,
    id: &str,
    version: &str,
    expected: Option<&SourceBinding>,
    lane: ReaderLane,
) -> ReadResult<(SourceBinding, SourceProjection)> {
    let (
        source,
        name,
        description,
        publisher_input,
        outline,
        pins,
        mut issues,
        mut advisories,
        deprecated,
    ) = if kind == "skill" {
        let detail: SkillDetail =
            data(reader, &format!("/api/v1/skills/{id}?version={version}")).await?;
        if detail.guid != id || detail.version != version
            || expected.is_some_and(|source| !matches!(source,SourceBinding::Skill {skill_id,version:pin_version,sha256,..} if skill_id==id && pin_version==version && sha256==&detail.skill_hash))
        {
            return Err(failed("pin_mismatch"));
        }
        let root = SkillPin {
            source: "ornn".into(),
            skill_id: id.into(),
            name: detail.name.clone(),
            version: version.into(),
            sha256: detail.skill_hash.clone(),
        };
        let deps: Closure = data(
            reader,
            &format!("/api/v1/skills/{id}/closure?version={version}"),
        )
        .await?;
        let (pins, _) = closure(deps.items)?;
        if pins.len() > 16 {
            return Err(failed("closure_invalid"));
        }
        if pins.iter().any(|pin| pin.skill_id == id) {
            return Err(failed("closure_mismatch"));
        }
        let checked = check_skill(reader, &root).await?;
        let outline = skill_outline::parse(&checked.md, &pins);
        let source = SourceBinding::Skill {
            skill_id: id.into(),
            name: checked.detail.name.clone(),
            version: version.into(),
            sha256: root.sha256,
        };
        let detail = checked.detail;
        (
            source,
            detail.name,
            detail.description,
            detail.publisher,
            outline,
            pins,
            checked.issues,
            checked.advisories,
            detail.is_deprecated,
        )
    } else if kind == "skillset" {
        let detail: SetDetail =
            data(reader, &format!("/api/v1/skillsets/{id}?version={version}")).await?;
        if detail.guid != id || detail.version != version {
            return Err(failed("pin_mismatch"));
        }
        match detail.member_visibility_state.as_deref() {
            Some("all-public") => (),
            Some("restricted" | "unresolvable") => {
                return Err(ReadFailure::Unavailable("source_restricted"));
            }
            _ => return Err(failed("visibility_unverified")),
        }
        bounded(&detail.instructions, 8000)?;
        let response: Closure = data(
            reader,
            &format!("/api/v1/skillsets/{id}/closure?version={version}"),
        )
        .await?;
        if response.instructions.as_deref() != Some(detail.instructions.as_str()) {
            return Err(failed("master_mismatch"));
        }
        let (pins, direct) = closure(response.items)?;
        let mut declared = detail.members.clone();
        declared.sort();
        let mut resolved = pins
            .iter()
            .filter(|pin| direct.contains(&pin.skill_id))
            .map(|pin| format!("{}@{}", pin.name, pin.version))
            .collect::<Vec<_>>();
        resolved.sort();
        if declared != resolved {
            return Err(failed("closure_mismatch"));
        }
        let canonical_detail = json!({"guid":detail.guid,"name":detail.name,"version":detail.version,"instructions":detail.instructions});
        let canonical_closure = json!({"instructions":detail.instructions,"items":pins.iter().map(|pin| json!({"guid":pin.skill_id,"name":pin.name,"version":pin.version,"skillHash":pin.sha256,"depth":if direct.contains(&pin.skill_id) {0} else {1}})).collect::<Vec<_>>()});
        let reference =
            sets::reference_from_responses(id, version, &canonical_detail, &canonical_closure)
                .map_err(|_| failed("closure_mismatch"))?;
        let direct_pins = pins
            .iter()
            .filter(|pin| direct.contains(&pin.skill_id))
            .cloned()
            .collect::<Vec<_>>();
        let (outline, _) = skill_outline::parse_skillset(&detail.instructions, &direct_pins);
        if outline.is_none() {
            return Err(failed("outline_invalid"));
        }
        let source = SourceBinding::Skillset {
            skillset_id: id.into(),
            name: detail.name.clone(),
            version: version.into(),
            digest: reference.digest,
            instructions_sha256: reference.instructions_sha256,
            direct_member_ids: direct,
        };
        let (issues, advisories) =
            compatibility(id, detail.is_deprecated, None, &detail.instructions);
        (
            source,
            detail.name,
            detail.description,
            detail.publisher,
            outline,
            pins,
            issues,
            advisories,
            detail.is_deprecated,
        )
    } else {
        return Err(failed("invalid_kind"));
    };
    if let Some(expected) = expected {
        let same = match (expected, &source) {
            (
                SourceBinding::Skill {
                    skill_id: a,
                    version: b,
                    sha256: c,
                    ..
                },
                SourceBinding::Skill {
                    skill_id: x,
                    version: y,
                    sha256: z,
                    ..
                },
            ) => (a, b, c) == (x, y, z),
            (
                SourceBinding::Skillset {
                    skillset_id: a,
                    version: b,
                    digest: c,
                    instructions_sha256: d,
                    direct_member_ids: e,
                    ..
                },
                SourceBinding::Skillset {
                    skillset_id: x,
                    version: y,
                    digest: z,
                    instructions_sha256: w,
                    direct_member_ids: v,
                    ..
                },
            ) => {
                let mut e = e.clone();
                e.sort();
                let mut v = v.clone();
                v.sort();
                (a, b, c, d) == (x, y, z, w) && e == v
            }
            _ => false,
        };
        if !same {
            return Err(failed("pin_mismatch"));
        }
    }
    bounded(&name, 256)?;
    bounded(&description, 1536)?;
    let checked = stream::iter(pins.clone().into_iter().map(|pin| async move {
        let checked = check_skill(reader, &pin).await?;
        Ok::<_, ReadFailure>((checked.issues, checked.advisories))
    }))
    .buffer_unordered(4)
    .try_collect::<Vec<_>>()
    .await?;
    for (member_issues, member_advisories) in checked {
        issues.extend(member_issues);
        advisories.extend(member_advisories);
    }
    let publisher = publisher(db, publisher_input)
        .await
        .map_err(|_| ReadFailure::Transient("publisher_lookup_unavailable"))?;
    // The versions route returns the complete version list, as in the owner
    // adapter. Do not mistake 20 rows for an undocumented paging protocol.
    let rows: Versions = data(reader, &format!("/api/v1/{}s/{id}/versions", kind)).await?;
    if rows.items.len() > 1000 {
        return Err(failed("too_large"));
    }
    let versions = rows
        .items
        .into_iter()
        .map(|row| row.version)
        .filter(|value| skills::literal(id, value).is_ok())
        .collect::<Vec<_>>();
    let semver = |version: &str| {
        version
            .split('.')
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .ok()
    };
    let latest_version = versions
        .into_iter()
        .filter(|value| semver(value) > semver(version))
        .max_by_key(|value| semver(value));
    let source_digest = match &source {
        SourceBinding::Skill { sha256, .. } => sha256.clone(),
        SourceBinding::Skillset { digest, .. } => digest.clone(),
    };
    let now = Utc::now();
    let transitive_count = pins.len().saturating_sub(match &source {
        SourceBinding::Skillset {
            direct_member_ids, ..
        } => direct_member_ids.len(),
        SourceBinding::Skill { .. } => 0,
    });
    let mut projection = SourceProjection {
        projection_schema_version: PROJECTION_SCHEMA_VERSION,
        source_origin: origin.into(),
        source_digest,
        name,
        description,
        publisher,
        outline_available: outline.is_some(),
        overview: outline.as_ref().map(|outline| outline.overview.clone()),
        approach_steps: outline
            .as_ref()
            .map(|outline| {
                outline
                    .steps
                    .iter()
                    .map(|step| ProjectedStep {
                        title: step.title.clone(),
                        text: step.text.clone(),
                        uses: step
                            .uses
                            .as_ref()
                            .map(|pin| format!("{}@{}", pin.name, pin.version)),
                        asks_you: step.asks_you,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        needs: outline.as_ref().and_then(|outline| outline.needs.clone()),
        produces: outline.and_then(|outline| outline.produces),
        transitive_count,
        members: pins
            .into_iter()
            .map(|pin| ProjectedMember {
                skill_id: pin.skill_id,
                name: pin.name,
                version: pin.version,
                sha256: pin.sha256,
            })
            .collect(),
        is_deprecated: deprecated,
        compatibility_issues: issues,
        advisory_tools: advisories,
        latest_version,
        meta_hash: String::new(),
        field_hashes: BTreeMap::new(),
        reader_lane: lane,
        verified_at: now,
        fetched_at: now,
    };
    stamp_hashes(&mut projection);
    Ok((source, projection))
}

pub(super) fn stamp_hashes(projection: &mut SourceProjection) {
    let p = &*projection;
    let fields = [
        ("name", hash(&p.name)),
        ("description", hash(&p.description)),
        ("outline", hash(&(&p.overview, &p.approach_steps))),
        ("needs_produces", hash(&(&p.needs, &p.produces))),
        ("members", hash(&p.members)),
        ("publisher", hash(&p.publisher)),
        (
            "compatibility",
            hash(&(&p.is_deprecated, &p.compatibility_issues, &p.advisory_tools)),
        ),
    ];
    projection.meta_hash = hash(&(&p.name, &p.description, &p.publisher, p.is_deprecated));
    projection.field_hashes = fields
        .into_iter()
        .map(|(key, value)| (key.into(), value))
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn yaml_flow_and_block_declarations_and_json_metadata_are_combined_fail_closed() {
        let flow = "---\nname: slot-one\nmetadata:\n  runtime: null\n  tool-list: [filesystem, shell, web-search]\n---\nGuidance.";
        let (issues, tools) = compatibility("test-skill", false, None, flow);
        assert!(
            issues.is_empty(),
            "slot one must not be metadata_unreadable"
        );
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.tool.as_str())
                .collect::<Vec<_>>(),
            ["filesystem", "shell", "web-search"]
        );
        let block = "---\nmetadata:\n  runtime:\n    - aevatar-workflow\n  tool-list:\n    - aevatar_start_workflow\n---\nStub.";
        let (issues, _) = compatibility("stub", false, None, block);
        assert!(
            issues
                .iter()
                .any(|issue| issue.code == CompatibilityCode::UnsupportedRuntime)
        );
        assert!(
            issues
                .iter()
                .any(|issue| issue.code == CompatibilityCode::UnavailableTool)
        );
        let api: Metadata = serde_json::from_value(
            json!({"runtimes":[{"runtime":"future-runtime"}],"tools":[{"tool":"aevatar_hidden"}]}),
        )
        .unwrap();
        let (issues, _) = compatibility("api", true, Some(&api), flow);
        for code in [
            CompatibilityCode::UnsupportedRuntime,
            CompatibilityCode::UnavailableTool,
            CompatibilityCode::SourceDeprecated,
        ] {
            assert!(issues.iter().any(|issue| issue.code == code));
        }
        for bad in [
            json!({"runtimes":"unknown"}),
            json!({"tools":[{"name":"not-the-tool-key"}]}),
            json!({"tools":[1]}),
        ] {
            let api: Metadata = serde_json::from_value(bad).unwrap();
            assert!(
                compatibility("bad", false, Some(&api), "Guidance")
                    .0
                    .iter()
                    .any(|issue| issue.code == CompatibilityCode::MetadataUnreadable)
            );
        }
        for md in [
            "---\nmetadata:\n  tool-list: {bad: shape}\n---\ntext",
            "---\nmetadata: [invalid]\n---\ntext",
            "---\nmetadata:\n  tool-list: &tools [shell]\n  runtime: *tools\n---\ntext",
        ] {
            assert!(
                compatibility("bad", false, None, md)
                    .0
                    .iter()
                    .any(|issue| issue.code == CompatibilityCode::MetadataUnreadable)
            );
        }
        assert!(
            compatibility("plain", false, None, "Plain guidance")
                .0
                .is_empty()
        );
    }
}
