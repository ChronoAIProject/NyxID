use crate::{Failure, Limits, Result};
use program_engine::{Data, Language, Program};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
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
        let mut map = BTreeMap::new();
        for name in names {
            let Some((service, op)) = name.split_once("__") else {
                map.insert(name, None);
                continue;
            };
            let alias = (segment(service), segment(op));
            services
                .entry(alias.0.clone())
                .or_default()
                .insert(service.into());
            ops.entry(alias).or_default().insert(name);
        }
        for ((svc, op), names) in ops {
            let unique = services.get(&svc).is_some_and(|owners| owners.len() == 1)
                && names.len() == 1
                && !reserved(&svc)
                && !reserved(&op);
            for name in names {
                map.insert(name, unique.then(|| (svc.clone(), op.clone())));
            }
        }
        Self(map)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum HostError {
    NoObjects,
    InvalidIdentifier,
    DuplicateObject,
    DuplicateTool,
    DirectCallConflict,
    PreludeTooLarge,
    InvalidLimit(&'static str),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoObjects => "provide at least one tool object",
            Self::InvalidIdentifier => "invalid or reserved tool object identifier",
            Self::DuplicateObject => "duplicate tool object identifier",
            Self::DuplicateTool => "more than one object owns an exact tool name",
            Self::DirectCallConflict => "catalog tool matches a direct-call prefix",
            Self::PreludeTooLarge => "host prelude exceeds 64 KiB",
            Self::InvalidLimit(field) => return write!(f, "invalid program limit {field}"),
        })
    }
}

impl std::error::Error for HostError {}

/// Optional guidance for tools that the host exposes only outside programs.
pub struct DirectCalls<'a> {
    pub prefixes: &'a [&'a str],
    pub message: &'a str,
}

/// Validated configuration for a scoped catalog. Clones share the catalog.
#[derive(Clone)]
pub struct Host {
    pub(crate) objects: Arc<BTreeMap<String, Catalog>>,
    pub(crate) limits: Arc<Limits>,
    prelude: String,
}

fn identifier(name: &str) -> bool {
    // Strict async JavaScript, the pinned realm, and the prelude's own
    // bindings. No escapes or normalization when declaring a global.
    const RESERVED: &str = "
        await break case catch class const continue debugger default delete do
        else enum export extends false finally for function if implements import
        in instanceof interface let new null package private protected public
        return static super switch this throw true try typeof var void while with
        yield arguments eval
        request console input bindings globalThis undefined NaN Infinity
        Object Array ArrayBuffer BigInt Boolean Date Error EvalError InternalError Function
        JSON Map Math Number Promise Proxy RangeError ReferenceError Reflect
        RegExp Set String Symbol SyntaxError TypeError URIError AggregateError
        WeakMap WeakSet WeakRef FinalizationRegistry SharedArrayBuffer DataView
        Int8Array Uint8Array Uint8ClampedArray Int16Array Uint16Array Int32Array
        Uint32Array Float16Array Float32Array Float64Array BigInt64Array BigUint64Array
        Iterator AsyncIterator Atomics WebAssembly Intl isNaN isFinite parseFloat
        parseInt decodeURI decodeURIComponent encodeURI encodeURIComponent escape unescape
        root exact array send name args service operation invoke group row
    ";
    !reserved(name)
        && segment(name) == name
        && !RESERVED.split_ascii_whitespace().any(|s| s == name)
}

impl Host {
    /// Use a complete scoped catalog per object. A request carries only
    /// its exact name, so ownership must be unique across all objects.
    pub fn new<'a>(
        objects: impl IntoIterator<Item = (&'a str, Catalog)>,
        limits: Limits,
        direct: Option<DirectCalls<'_>>,
    ) -> std::result::Result<Self, HostError> {
        limits.validate()?;
        let mut roots = BTreeMap::new();
        for (root, catalog) in objects {
            if !identifier(root) {
                return Err(HostError::InvalidIdentifier);
            }
            if roots.insert(root.to_owned(), catalog).is_some() {
                return Err(HostError::DuplicateObject);
            }
        }
        if roots.is_empty() {
            return Err(HostError::NoObjects);
        }
        if roots.len() > 1 {
            let mut owned = BTreeSet::new();
            for name in roots.values().flat_map(|catalog| catalog.0.keys()) {
                if !owned.insert(name) {
                    return Err(HostError::DuplicateTool);
                }
            }
        }
        let mut guard = String::new();
        if let Some(rule) = direct.filter(|r| !r.prefixes.is_empty()) {
            if roots
                .values()
                .flat_map(|catalog| catalog.0.keys())
                .any(|name| rule.prefixes.iter().any(|prefix| name.starts_with(prefix)))
            {
                return Err(HostError::DirectCallConflict);
            }
            let condition = rule
                .prefixes
                .iter()
                .map(|prefix| format!("name.startsWith({})", json!(prefix)))
                .collect::<Vec<_>>()
                .join(" || ");
            guard = format!(
                "        if (typeof name === \"string\" && ({condition}))\n            throw new TypeError({});\n",
                json!(rule.message)
            );
        }
        let mut prelude = String::new();
        for (index, root) in roots.keys().enumerate() {
            // Keep the one-object program and its three-column bindings
            // byte-identical. For several objects a fourth column selects
            // the owning root. No tool name is interpolated into source.
            let bindings = if roots.len() == 1 {
                "bindings".into()
            } else {
                format!("bindings.filter(row => row[3] === {index})")
            };
            prelude.push_str(
                &include_str!("prelude.js")
                    .replace("__BINDINGS__", &bindings)
                    .replace("__ROOT__", root)
                    .replace("/*DIRECT*/", &guard),
            );
            if prelude.len() > 64 * 1024 {
                return Err(HostError::PreludeTooLarge);
            }
        }
        Ok(Self {
            objects: roots.into(),
            limits: limits.into(),
            prelude,
        })
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn bind(&self, source: String) -> Result<Program> {
        if source.len() > self.limits.source {
            return Err(Failure("invalid_input"));
        }
        let mut refs = self
            .objects
            .keys()
            .map(|name| (name.as_str(), References::default()))
            .collect();
        references(&source, &mut refs, self.limits.name)?;
        let mut bindings = Vec::new();
        for (index, (root, catalog)) in self.objects.iter().enumerate() {
            let refs = refs.get(root.as_str()).ok_or(Failure("invalid_binding"))?;
            for (name, alias) in &catalog.0 {
                if !refs.exact.contains(name)
                    && !alias.as_ref().is_some_and(|key| refs.dot.contains(key))
                {
                    continue;
                }
                if name.len() > self.limits.name {
                    return Err(Failure("invalid_arguments"));
                }
                let mut row = match alias {
                    Some((s, o)) => vec![json!(name), json!(s), json!(o)],
                    None => vec![json!(name), Value::Null, Value::Null],
                };
                if self.objects.len() > 1 {
                    row.push(json!(index));
                }
                bindings.push(row);
            }
        }
        let bindings = Data::new(&json!(bindings)).map_err(|_| Failure("invalid_binding"))?;
        if bindings.len() > program_engine::Limits::CODE.input as usize {
            return Err(Failure("invalid_binding"));
        }
        Ok(Program {
            language: Language::Ts,
            source,
            bindings,
            prelude: self.prelude.clone(),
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
fn references(source: &str, roots: &mut BTreeMap<&str, References>, max_name: usize) -> Result<()> {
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
    loop {
        let n = cursor.node();
        if n.kind() == "member_expression"
            && let Some(object) = n.child_by_field_name("object")
            && let Some(property) = n.child_by_field_name("property")
        {
            let name = &source[property.byte_range()];
            if object.kind() == "member_expression"
                && let Some(root) = object.child_by_field_name("object")
                && let Some(refs) = roots.get_mut(&source[root.byte_range()])
                && let Some(group) = object.child_by_field_name("property")
            {
                refs.dot
                    .insert((source[group.byte_range()].to_owned(), name.to_owned()));
            } else if name == "call"
                && let Some(refs) = roots.get_mut(&source[object.byte_range()])
                && let Some(call) = n.parent().filter(|p| p.kind() == "call_expression")
                && let Some(args) = call.child_by_field_name("arguments")
                && let Some(value) = args
                    .named_children(&mut args.walk())
                    .find(|c| c.kind() != "comment")
                && let Some(exact) = literal(value, source)
            {
                if exact.len() > max_name {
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
                return Ok(());
            }
        }
    }
}
