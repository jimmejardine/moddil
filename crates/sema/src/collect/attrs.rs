//! The attributes a derive reads (`comptime.derive.reads.1`): a derive function declares one
//! and its keys, `#[reads(serde(rename, omit_none))]`, and a type that derives it, a field or
//! a variant of one carries `#[serde(rename = "id", omit_none)]`, which the template asks for
//! (`comptime.template.field.4`, `comptime.template.attrs.1`).

use moddil_syntax::SyntaxNode;
use moddil_syntax::ast::{self, AstNode};

use crate::diag::{Code, Diagnostic};
use crate::items::{AttrUse, AttrValue};

use super::{Collector, Site, derive};

/// The parts of `text` between commas that are in no parentheses or literal.
fn parts(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0, 0);
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        match quote {
            Some(_) if escaped => escaped = false,
            Some(_) if c == '\\' => escaped = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(&text[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
    }
    out.push(&text[start..]);
    out.into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

/// What is in the parentheses of `text`, `(…)`.
fn inside(text: &str) -> Option<&str> {
    text.trim().strip_prefix('(')?.strip_suffix(')')
}

fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

/// A key's value: a string, a character, an integer (with `-`), `true` or `false`.
fn value(text: &str) -> Result<AttrValue, String> {
    match text {
        "true" => return Ok(AttrValue::Bool(true)),
        "false" => return Ok(AttrValue::Bool(false)),
        _ => {}
    }
    if text.starts_with('"') {
        return crate::lower::text::string_value(text).map(AttrValue::Str);
    }
    if text.starts_with('\'') {
        return crate::lower::text::char_value(text).map(AttrValue::Char);
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest.trim()),
        None => (false, text),
    };
    if let Some(v) = ast::int_value(digits) {
        return i64::try_from(v)
            .map(|v| AttrValue::Int(if negative { -v } else { v }))
            .map_err(|_| format!("`{text}` does not fit in `int`"));
    }
    Err(format!(
        "`{text}` is not a string, a character, an integer, `true` or `false`"
    ))
}

/// The attribute `attr` on a type, a field or a variant, if it is written as one a derive reads:
/// a name and its keys in parentheses. What is wrong in it goes to `ds` (E1013).
pub(super) fn attr_use(attr: &ast::Attr, ds: &mut Vec<Diagnostic>) -> Option<AttrUse> {
    let [name] = attr.path().try_into().ok()?;
    let input = attr.input()?.text().to_string();
    let inner = inside(&input)?;
    let range = attr.syntax().text_range();
    let mut args: Vec<(String, Option<AttrValue>)> = Vec::new();
    for part in parts(inner) {
        let (key, given) = match part.split_once('=') {
            Some((k, v)) => (k.trim(), Some(v.trim())),
            None => (part, None),
        };
        if !is_name(key) {
            ds.push(Diagnostic::error(
                Code::E1013,
                range,
                format!("`{part}` is not a key, or a key and its value (`key = \"…\"`)"),
            ));
            continue;
        }
        if args.iter().any(|(k, _)| k == key) {
            ds.push(Diagnostic::error(
                Code::E1013,
                range,
                format!("`{key}` is given twice"),
            ));
            continue;
        }
        let v = match given.map(value) {
            None => None,
            Some(Ok(v)) => Some(v),
            Some(Err(why)) => {
                ds.push(Diagnostic::error(
                    Code::E1013,
                    range,
                    format!("the value of `{key}` is a literal: {why}"),
                ));
                continue;
            }
        };
        args.push((key.to_string(), v));
    }
    Some(AttrUse { name, range, args })
}

/// The attributes written on `node`, a field or a variant, for a derive to read: those that
/// are not `own` (the compiler's: `default`, `deprecated`). One written another way is
/// reported.
pub(super) fn attr_uses(node: &SyntaxNode, own: &[&str], ds: &mut Vec<Diagnostic>) -> Vec<AttrUse> {
    let mut out = Vec::new();
    for attr in ast::attrs(node) {
        if own.iter().any(|n| attr.is(n) && attr.input().is_none()) {
            continue;
        }
        match attr_use(&attr, ds) {
            Some(a) if out.iter().any(|b: &AttrUse| b.name == a.name) => {
                ds.push(Diagnostic::error(
                    Code::E1013,
                    a.range,
                    format!("`#[{}(…)]` is written twice: its keys go in one", a.name),
                ));
            }
            Some(a) => out.push(a),
            None => ds.push(not_read(&attr)),
        }
    }
    out
}

/// What derive function `node` reads, its `#[reads(name(key, …), …)]`: each attribute and its
/// keys. What is wrong in it goes to `ds` (E1006).
pub(super) fn reads_of(node: &SyntaxNode, ds: &mut Vec<Diagnostic>) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for attr in ast::attrs(node) {
        if !attr.is("reads") {
            continue;
        }
        let range = attr.syntax().text_range();
        let mut bad = || {
            ds.push(Diagnostic::error(
                Code::E1006,
                range,
                "`#[reads(name(key, …))]` names an attribute this derive reads on a type, its \
                 fields and its variants, and its keys",
            ));
        };
        let input = attr.input().map(|i| i.text().to_string());
        let Some(inner) = input.as_deref().and_then(inside) else {
            bad();
            continue;
        };
        for part in parts(inner) {
            let read = part.split_once('(').and_then(|(name, rest)| {
                let keys = parts(rest.trim().strip_suffix(')')?);
                (is_name(name.trim()) && !keys.is_empty() && keys.iter().all(|k| is_name(k)))
                    .then(|| (name.trim().to_string(), keys))
            });
            match read {
                Some((name, keys)) if !out.iter().any(|(n, _)| *n == name) => {
                    out.push((name, keys.into_iter().map(str::to_string).collect()));
                }
                _ => bad(),
            }
        }
    }
    out
}

impl Collector<'_> {
    /// What derive function `f` reads.
    pub(super) fn reads(&self, f: u32) -> Vec<(String, Vec<String>)> {
        self.derivers
            .get(&f)
            .map(|(_, _, node)| reads_of(node, &mut Vec::new()))
            .unwrap_or_default()
    }

    /// Each attribute on the structs and enums `adts`, the first of them number `first`, and
    /// on their fields and variants, is one a derive of its type reads, with keys that derive
    /// declares (E1013).
    pub(super) fn check_attr_uses(&mut self, first: usize, adts: &[Site]) {
        for (i, (src, module, node)) in adts.iter().enumerate() {
            let def = &self.tree.adts[first + i];
            let name = def.name.clone();
            let uses: Vec<AttrUse> = def
                .attrs
                .iter()
                .chain(
                    def.variants
                        .iter()
                        .flat_map(|v| v.attrs.iter().chain(v.fields.iter().flat_map(|f| &f.attrs))),
                )
                .cloned()
                .collect();
            if uses.is_empty() {
                continue;
            }
            self.enter(*src, *module);
            let mut reads: Vec<(String, Vec<String>)> = Vec::new();
            for (_, names) in derive::derive_attrs(node) {
                for n in &names {
                    if let Some(f) = self.derive_fn(n) {
                        reads.extend(self.reads(f));
                    }
                }
            }
            let mut ds = Vec::new();
            for a in uses {
                let keys: Vec<&String> = reads
                    .iter()
                    .filter(|(n, _)| *n == a.name)
                    .flat_map(|(_, keys)| keys)
                    .collect();
                if keys.is_empty() {
                    ds.push(Diagnostic::error(
                        Code::E1013,
                        a.range,
                        format!(
                            "no derive of `{}` reads `#[{}(…)]`: a derive function names the \
                             attributes it reads (`#[reads({}(…))]`)",
                            name, a.name, a.name
                        ),
                    ));
                    continue;
                }
                for (key, _) in &a.args {
                    if !keys.contains(&key) {
                        let known: Vec<&str> = keys.iter().map(|k| k.as_str()).collect();
                        ds.push(Diagnostic::error(
                            Code::E1013,
                            a.range,
                            format!(
                                "`#[{}(…)]` has no key `{key}`: its keys are `{}`",
                                a.name,
                                known.join("`, `")
                            ),
                        ));
                    }
                }
            }
            self.reporter.report(*src, None, ds);
        }
    }
}

/// The error for an attribute on a field or a variant that is written as none it may have.
pub(super) fn not_read(attr: &ast::Attr) -> Diagnostic {
    Diagnostic::error(
        Code::E1013,
        attr.syntax().text_range(),
        "an attribute here is `#[default]`, `#[deprecated]` on a field, or one a derive of the \
         type reads, written with its keys: `#[name(key = \"…\", flag)]`",
    )
}
