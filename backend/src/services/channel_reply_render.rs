//! Render and split assistant text before any delivery attempt.
use super::{
    MAX_REPLY_PARTS, OutboundReply, SLACK_RENDERER_VERSION, TextProtocol, code_compatible_entities,
    expand_long_links, format, local_entities, render_markdown, render_markdown_impl, slack,
    slack_rich, telegram_text,
};

pub(super) fn parts(
    text: &str,
    platform: &str,
    overflow_url: &str,
    version: Option<u32>,
) -> Vec<OutboundReply> {
    let modern = version == Some(2);
    let slack_literals = version == Some(SLACK_RENDERER_VERSION);
    let protocol = TextProtocol::resolve(platform);
    let telegram = protocol.entities();
    let markdown = protocol.markdown();
    let (mut body, mut entities) = if modern {
        format::parse(text)
    } else if telegram || markdown {
        telegram_text(text)
    } else {
        (text.to_owned(), Vec::new())
    };
    let limit = protocol.limit();
    let slack_plain = protocol == TextProtocol::Slack && body.contains('`');
    let slack_plan = if slack_literals {
        slack::parse(text, true)
            .filter(|(_, spans)| spans.iter().any(|e| e["type"] == "slack_literal"))
    } else {
        None
    };
    let slack_format = slack_plan.is_some();
    let slack_plain = slack_plain && !slack_format;
    if modern {
        format::expand_links(&mut body, &mut entities, limit, platform);
    } else if let Some((display, spans)) = slack_plan {
        (body, entities) = (display, spans);
        slack_rich::omit_wholly_code_links(&mut entities);
        expand_long_links(&mut body, &mut entities, limit, true, false, true);
    } else if telegram || markdown {
        expand_long_links(
            &mut body,
            &mut entities,
            limit,
            markdown,
            slack_plain,
            false,
        );
    }
    let mut rest = body.as_str();
    let mut offset = 0;
    let mut parts = Vec::new();
    while !rest.is_empty() && parts.len() <= MAX_REPLY_PARTS {
        let mut budget = limit.budget();
        let (chunk, rendered, local, blocks) = loop {
            let whole_entity = |e: &serde_json::Value| {
                if slack_format {
                    matches!(
                        e["type"].as_str(),
                        Some("url" | "text_link" | "slack_literal")
                    )
                } else {
                    !modern || e["type"] == "url" || e["type"] == "text_link"
                }
            };
            let boundary_units = |utf16| {
                if slack_format {
                    slack::scalar_offset(rest, utf16)
                } else {
                    utf16
                }
            };
            let minimum = if telegram || modern || slack_format {
                entities
                    .iter()
                    .filter(|e| whole_entity(e))
                    .filter_map(|e| {
                        let start = e["offset"].as_u64()? as usize;
                        let size = e["length"].as_u64()? as usize;
                        let remaining = start.checked_add(size)?.checked_sub(offset)?;
                        if start > offset || (!slack_format && size > budget) {
                            return None;
                        }
                        let minimum = boundary_units(remaining);
                        (minimum <= budget).then_some(minimum)
                    })
                    .max()
                    .unwrap_or_default()
            } else {
                0
            };
            let chunk = limit.with_budget(budget).display_prefix(rest, minimum);
            let length = chunk.encode_utf16().count();
            // Keep a fitting entity whole. Oversized spans are intentionally
            // represented by independent continuation entities in each part.
            if (telegram || modern || slack_format)
                && let Some(start) = entities
                    .iter()
                    .filter(|e| whole_entity(e))
                    .filter_map(|e| {
                        let start = e["offset"].as_u64()? as usize;
                        let size = e["length"].as_u64()? as usize;
                        (start > offset
                            && start < offset + length
                            && start + size > offset + length
                            && (size <= limit.budget()
                                || (slack_format
                                    && slack::scalar_offset(rest, start + size - offset)
                                        - boundary_units(start - offset)
                                        <= limit.budget())))
                        .then_some(start)
                    })
                    .min()
            {
                budget = boundary_units(start - offset);
                continue;
            }
            let mut local = local_entities(&entities, offset, length);
            if telegram && local.len() > 100 && budget > 8 {
                budget = (budget / 2).max(8);
                continue;
            }
            let mut blocks = None;
            let mut rendered = if modern {
                format::render(chunk, &local, platform)
            } else if slack_format {
                if slack_rich::needs_block(chunk, &local) {
                    let rendered = slack_rich::render(chunk, &local);
                    blocks = Some(rendered.blocks);
                    rendered.fallback
                } else {
                    render_markdown_impl(
                        chunk,
                        &code_compatible_entities(local.clone()),
                        platform,
                        true,
                    )
                }
            } else if markdown && !slack_plain {
                render_markdown(chunk, &local, platform)
            } else {
                chunk.to_owned()
            };
            if rendered.trim().is_empty() {
                const CONTINUATION: &str = "Whitespace continuation:\n";
                let available = limit.budget() - limit.measure(CONTINUATION);
                if budget > available {
                    budget = available;
                    continue;
                }
                rendered.insert_str(0, CONTINUATION);
                for entity in &mut local {
                    entity["offset"] = (entity["offset"].as_u64().unwrap_or(0)
                        + CONTINUATION.encode_utf16().count() as u64)
                        .into();
                }
            }
            let cost = limit.measure(&rendered);
            if cost <= limit.budget() {
                break (chunk, rendered, local, blocks);
            }
            // Account for syntax repeated around clipped formatting spans.
            let next = if slack_format {
                // Estimate the display budget from the measured wire expansion.
                // Halving wastes a part when only a few markers push it over.
                (limit.measure(chunk) * limit.budget() / cost)
                    .min(budget.saturating_sub(1))
                    .max(1)
            } else {
                (budget / 2).max(1)
            };
            if next == budget {
                // Excessive nested styling can exceed the budget even for one
                // scalar. Retain the link; long/nested targets were expanded.
                let links: Vec<_> = local
                    .into_iter()
                    .filter(|e| {
                        e["type"] == "text_link" || ((modern || slack_format) && e["type"] == "url")
                    })
                    .collect();
                let rendered = if modern {
                    format::render(chunk, &links, platform)
                } else {
                    render_markdown(chunk, &links, platform)
                };
                break (chunk, rendered, links, None);
            }
            budget = next;
        };
        offset += chunk.encode_utf16().count();
        rest = &rest[chunk.len()..];
        parts.push(OutboundReply {
            text: Some(rendered),
            attachments: vec![],
            reply_to_platform_message_id: None,
            metadata: if telegram {
                Some(serde_json::json!({"entities":local,"text_format":"telegram_entities"}))
            } else if let Some(blocks) = blocks {
                Some(serde_json::json!({"mrkdwn":false,"blocks":blocks}))
            } else if slack_plain {
                Some(serde_json::json!({"mrkdwn":false}))
            } else {
                None
            },
        });
    }
    if parts.len() > MAX_REPLY_PARTS || !rest.is_empty() {
        parts.truncate(MAX_REPLY_PARTS - 1);
        let notice = format!(
            "The reply exceeds the 64-message delivery limit. The remaining text is in NyxID: {overflow_url}"
        );
        parts.push(OutboundReply {
            text: Some(limit.chunks(&notice).next().unwrap_or_default().into()),
            attachments: vec![],
            reply_to_platform_message_id: None,
            metadata: Some(if telegram { serde_json::json!({"entities":[],"text_format":"telegram_entities","text_overflow":true}) } else { serde_json::json!({"text_overflow":true}) }),
        });
    }
    if let Some(version) = version {
        for part in &mut parts {
            part.metadata.get_or_insert_with(|| serde_json::json!({}))["nyxid_text_renderer"] =
                version.into();
        }
    }
    parts
}
