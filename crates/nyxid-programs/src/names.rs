use crate::{Failure, Result, limits};
use program_engine::{Data, Language, Program};
use regex::Regex;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
    time::{Duration, Instant},
};
use tree_sitter::{Node, ParseOptions, Parser};

pub(crate) fn segment(text: &str) -> String {
    static START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[$_\p{ID_Start}]$").unwrap());
    static PART: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[$_\p{ID_Continue}\u{200c}\u{200d}]$").unwrap());
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            let re = if i == 0 { &START } else { &PART };
            if re.is_match(c.encode_utf8(&mut [0; 4])) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn reserved(text: &str) -> bool {
    matches!(
        text,
        "" | "then" | "call" | "constructor" | "prototype" | "__proto__"
    )
}

#[derive(Default)]
pub struct Catalog(pub(crate) BTreeMap<String, Option<(String, String)>>);

impl Catalog {
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        let mut services = BTreeMap::<String, BTreeSet<String>>::new();
        let mut ops = BTreeMap::<(String, String), BTreeSet<String>>::new();
        for name in names {
            let Some((service, op)) = name.split_once("__") else {
                continue;
            };
            let alias = (segment(service), segment(op));
            services
                .entry(alias.0.clone())
                .or_default()
                .insert(service.into());
            ops.entry(alias).or_default().insert(name);
        }
        let mut map = BTreeMap::new();
        for ((svc, op), names) in ops {
            let unique =
                services[&svc].len() == 1 && names.len() == 1 && !reserved(&svc) && !reserved(&op);
            for name in names {
                map.insert(name, unique.then(|| (svc.clone(), op.clone())));
            }
        }
        Self(map)
    }
    pub(crate) fn bind(&self, source: String) -> Result<Program> {
        let refs = references(&source)?;
        let mut bindings = Vec::new();
        for (name, alias) in &self.0 {
            if !refs.exact.contains(name)
                && !alias.as_ref().is_some_and(|key| refs.dot.contains(key))
            {
                continue;
            }
            if name.len() > limits::NAME {
                return Err(Failure("invalid_arguments"));
            }
            bindings.push(match alias {
                Some((s, o)) => json!([name, s, o]),
                None => json!([name, null, null]),
            });
        }
        let bindings = Data::new(&json!(bindings)).map_err(|_| Failure("invalid_binding"))?;
        if bindings.len() > program_engine::Limits::CODE.input as usize {
            return Err(Failure("invalid_binding"));
        }
        Ok(Program {
            language: Language::Ts,
            source,
            bindings,
            prelude: include_str!("prelude.js").into(),
        })
    }
}

#[derive(Default)]
struct References {
    exact: BTreeSet<String>,
    dot: BTreeSet<(String, String)>,
}

fn literal(node: Node<'_>, source: &str) -> Option<String> {
    if node.kind() != "string" {
        return None;
    }
    let s = &source[node.byte_range()];
    if s.starts_with('"') {
        return serde_json::from_str(s).ok();
    }
    let s = s.strip_prefix('\'')?.strip_suffix('\'')?;
    serde_json::from_str(&format!(
        "\"{}\"",
        s.replace("\\'", "'").replace('"', "\\\"")
    ))
    .ok()
}

// Walk syntax nodes iteratively. A reference in an untaken branch still
// binds its name. Text in comments and string contents does not.
fn references(source: &str) -> Result<References> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        .map_err(|_| Failure("invalid_binding"))?;
    let started = Instant::now();
    let mut stop = |_: &tree_sitter::ParseState| started.elapsed() > Duration::from_secs(1);
    let tree = parser
        .parse_with_options(
            &mut |off, _| &source.as_bytes()[off..],
            None,
            Some(ParseOptions::new().progress_callback(&mut stop)),
        )
        .ok_or(Failure("time_limit"))?;
    let mut cursor = tree.walk();
    let mut refs = References::default();
    loop {
        let n = cursor.node();
        if n.kind() == "member_expression"
            && let Some(object) = n.child_by_field_name("object")
            && let Some(property) = n.child_by_field_name("property")
        {
            let name = &source[property.byte_range()];
            if object.kind() == "member_expression"
                && let Some(root) = object.child_by_field_name("object")
                && &source[root.byte_range()] == "nyx"
                && let Some(group) = object.child_by_field_name("property")
            {
                refs.dot
                    .insert((source[group.byte_range()].to_owned(), name.to_owned()));
            } else if name == "call"
                && &source[object.byte_range()] == "nyx"
                && let Some(call) = n.parent().filter(|p| p.kind() == "call_expression")
                && let Some(args) = call.child_by_field_name("arguments")
                && let Some(value) = args
                    .named_children(&mut args.walk())
                    .find(|c| c.kind() != "comment")
                && let Some(exact) = literal(value, source)
            {
                if exact.len() > limits::NAME {
                    return Err(Failure("invalid_arguments"));
                }
                refs.exact.insert(exact);
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok(refs);
            }
        }
    }
}
