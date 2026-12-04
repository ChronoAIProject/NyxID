//! Whether the owner's own message picks a skill card (start by reply).
//! Deterministic server-side matching: the model may only call
//! `start_skill` for the card this message picks.

/// Lower-case ASCII, and runs of hyphens, underscores and whitespace become
/// one space, so "Research to GitHub issue" matches
/// `research-to-github-issue`.
fn canonical(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut separator = false;
    for c in text.chars() {
        if c == '-' || c == '_' || c.is_whitespace() {
            separator = true;
            continue;
        }
        if separator && !out.is_empty() {
            out.push(' ');
        }
        separator = false;
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// `needle` occurs in `haystack` with a boundary on both sides: the start or
/// end of the text, or any character that is not an ASCII letter or digit
/// (so CJK text directly next to the name still matches).
fn bounded(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
    haystack.match_indices(needle).any(|(start, _)| {
        boundary(haystack[..start].chars().next_back())
            && boundary(haystack[start + needle.len()..].chars().next())
    })
}

/// The message names this skill: its Ornn name (case- and
/// separator-insensitive) or its exact GUID.
pub fn names_skill(message: &str, name: &str, skill_id: &str) -> bool {
    bounded(&canonical(message), &canonical(name)) || bounded(message, skill_id)
}

/// Replies ending in a four-digit card code answer an action card, never a
/// skill card.
pub fn carries_code(message: &str) -> bool {
    message
        .trim()
        .trim_end_matches(['.', '!', '。', '！'])
        .split_whitespace()
        .next_back()
        .is_some_and(|token| token.len() == 4 && token.bytes().all(|b| b.is_ascii_digit()))
}

const START_PHRASES: &[&str] = &["start", "start it", "run it", "开始", "开始吧", "启动"];

/// A clear yes for a skill start: the action-card reply parser's allow set
/// without a code, or a plain start phrase. `parse_reply` itself is unchanged.
pub fn clear_yes(message: &str) -> bool {
    if carries_code(message) {
        return false;
    }
    let normalized = message
        .trim()
        .trim_end_matches(['.', '!', '。', '！'])
        .trim()
        .to_lowercase();
    START_PHRASES.contains(&normalized.as_str())
        || super::super::assistant_acknowledgement_service::parse_reply(message)
            == Some((true, None))
}

/// One open card as the matcher sees it.
pub struct Candidate<'a> {
    pub card_id: &'a str,
    pub name: &'a str,
    pub skill_id: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    /// The message picks `card_id`.
    Picks,
    /// It picks another card, more than one card, or none clearly.
    Unclear,
}

/// Whether `message` picks `card_id` among `open` cards. `fresh_alone`:
/// the card is the only open card, appeared after the owner's previous
/// message, and no action card was raised or decided since that message.
pub fn choose(message: &str, card_id: &str, open: &[Candidate<'_>], fresh_alone: bool) -> Choice {
    if carries_code(message) {
        return Choice::Unclear;
    }
    let named: Vec<&Candidate<'_>> = open
        .iter()
        .filter(|c| names_skill(message, c.name, c.skill_id))
        .collect();
    match named.as_slice() {
        [only] if only.card_id == card_id => Choice::Picks,
        [] if fresh_alone && clear_yes(message) => Choice::Picks,
        _ => Choice::Unclear,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUID: &str = "6f4c1d3e-1111-4222-8333-944455556666";

    #[test]
    fn names_match_case_and_separators_with_ascii_boundaries() {
        let name = "research-to-github-issue";
        for message in [
            "start research-to-github-issue",
            "Start Research To GitHub Issue please",
            "run research_to__github  issue",
            "开始research-to-github-issue吧",
            "use (research-to-github-issue).",
        ] {
            assert!(names_skill(message, name, GUID), "{message}");
        }
        for message in [
            "start research-to-github-issues",
            "xresearch-to-github-issue",
            "research to github",
            "start it",
        ] {
            assert!(!names_skill(message, name, GUID), "{message}");
        }
        assert!(names_skill(&format!("start {GUID}"), name, GUID));
        assert!(!names_skill(
            &format!("start {}", GUID.to_uppercase()),
            "other",
            GUID
        ));
        assert!(!names_skill(&format!("start {GUID}0"), "other", GUID));
    }

    #[test]
    fn clear_yes_reuses_the_allow_set_and_start_phrases_without_codes() {
        for message in [
            "yes",
            "OK",
            "go ahead.",
            "start",
            "Start it!",
            "run it",
            "开始",
            "开始吧",
            "启动",
            "好的",
        ] {
            assert!(clear_yes(message), "{message}");
        }
        for message in ["yes 4821", "start 1234", "no", "start research", "maybe"] {
            assert!(!clear_yes(message), "{message}");
        }
    }

    #[test]
    fn choice_requires_one_named_card_or_a_fresh_lone_card() {
        let open = [
            Candidate {
                card_id: "a",
                name: "research-to-github-issue",
                skill_id: GUID,
            },
            Candidate {
                card_id: "b",
                name: "firecrawl-via-nyxid",
                skill_id: "7f4c1d3e-1111-4222-8333-944455556666",
            },
        ];
        assert_eq!(
            choose("start research to github issue", "a", &open, false),
            Choice::Picks
        );
        assert_eq!(
            choose("start research to github issue", "b", &open, false),
            Choice::Unclear
        );
        assert_eq!(
            choose(
                "research-to-github-issue or firecrawl-via-nyxid",
                "a",
                &open,
                false
            ),
            Choice::Unclear
        );
        assert_eq!(choose("yes", "a", &open, false), Choice::Unclear);
        assert_eq!(choose("yes", "a", &open[..1], true), Choice::Picks);
        assert_eq!(choose("yes", "a", &open[..1], false), Choice::Unclear);
        assert_eq!(
            choose("start research-to-github-issue 4821", "a", &open, false),
            Choice::Unclear
        );
    }
}
