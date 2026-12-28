//! Resolve only at authoring time. Saved IDs are never retried as names.
use super::*;

pub(crate) struct Failure {
    pub index: usize,
    pub reason: &'static str,
    pub hint: String,
}

impl Failure {
    pub(crate) fn invalid(self, field: &str) -> AppError {
        ScopeReason::EndpointUnavailable.invalid(format!(
            "{field}[{}] {}. {}",
            self.index, self.reason, self.hint
        ))
    }
}

struct Candidate<'a> {
    id: &'a str,
    name: &'a str,
    method: &'a str,
    path: &'a str,
    alias: Option<(&'a str, &'a str)>,
}

pub(crate) fn safe_label(text: &str) -> bool {
    static INVISIBLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").expect("Unicode character categories")
    });
    !text.is_empty() && text.len() <= 256 && !INVISIBLE.is_match(text) && !team::looks_secret(text)
}

// Rank suggestions only. Exact selection below is independent of distance.
fn distance(input: &str, name: &str) -> usize {
    let mut row: Vec<_> = (0..=name.len()).collect();
    for (i, a) in input.bytes().take(256).enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, b) in name.bytes().enumerate() {
            let cost = previous + usize::from(!a.eq_ignore_ascii_case(&b));
            previous = row[j + 1];
            row[j + 1] = cost.min(row[j].min(previous) + 1);
        }
    }
    row[name.len()]
}

fn suggest(operations: &[Candidate<'_>], input: &str) -> String {
    let mut names: Vec<_> = operations
        .iter()
        .flat_map(|op| std::iter::once(op.name).chain(op.alias.map(|(_, name)| name)))
        .filter(|n| safe_label(n))
        .collect();
    names.sort_unstable();
    names.dedup();
    names.sort_by_cached_key(|n| distance(input, n));
    names.truncate(3);
    if names.is_empty() {
        return "Choose a published operation of this service.".into();
    }
    format!("Nearest names are {}.", names.join(", "))
}

fn select(operations: &[Candidate<'_>], selectors: &[String]) -> Result<Vec<String>, Failure> {
    let mut ids: Vec<String> = Vec::new();
    for (index, value) in selectors.iter().enumerate() {
        let failure = |reason, hint| Failure {
            index,
            reason,
            hint,
        };
        let mut matches: Vec<_> = operations
            .iter()
            .filter(|op| op.id == value || op.alias.is_some_and(|(id, _)| id == value))
            .collect();
        if matches.is_empty() {
            matches.extend(
                operations.iter().filter(|op| {
                    op.name == value || op.alias.is_some_and(|(_, name)| name == value)
                }),
            );
        }
        match matches.as_slice() {
            [] => return Err(failure("unknown_operation", suggest(operations, value))),
            [op] if !ids.iter().any(|id| id == op.id) => ids.push(op.id.to_owned()),
            [_] => {
                return Err(failure(
                    "duplicate_operation",
                    "Select each operation once.".into(),
                ));
            }
            _ => {
                let choices = matches
                    .iter()
                    .filter(|op| safe_label(op.id) && safe_label(op.method) && safe_label(op.path))
                    .take(4)
                    .map(|op| format!("{} ({} {})", op.id, op.method, op.path))
                    .collect::<Vec<_>>();
                let hint = if choices.is_empty() {
                    "Choose an ID from this service's full inventory.".into()
                } else {
                    format!(
                        "Choose an ID from this service, for example {}.",
                        choices.join(", ")
                    )
                };
                return Err(failure("ambiguous_operation", hint));
            }
        }
    }
    Ok(ids)
}

/// The key picker exposes stable row IDs. Workspace and grant pickers expose
/// mounted IDs. Keep one route match and one ambiguity rule for both.
pub(crate) fn inventory_ids(
    service: &McpToolService,
    rows: &[&ServiceEndpoint],
    selectors: &[String],
    key_picker: bool,
) -> Result<Vec<String>, Failure> {
    let choices = service
        .endpoints
        .iter()
        .map(|op| {
            let mut entry = Candidate {
                id: &op.endpoint_id,
                name: &op.name,
                method: &op.method,
                path: &op.path,
                alias: None,
            };
            if mcp_service::producer_operation_generation(service, op).is_none()
                && let Some(row) = mcp_service::stored_operation_for_route(op, rows.iter().copied())
            {
                if key_picker {
                    entry.alias = Some((entry.id, entry.name));
                    entry.id = &row.id;
                    entry.name = &row.name;
                } else {
                    entry.alias = Some((&row.id, &row.name));
                }
            }
            entry
        })
        .collect::<Vec<_>>();
    select(&choices, selectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_exact_unique_and_ids_win() {
        let ops = [
            Candidate {
                id: "a",
                name: "list_posts",
                method: "GET",
                path: "/posts",
                alias: Some(("row", "posts")),
            },
            Candidate {
                id: "b",
                name: "list_posts",
                method: "GET",
                path: "/drafts",
                alias: None,
            },
            Candidate {
                id: "c",
                name: "a",
                method: "GET",
                path: "/other",
                alias: None,
            },
        ];
        let error = select(&ops, &["list_posts".into()]).err().unwrap();
        assert_eq!(error.reason, "ambiguous_operation");
        assert!(error.hint.contains("a (GET /posts)") && error.hint.contains("b (GET /drafts)"));
        let wrong = select(&ops, &["LIST_POSTS".into()]).err().unwrap();
        assert_eq!(wrong.reason, "unknown_operation");
        assert!(wrong.hint.contains("list_posts") && !wrong.hint.contains("LIST_POSTS"));
        assert_eq!(select(&ops, &["a".into()]).ok().unwrap(), ["a"]);
        assert_eq!(
            select(&ops, &["row".into(), "posts".into()])
                .err()
                .unwrap()
                .reason,
            "duplicate_operation"
        );
    }
}
