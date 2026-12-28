//! The attributes a derive reads (`comptime.derive.reads.1`): a derive function declares one
//! and its keys, `#[reads(serde(rename, omit_none))]`, and a type that derives it, a field or
//! a variant of one carries `#[serde(rename = "id", omit_none)]`, which the template asks for
//! (`comptime.template.field.4`, `comptime.template.attrs.1`).

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::diag::{Code, Diagnostic};
use crate::items::{AdtDef, AttrUse, AttrValue, Def, FnShape, KeyTy, Place, ReadKey, Reads, Src};
use crate::resolve::{Scope, resolve_type};
use crate::ty::Ty;

use super::{Collector, Site, derive};

/// The parts of `text` between commas that are in no parentheses, angle brackets or literal.
fn parts(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0, 0);
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut before = ' ';
    for (i, c) in text.char_indices() {
        match quote {
            Some(_) if escaped => escaped = false,
            Some(_) if c == '\\' => escaped = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '(' | '<' => depth += 1,
                ')' => depth -= 1,
                // Not the `>` of `->`.
                '>' if before != '-' => depth -= 1,
                ',' if depth == 0 => {
                    out.push(&text[start..i]);
                    start = i + 1;
                }
                _ => {}
            },
        }
        before = c;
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

/// Where the word `word` is in `text`, outside any parentheses or angle brackets, with spaces
/// around it: what is before it, and what is after.
fn split_word<'a>(text: &'a str, word: &str) -> Option<(&'a str, &'a str)> {
    let mut depth = 0;
    let mut before = ' ';
    for (i, c) in text.char_indices() {
        match c {
            '(' | '<' => depth += 1,
            ')' => depth -= 1,
            '>' if before != '-' => depth -= 1,
            _ => {}
        }
        let rest = &text[i..];
        if depth == 0
            && i > 0
            && before.is_whitespace()
            && rest.starts_with(word)
            && rest[word.len()..].starts_with(char::is_whitespace)
        {
            return Some((text[..i].trim(), rest[word.len()..].trim()));
        }
        before = c;
    }
    None
}

/// A key as a `#[reads]` declares it: `name`, or `name: ty` with `ty` one of `str`, `int`,
/// `bool`, `char`, `fn` and `()` (`comptime.derive.reads.3`), or a function's signature, which
/// `shape` reads (`comptime.derive.reads.4`); and after it `on` and what the key is written
/// on, `type`, `field` or `variant`, or several with `|` between (`comptime.derive.reads.5`).
fn read_key(text: &str, shape: &mut dyn FnMut(&str) -> Option<FnShape>) -> Option<ReadKey> {
    let (text, places) = match split_word(text, "on") {
        Some((text, places)) => {
            let places: Vec<Place> = places
                .split('|')
                .map(|p| Place::named(p.trim()))
                .collect::<Option<_>>()?;
            // Each once, and `type` is already a struct and an enum.
            let distinct = places
                .iter()
                .enumerate()
                .all(|(i, p)| !places[..i].iter().any(|q| q.allows(*p) || p.allows(*q)));
            if !distinct {
                return None;
            }
            (text, Some(places))
        }
        None => (text, None),
    };
    let (name, ty, sig) = match text.split_once(':') {
        Some((name, ty)) => {
            let ty = ty.trim();
            match ty.strip_prefix("fn").map(str::trim_start) {
                Some(rest) if rest.starts_with('(') => {
                    (name.trim(), Some(KeyTy::Fn), Some(shape(ty)?))
                }
                _ => {
                    let ty: String = ty.split_whitespace().collect();
                    (name.trim(), Some(KeyTy::named(&ty)?), None)
                }
            }
        }
        None => (text, None, None),
    };
    is_name(name).then(|| ReadKey {
        name: name.to_string(),
        ty,
        sig,
        places,
    })
}

/// What derive function `node` reads, its `#[reads(name(key, key: ty, …), …)]`: each attribute
/// and its keys, a declared signature read by `shape`. What is wrong in it goes to `ds`
/// (E1006).
pub(super) fn reads_of(
    node: &SyntaxNode,
    shape: &mut dyn FnMut(&str) -> Option<FnShape>,
    ds: &mut Vec<Diagnostic>,
) -> Reads {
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
                 its value if it declares one: `str`, `int`, `bool`, `char`, `()`, `fn`, or a \
                 function's signature, `fn(&Self) -> int`, of types this module names; and \
                 what it is written on if it says, `key: ty on field | variant`, of `type`, \
                 `struct`, `enum`, `field` and `variant`",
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
                    .map(|k| read_key(k, shape))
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

/// A function an attribute's key names, to be checked against the signature the key is
/// declared with once the functions' signatures are known (`comptime.derive.reads.4`).
pub(super) struct AttrFn {
    /// The source the attribute is in, and where.
    src: Src,
    range: TextRange,
    /// The struct or enum, and the variant and the field of it the attribute is on, if it is
    /// on one.
    at: (usize, Option<usize>, Option<usize>),
    /// The attribute's name, and the key.
    attr: String,
    key: String,
    /// The path as written, and the function it names.
    path: String,
    func: u32,
    /// The signature declared, for what the attribute is on.
    shape: FnShape,
}

/// The attributes of `d` itself, of its variant `v`, or of that variant's field `f`.
fn attrs_at(d: &mut AdtDef, (_, v, f): (usize, Option<usize>, Option<usize>)) -> &mut Vec<AttrUse> {
    match (v, f) {
        (Some(v), Some(f)) => &mut d.variants[v].fields[f].attrs,
        (Some(v), None) => &mut d.variants[v].attrs,
        _ => &mut d.attrs,
    }
}

impl Collector<'_> {
    /// What derive function `f` reads.
    pub(super) fn reads(&self, f: u32) -> Reads {
        self.derivers
            .get(&f)
            .map(|(_, module, node)| {
                reads_of(
                    node,
                    &mut |text| self.fn_shape(*module, text),
                    &mut Vec::new(),
                )
            })
            .unwrap_or_default()
    }

    /// The signature `text` writes, `fn(&Self, int) -> Self with fail(E)`, its types as module
    /// `module` names them and `Self` what the key is written on
    /// (`comptime.derive.reads.4`); `None` if it is not one.
    pub(super) fn fn_shape(&self, module: u32, text: &str) -> Option<FnShape> {
        let (head, fails) = match split_word(text, "with") {
            Some((head, fails)) => (head, Some(fails)),
            None => (text, None),
        };
        let scope = Scope {
            module,
            self_ty: Some(FnShape::subject()),
            ..Scope::new(&self.tree)
        };
        // The type `text` writes: parsed as a type alias's.
        let written = |text: &str| -> Option<SyntaxNode> {
            let parse = moddil_syntax::parse(&format!("type K = {text};"));
            if !parse.errors().is_empty() {
                return None;
            }
            let alias = parse.syntax().descendants_of(|k| k == K::TYPE_ITEM);
            alias
                .first()?
                .children()
                .find(|c| ast::Type::cast(c.clone()).is_some())
        };
        let resolved = |node: &SyntaxNode| -> Option<Ty> {
            let mut ds = Vec::new();
            let t = resolve_type(&ast::Type::cast(node.clone())?, &scope, &mut ds);
            (ds.is_empty() && t != Ty::Error).then_some(t)
        };
        let node = written(head)?;
        let Some(ast::Type::Fn(_)) = ast::Type::cast(node.clone()) else {
            return None;
        };
        let params = match node.child(K::TYPE_LIST) {
            Some(list) => list
                .children()
                .filter(|c| ast::Type::cast(c.clone()).is_some())
                .map(|c| resolved(&c))
                .collect::<Option<Vec<Ty>>>()?,
            None => Vec::new(),
        };
        let ret = match node
            .children()
            .find(|c| ast::Type::cast(c.clone()).is_some())
        {
            Some(ret) => resolved(&ret)?,
            None => Ty::Unit,
        };
        let fails = match fails {
            Some(fails) => resolved(&written(inside(fails.strip_prefix("fail")?)?)?)?,
            None => Ty::Never,
        };
        Some(FnShape { params, ret, fails })
    }

    /// Each attribute on the structs and enums `adts`, the first of them number `first`, and
    /// on their fields and variants, is one a derive of its type reads, with keys that derive
    /// declares, each with a value of the type declared for it (E1013). A function's path is
    /// resolved where it is written (`comptime.derive.reads.3`); those a signature is declared
    /// for are given back, for [`Collector::check_attr_fns`].
    pub(super) fn check_attr_uses(&mut self, first: usize, adts: &[Site]) -> Vec<AttrFn> {
        let mut fns = Vec::new();
        for (i, (src, module, node)) in adts.iter().enumerate() {
            let at = first + i;
            let def = &self.tree.adts[at];
            let name = def.name.clone();
            // Where an attribute is: on the type, a variant or a field.
            let mut sites = Vec::new();
            if !def.attrs.is_empty() {
                sites.push((at, None, None));
            }
            for (v, variant) in def.variants.iter().enumerate() {
                if !variant.attrs.is_empty() {
                    sites.push((at, Some(v), None));
                }
                for (f, field) in variant.fields.iter().enumerate() {
                    if !field.attrs.is_empty() {
                        sites.push((at, Some(v), Some(f)));
                    }
                }
            }
            if sites.is_empty() {
                continue;
            }
            let own = Ty::Adt(
                at as u32,
                name.as_str().into(),
                def.generics.identity().into(),
            );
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
            for site in sites {
                let mut attrs = std::mem::take(attrs_at(&mut self.tree.adts[at], site));
                // What `Self` is in a signature: the field's type, or the type.
                let subject = match site {
                    (_, Some(v), Some(f)) => self.tree.adts[at].variants[v].fields[f].ty.clone(),
                    _ => own.clone(),
                };
                let place = match site {
                    (_, Some(_), Some(_)) => Place::Field,
                    (_, Some(_), None) => Place::Variant,
                    _ if self.tree.adts[at].is_enum => Place::Enum,
                    _ => Place::Struct,
                };
                for a in &mut attrs {
                    let found = self.check_attr_use(a, &name, place, &reads, &mut ds);
                    fns.extend(found.into_iter().map(|(key, path, func, shape)| AttrFn {
                        src: *src,
                        range: a.range,
                        at: site,
                        attr: a.name.clone(),
                        key,
                        path,
                        func,
                        shape: shape.of(&subject),
                    }));
                }
                *attrs_at(&mut self.tree.adts[at], site) = attrs;
            }
            self.reporter.report(*src, None, ds);
        }
        fns
    }

    /// Each function of `fns`, which an attribute's key names, has the signature the key is
    /// declared with (E1013, `comptime.derive.reads.4`): its own type parameters are whatever
    /// makes it so. A key whose function is refused is read as not written.
    pub(super) fn check_attr_fns(&mut self, fns: Vec<AttrFn>) {
        for a in fns {
            let sig = &self.tree.fns[a.func as usize];
            let mut solver = crate::traits::Solver::new(&self.tree, &[]);
            let args = solver.fresh_n(sig.generics.params.len());
            let is = FnShape {
                params: sig.params.iter().map(|p| p.ty.clone()).collect(),
                ret: sig.ret.clone(),
                fails: sig.fails.clone(),
            };
            let fits = sig.self_kind.is_none()
                && sig.effects.is_empty()
                && is.params.len() == a.shape.params.len()
                && is
                    .params
                    .iter()
                    .zip(&a.shape.params)
                    .all(|(p, q)| solver.unify(&p.subst(&args), q))
                && solver.unify(&is.ret.subst(&args), &a.shape.ret)
                && solver.unify(&is.fails.subst(&args), &a.shape.fails);
            if fits {
                continue;
            }
            let effects = if sig.effects.is_empty() {
                ""
            } else {
                ", with effects"
            };
            let d = Diagnostic::error(
                Code::E1013,
                a.range,
                format!(
                    "the value of `{}` is a function `{}`: `{}` is `{is}`{effects}",
                    a.key, a.shape, a.path
                ),
            );
            self.reporter.report(a.src, None, vec![d]);
            if let Some(attr) = attrs_at(&mut self.tree.adts[a.at.0], a.at)
                .iter_mut()
                .find(|u| u.name == a.attr)
            {
                attr.args.retain(|(key, _)| *key != a.key);
            }
        }
    }

    /// Attribute `a`, written on a `place` of the type `name`, whose derives read `reads`:
    /// what is wrong in it goes to `ds`, and its paths become the functions they name here. Gives each key that names a
    /// function a signature is declared for: the key, the path, the function and the signature.
    fn check_attr_use(
        &self,
        a: &mut AttrUse,
        name: &str,
        place: Place,
        reads: &Reads,
        ds: &mut Vec<Diagnostic>,
    ) -> Vec<(String, String, u32, FnShape)> {
        let mut fns = Vec::new();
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
            return fns;
        }
        // A key whose value is not of its type is not kept: the template is not asked to read
        // what is already reported.
        let mut mistyped: Vec<String> = Vec::new();
        for (key, value) in &mut a.args {
            let declared: Vec<&ReadKey> = keys.iter().filter(|k| k.name == *key).copied().collect();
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
            // Every derive of the type that declares the key says what it is written on, and
            // what its value is.
            let mut wrong: Option<String> = None;
            for k in &declared {
                if let Some(places) = &k.places
                    && !places.iter().any(|p| p.allows(place))
                {
                    wrong = Some(format!(
                        "`{key}` is a key of `#[{}(…)]` on {}, and this is {}",
                        a.name,
                        Place::any_of(places),
                        place.what()
                    ));
                    break;
                }
                let is_path = matches!(value, Some(AttrValue::Path(_) | AttrValue::Fn(_)));
                let Some(ty) = k.ty else {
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
                    Ok((Def::Fn(f), n)) if n == segs.len() => {
                        for shape in declared.iter().filter_map(|k| k.sig.as_ref()) {
                            fns.push((key.clone(), path.clone(), f, shape.clone()));
                        }
                        *value = Some(AttrValue::Fn(f));
                    }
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
        fns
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
