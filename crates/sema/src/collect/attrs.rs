//! The attributes a derive reads (`comptime.derive.reads.1`): a derive function declares one
//! and its keys, `#[reads(serde(rename, omit_none))]`, and a type that derives it, a field or
//! a variant of one carries `#[serde(rename = "id", omit_none)]`, which the template asks for
//! (`comptime.template.field.4`, `comptime.template.attrs.1`).

use moddil_syntax::SyntaxNode;
use moddil_syntax::ast::{self, AstNode};

use crate::diag::{Code, Diagnostic};
use crate::items::{AdtDef, AttrUse, AttrValue, Def, KeyTy, ReadKey, Reads};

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

/// Whether `text` is a path of names, `mod::codec::date`.
fn is_path(text: &str) -> bool {
    text.split("::").all(|seg| is_name(seg.trim()))
}

/// A key's value: a string, a character, an integer (with `-`), `true` or `false`, or a path.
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
    if is_path(text) {
        return Ok(AttrValue::Path(text.replace(char::is_whitespace, "")));
    }
    Err(format!(
        "`{text}` is not a string, a character, an integer, `true`, `false` or a function's path"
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
                    format!("the value of `{key}` is a literal or a function's path: {why}"),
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

/// A key as a `#[reads]` declares it: `name`, or `name: ty` with `ty` one of `str`, `int`,
/// `bool`, `char`, `fn` and `()` (`comptime.derive.reads.3`).
fn read_key(text: &str) -> Option<ReadKey> {
    let (name, ty) = match text.split_once(':') {
        Some((name, ty)) => {
            let ty: String = ty.split_whitespace().collect();
            (name.trim(), Some(KeyTy::named(&ty)?))
        }
        None => (text, None),
    };
    is_name(name).then(|| ReadKey {
        name: name.to_string(),
        ty,
    })
}

/// What derive function `node` reads, its `#[reads(name(key, key: ty, …), …)]`: each attribute
/// and its keys. What is wrong in it goes to `ds` (E1006).
pub(super) fn reads_of(node: &SyntaxNode, ds: &mut Vec<Diagnostic>) -> Reads {
    let mut out: Reads = Vec::new();
    for attr in ast::attrs(node) {
        if !attr.is("reads") {
            continue;
        }
        let range = attr.syntax().text_range();
        let mut bad = || {
            ds.push(Diagnostic::error(
                Code::E1006,
                range,
                "`#[reads(name(key, key: ty, …))]` names an attribute this derive reads on a \
                 type, its fields and its variants, and its keys, each once, with the type of \
                 its value if it declares one: `str`, `int`, `bool`, `char`, `fn` or `()`",
            ));
        };
        let input = attr.input().map(|i| i.text().to_string());
        let Some(inner) = input.as_deref().and_then(inside) else {
            bad();
            continue;
        };
        for part in parts(inner) {
            let read = part.split_once('(').and_then(|(name, rest)| {
                let keys: Vec<ReadKey> = parts(rest.trim().strip_suffix(')')?)
                    .into_iter()
                    .map(read_key)
                    .collect::<Option<_>>()?;
                let distinct = keys
                    .iter()
                    .enumerate()
                    .all(|(i, k)| keys[..i].iter().all(|o| o.name != k.name));
                (is_name(name.trim()) && !keys.is_empty() && distinct)
                    .then(|| (name.trim().to_string(), keys))
            });
            match read {
                Some((name, keys)) if !out.iter().any(|(n, _)| *n == name) => {
                    out.push((name, keys));
                }
                _ => bad(),
            }
        }
    }
    out
}

/// How the value `v` of a key is said in a message.
fn found(v: &Option<AttrValue>) -> &'static str {
    match v {
        None => "no value",
        Some(AttrValue::Str(_)) => "a string",
        Some(AttrValue::Int(_)) => "an integer",
        Some(AttrValue::Bool(_)) => "`true` or `false`",
        Some(AttrValue::Char(_)) => "a character",
        Some(AttrValue::Path(_) | AttrValue::Fn(_)) => "a path",
    }
}

impl Collector<'_> {
    /// What derive function `f` reads.
    pub(super) fn reads(&self, f: u32) -> Reads {
        self.derivers
            .get(&f)
            .map(|(_, _, node)| reads_of(node, &mut Vec::new()))
            .unwrap_or_default()
    }

    /// Each attribute on the structs and enums `adts`, the first of them number `first`, and
    /// on their fields and variants, is one a derive of its type reads, with keys that derive
    /// declares, each with a value of the type declared for it (E1013). A function's path is
    /// resolved where it is written (`comptime.derive.reads.3`).
    pub(super) fn check_attr_uses(&mut self, first: usize, adts: &[Site]) {
        for (i, (src, module, node)) in adts.iter().enumerate() {
            let at = first + i;
            let def = &self.tree.adts[at];
            let name = def.name.clone();
            let any = !def.attrs.is_empty()
                || def
                    .variants
                    .iter()
                    .any(|v| !v.attrs.is_empty() || v.fields.iter().any(|f| !f.attrs.is_empty()));
            if !any {
                continue;
            }
            self.enter(*src, *module);
            let mut reads: Reads = Vec::new();
            for (_, names) in derive::derive_attrs(node) {
                for n in &names {
                    if let Some(f) = self.derive_fn(n) {
                        reads.extend(self.reads(f));
                    }
                }
            }
            let mut ds = Vec::new();
            // Each list is taken out to be checked, and put back with its functions resolved.
            let mut check = |this: &mut Self,
                             list: fn(&mut AdtDef, usize, usize) -> &mut Vec<AttrUse>,
                             v,
                             f| {
                let mut attrs = std::mem::take(list(&mut this.tree.adts[at], v, f));
                for a in &mut attrs {
                    this.check_attr_use(a, &name, &reads, &mut ds);
                }
                *list(&mut this.tree.adts[at], v, f) = attrs;
            };
            check(self, |d, _, _| &mut d.attrs, 0, 0);
            for v in 0..self.tree.adts[at].variants.len() {
                check(self, |d, v, _| &mut d.variants[v].attrs, v, 0);
                for f in 0..self.tree.adts[at].variants[v].fields.len() {
                    check(self, |d, v, f| &mut d.variants[v].fields[f].attrs, v, f);
                }
            }
            self.reporter.report(*src, None, ds);
        }
    }

    /// Attribute `a` of the type `name`, whose derives read `reads`: what is wrong in it goes
    /// to `ds`, and its paths become the functions they name here.
    fn check_attr_use(&self, a: &mut AttrUse, name: &str, reads: &Reads, ds: &mut Vec<Diagnostic>) {
        let keys: Vec<&ReadKey> = reads
            .iter()
            .filter(|(n, _)| *n == a.name)
            .flat_map(|(_, keys)| keys)
            .collect();
        if keys.is_empty() {
            ds.push(Diagnostic::error(
                Code::E1013,
                a.range,
                format!(
                    "no derive of `{}` reads `#[{}(…)]`: a derive function names the attributes \
                     it reads (`#[reads({}(…))]`)",
                    name, a.name, a.name
                ),
            ));
            return;
        }
        // A key whose value is not of its type is not kept: the template is not asked to read
        // what is already reported.
        let mut mistyped: Vec<String> = Vec::new();
        for (key, value) in &mut a.args {
            let declared: Vec<Option<KeyTy>> = keys
                .iter()
                .filter(|k| k.name == *key)
                .map(|k| k.ty)
                .collect();
            if declared.is_empty() {
                let mut known: Vec<&str> = Vec::new();
                for k in &keys {
                    if !known.contains(&k.name.as_str()) {
                        known.push(&k.name);
                    }
                }
                ds.push(Diagnostic::error(
                    Code::E1013,
                    a.range,
                    format!(
                        "`#[{}(…)]` has no key `{key}`: its keys are `{}`",
                        a.name,
                        known.join("`, `")
                    ),
                ));
                continue;
            }
            // Every derive of the type that declares the key says what its value is.
            let mut wrong: Option<String> = None;
            for ty in &declared {
                let is_path = matches!(value, Some(AttrValue::Path(_) | AttrValue::Fn(_)));
                let Some(ty) = ty else {
                    // No type declared: any literal, or none.
                    if is_path {
                        wrong = Some(format!(
                            "the value of `{key}` is a literal: a key that takes a function is \
                             declared so, `#[reads({}({key}: fn))]`",
                            a.name
                        ));
                    }
                    continue;
                };
                let fits = match ty {
                    KeyTy::Flag => value.is_none(),
                    KeyTy::Str => matches!(value, Some(AttrValue::Str(_))),
                    KeyTy::Int => matches!(value, Some(AttrValue::Int(_))),
                    KeyTy::Bool => matches!(value, Some(AttrValue::Bool(_))),
                    KeyTy::Char => matches!(value, Some(AttrValue::Char(_))),
                    KeyTy::Fn => is_path,
                };
                if !fits {
                    wrong = Some(format!(
                        "the value of `{key}` is {}, and this is {}",
                        ty.what(),
                        found(value)
                    ));
                }
            }
            if let Some(why) = wrong {
                ds.push(Diagnostic::error(Code::E1013, a.range, why));
                mistyped.push(key.clone());
                continue;
            }
            // A function's path means what it means here, where the attribute is written.
            if let Some(AttrValue::Path(path)) = value {
                let segs: Vec<&str> = path.split("::").collect();
                match self.tree.path(self.module, &segs) {
                    Ok((Def::Fn(f), n)) if n == segs.len() => *value = Some(AttrValue::Fn(f)),
                    Err(crate::modules::PathError::Private(..)) => {
                        ds.push(Diagnostic::error(
                            Code::E1013,
                            a.range,
                            format!("the value of `{key}`: `{path}` is private"),
                        ));
                    }
                    _ => ds.push(Diagnostic::error(
                        Code::E1013,
                        a.range,
                        format!(
                            "the value of `{key}` is the path of a function: `{path}` names \
                             none here"
                        ),
                    )),
                }
            }
        }
        a.args.retain(|(key, _)| !mistyped.contains(key));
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
