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

/// The doc comment written before `node`, an item, a field or a variant, as a template reads it
/// (`comptime.template.doc.1`): its `///` lines in order, each without its `///` and one space
/// after that, joined by line breaks; empty if it has none.
pub(super) fn doc_of(node: &SyntaxNode) -> String {
    let lines: Vec<String> = node
        .children()
        .filter(|c| c.kind() == K::OUTER_ATTR)
        .flat_map(|a| a.child_tokens().collect::<Vec<_>>())
        .filter(|t| t.kind() == K::DOC_OUTER)
        .map(|t| {
            let rest = t.text().strip_prefix("///").unwrap_or(t.text());
            rest.strip_prefix(' ')
                .unwrap_or(rest)
                .trim_end()
                .to_string()
        })
        .collect();
    lines.join("\n")
}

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

/// The segments of the path `text`, each a name and the type arguments written after it, if
/// any: `mod::codec::date`, `Vec<int>::new`, `empty::<int>`. `None` if it is no path.
fn path_parts(text: &str) -> Option<Vec<(String, Option<String>)>> {
    let mut segs: Vec<&str> = Vec::new();
    let (mut depth, mut start) = (0, 0);
    let mut before = ' ';
    for (i, c) in text.char_indices() {
        match c {
            '(' | '<' => depth += 1,
            ')' => depth -= 1,
            '>' if before != '-' => depth -= 1,
            ':' if depth == 0 && before == ':' => {
                segs.push(&text[start..i - 1]);
                start = i + 1;
            }
            _ => {}
        }
        before = c;
    }
    segs.push(&text[start..]);
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for seg in segs {
        let seg = seg.trim();
        let (name, args) = match seg.split_once('<') {
            Some((name, args)) => (name.trim(), Some(args.strip_suffix('>')?.to_string())),
            None => (seg, None),
        };
        match (name.is_empty(), args, out.last_mut()) {
            // `f::<T>`: the arguments of the name before.
            (true, Some(args), Some((_, slot @ None))) => *slot = Some(args),
            (false, args, _) if is_name(name) => out.push((name.to_string(), args)),
            _ => return None,
        }
    }
    Some(out)
}

/// The type `text` writes, as syntax: parsed as a type alias's.
fn written(text: &str) -> Option<SyntaxNode> {
    let parse = moddil_syntax::parse(&format!("type K = {text};"));
    if !parse.errors().is_empty() {
        return None;
    }
    let alias = parse.syntax().descendants_of(|k| k == K::TYPE_ITEM);
    alias
        .first()?
        .children()
        .find(|c| ast::Type::cast(c.clone()).is_some())
}

/// The type `node` writes, as `scope` names it: `None` if it names none.
fn resolved(node: &SyntaxNode, scope: &Scope) -> Option<Ty> {
    let mut ds = Vec::new();
    let t = resolve_type(&ast::Type::cast(node.clone())?, scope, &mut ds);
    (ds.is_empty() && t != Ty::Error).then_some(t)
}

/// The type arguments `text` writes between `<` and `>`, as `scope` names them.
fn type_args(text: &str, scope: &Scope) -> Option<Vec<Ty>> {
    parts(text)
        .into_iter()
        .map(|t| resolved(&written(t)?, scope))
        .collect()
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
    if let Some(segs) = path_parts(text) {
        // As it is written, but for the spaces of a path of names.
        let plain = segs.iter().all(|(_, args)| args.is_none());
        return Ok(AttrValue::Path(if plain {
            text.replace(char::is_whitespace, "")
        } else {
            text.to_string()
        }));
    }
    Err(format!(
        "`{text}` is not a string, a character, an integer, `true`, `false` or a path"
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
                    format!("the value of `{key}` is a literal or a path: {why}"),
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
/// `bool`, `char`, `fn`, `const` and `()` (`comptime.derive.reads.3`), or a function's
/// signature or a const's type (`const int`), which `shape` reads as the signature of a
/// function that gives it (`comptime.derive.reads.4`); and after it `on` and what the key is
/// written on, `type`, `field` or `variant`, or several with `|` between
/// (`comptime.derive.reads.5`).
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
                // `const T`: a const of that type.
                _ if ty.starts_with("const") && ty["const".len()..].starts_with(' ') => {
                    let of = ty["const".len()..].trim();
                    let sig = shape(&format!("fn() -> {of}"))?;
                    (name.trim(), Some(KeyTy::Const), Some(sig))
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
                 its value if it declares one: `str`, `int`, `bool`, `char`, `()`, `fn`, \
                 `const`, `type`, or a function's signature, `fn(&Self) -> int`, or a const's \
                 type, `const int`, of types this module names; and \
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
        Some(
            AttrValue::Path(_)
            | AttrValue::Fn(..)
            | AttrValue::Assoc(..)
            | AttrValue::TraitFn(..)
            | AttrValue::Type(_),
        ) => "a path",
    }
}

/// What an attribute's key names, a function or a const, to be checked once the functions'
/// signatures are known: that it is what its key takes, and has the signature the key is
/// declared with (`comptime.derive.reads.4`, `comptime.derive.reads.6`).
pub(super) struct AttrFn {
    /// The source the attribute is in, and where.
    src: Src,
    range: TextRange,
    /// The struct or enum, and the variant and the field of it the attribute is on, if it is
    /// on one.
    at: (usize, Option<usize>, Option<usize>),
    /// The attribute's name.
    attr: String,
    /// What is named.
    named: Named,
    /// The signatures declared, each for what the attribute is on.
    shapes: Vec<FnShape>,
}

/// What a key's path names where it is written.
struct Named {
    /// The key, and the path as written.
    key: String,
    path: String,
    /// The function or the const, or the type and the name of a function of it.
    target: NamedItem,
    /// The type arguments the path gives it.
    given: Option<Vec<Ty>>,
    /// Whether the key takes a const, not a function.
    konst: bool,
}

/// A function or a const, a type and the name of a function of it, or a trait and a function
/// it declares.
enum NamedItem {
    Free(u32),
    Assoc(Ty, String),
    Trait(u32, u32),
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
        let (head, effects) = match split_word(text, "with") {
            Some((head, effects)) => (head, Some(effects)),
            None => (text, None),
        };
        let scope = Scope {
            module,
            self_ty: Some(FnShape::subject()),
            ..Scope::new(&self.tree)
        };
        let resolved = |node: &SyntaxNode| resolved(node, &scope);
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
        // Its effects, as a function's `with` lists them, none of them named.
        let (fails, effects, control) = match effects {
            Some(effects) => {
                let parse = moddil_syntax::parse(&format!("fn k() with {effects} {{}}"));
                if !parse.errors().is_empty() {
                    return None;
                }
                let clause = parse.syntax().descendants_of(|k| k == K::EFFECT_CLAUSE);
                let mut ds = Vec::new();
                let (fails, _, effects, control) =
                    super::sigs::effect_clause(clause.first()?, &scope, &mut ds);
                if !ds.is_empty() || effects.iter().any(|e| e.name.is_some()) {
                    return None;
                }
                (fails, effects.into_iter().map(|e| e.ty).collect(), control)
            }
            None => (Ty::Never, Vec::new(), 0),
        };
        Some(FnShape {
            params,
            ret,
            fails,
            effects,
            control,
        })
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
                    let found = self.check_attr_use(a, (at, &own), place, &reads, &mut ds);
                    fns.extend(found.into_iter().map(|(named, shapes)| AttrFn {
                        src: *src,
                        range: a.range,
                        at: site,
                        attr: a.name.clone(),
                        named,
                        shapes: shapes.iter().map(|s| s.of(&subject)).collect(),
                    }));
                }
                *attrs_at(&mut self.tree.adts[at], site) = attrs;
            }
            self.reporter.report(*src, None, ds);
        }
        fns
    }

    /// Each of `fns`, which an attribute's key names, is what the key takes, a function or a
    /// const, with as many type arguments as the path gives it, and has the signature the key
    /// is declared with (E1013, `comptime.derive.reads.4`, `comptime.derive.reads.6`): its
    /// type parameters that the path does not give are whatever makes it so. A key whose value
    /// is refused is read as not written.
    pub(super) fn check_attr_fns(&mut self, fns: Vec<AttrFn>) {
        for a in fns {
            let Some(why) = self.attr_fn_refused(&a) else {
                continue;
            };
            let d = Diagnostic::error(
                Code::E1013,
                a.range,
                format!("the value of `{}`{why}", a.named.key),
            );
            self.reporter.report(a.src, None, vec![d]);
            if let Some(attr) = attrs_at(&mut self.tree.adts[a.at.0], a.at)
                .iter_mut()
                .find(|u| u.name == a.attr)
            {
                attr.args.retain(|(key, _)| *key != a.named.key);
            }
        }
    }

    /// Why what `a` names is not what its key takes, if it is not: what follows "the value of
    /// `key`" in the message.
    fn attr_fn_refused(&self, a: &AttrFn) -> Option<String> {
        let Named {
            path,
            target,
            given,
            konst,
            ..
        } = &a.named;
        let mut solver = crate::traits::Solver::new(&self.tree, &[]);
        // Whether it is a trait's, found for the type.
        let mut of_trait = false;
        // The function, and the type arguments of the impl it is in.
        let (func, mut args) = match target {
            NamedItem::Free(f) => (*f, Vec::new()),
            // `Trait::name`: of whatever type the key's signature makes `Self`.
            NamedItem::Trait(t, f) => {
                of_trait = true;
                let n = self.tree.traits[*t as usize].generics.params.len();
                (*f, solver.fresh_n(n))
            }
            NamedItem::Assoc(ty, name) => {
                // The type as written, what it leaves out to be inferred.
                fn open(t: &Ty, solver: &mut crate::traits::Solver) -> Ty {
                    match t {
                        Ty::Infer(Ty::HOLE) => solver.table.fresh(),
                        t => t.map(&mut |x| open(x, solver)),
                    }
                }
                let ty = open(ty, &mut solver);
                let mut found = None;
                for &i in self.tree.impls.inherent() {
                    let imp = &self.tree.impls[i as usize];
                    let named = |f: &&u32| self.tree.fns[**f as usize].name == *name;
                    let Some(&f) = imp
                        .methods
                        .iter()
                        .filter(named)
                        .find(|&&f| self.tree.fns[f as usize].self_kind.is_none())
                    else {
                        continue;
                    };
                    let saved = solver.table.clone();
                    let args = solver.fresh_n(imp.generics.params.len());
                    if solver.unify(&imp.self_ty.subst(&args), &ty) {
                        found = Some((f, args));
                        break;
                    }
                    solver.table = saved;
                }
                // Or else what a trait the type implements gives it, as `Type::name` is found
                // in code.
                let mut given_by: Vec<(u32, Vec<Ty>)> = Vec::new();
                if found.is_none() {
                    for (t, def) in self.tree.traits.iter().enumerate() {
                        let Some(&f) = def.methods.iter().find(|&&f| {
                            let sig = &self.tree.fns[f as usize];
                            sig.name == *name && sig.self_kind.is_none()
                        }) else {
                            continue;
                        };
                        let trait_args = solver.fresh_n(def.generics.params.len() - 1);
                        let trait_ref = crate::ty::TraitRef {
                            trait_: t as u32,
                            name: def.name.as_str().into(),
                            args: trait_args.clone().into(),
                        };
                        let saved = solver.table.clone();
                        let answer = solver.implements(&ty, &trait_ref);
                        solver.table = saved;
                        if answer != crate::traits::Answer::No {
                            let mut args = vec![ty.clone()];
                            args.extend(trait_args);
                            given_by.push((f, args));
                        }
                    }
                }
                let what = if *konst { "const" } else { "function" };
                match (found, given_by.len()) {
                    (Some(found), _) => found,
                    (None, 1) => {
                        of_trait = true;
                        given_by.pop().expect("one")
                    }
                    (None, 0) => {
                        return Some(format!(
                            " is the path of a {what}: `{path}` names no {what} of an impl of \
                             that type, nor one a trait gives it"
                        ));
                    }
                    (None, _) => {
                        return Some(format!(
                            " is the path of a {what}: more than one trait gives that type a \
                             `{name}`"
                        ));
                    }
                }
            }
        };
        let sig = &self.tree.fns[func as usize];
        match (konst, sig.is_const_item()) {
            (true, false) => {
                return Some(format!(" is the path of a const: `{path}` is a function"));
            }
            (false, true) => {
                return Some(format!(" is the path of a function: `{path}` is a const"));
            }
            _ => {}
        }
        let own = sig.generics.params.len() - args.len();
        match given {
            Some(given) if given.len() != own => {
                return Some(format!(
                    ": `{path}` is given {} type argument{}, and it takes {own}",
                    given.len(),
                    if given.len() == 1 { "" } else { "s" }
                ));
            }
            Some(given) => args.extend(given.iter().cloned()),
            None => args.extend(solver.fresh_n(own)),
        }
        // The function's signature for the type it is a function of: a trait's is written
        // of `Self` and its associated types, which are that type's.
        let at = |t: &Ty, solver: &mut crate::traits::Solver| {
            let t = t.subst(&args);
            if of_trait { solver.norm(&t) } else { t }
        };
        let is = FnShape {
            params: sig.params.iter().map(|p| at(&p.ty, &mut solver)).collect(),
            ret: at(&sig.ret, &mut solver),
            fails: at(&sig.fails, &mut solver),
            effects: sig.effects.iter().map(|e| at(&e.ty, &mut solver)).collect(),
            control: sig.control,
        };
        for shape in &a.shapes {
            // It has no effect the key does not declare (`comptime.derive.reads.4`).
            let fits = sig.self_kind.is_none()
                && is.control & !shape.control == 0
                && is
                    .effects
                    .iter()
                    .all(|e| shape.effects.iter().any(|d| solver.unify(e, d)))
                && is.params.len() == shape.params.len()
                && is
                    .params
                    .iter()
                    .zip(&shape.params)
                    .all(|(p, q)| solver.unify(p, q))
                && solver.unify(&is.ret, &shape.ret)
                && solver.unify(&is.fails, &shape.fails);
            // A trait's function is one of a type that has the trait.
            if fits && let NamedItem::Trait(t, _) = target {
                let def = &self.tree.traits[*t as usize];
                let n = def.generics.params.len();
                let self_ty = solver.deep(&args[0]);
                let trait_ref = crate::ty::TraitRef {
                    trait_: *t,
                    name: def.name.as_str().into(),
                    args: args[1..n].to_vec().into(),
                };
                if solver.implements(&self_ty, &trait_ref) == crate::traits::Answer::No {
                    return Some(format!(
                        ": `{self_ty}` does not implement `{}`, whose `{path}` is",
                        def.name
                    ));
                }
            }
            if fits {
                continue;
            }
            if *konst {
                return Some(format!(
                    " is a const of type `{}`: `{path}` is a `{}`",
                    shape.ret, is.ret
                ));
            }
            return Some(format!(" is a function `{shape}`: `{path}` is `{is}`"));
        }
        None
    }

    /// Attribute `a`, written on a `place` of struct or enum `adt`, the type `own`, whose
    /// derives read `reads`: what is wrong in it goes to `ds`, and its paths become what they
    /// name here. Gives each key that names a function or a const, with the signatures
    /// declared for it.
    fn check_attr_use(
        &self,
        a: &mut AttrUse,
        (adt, own): (usize, &Ty),
        place: Place,
        reads: &Reads,
        ds: &mut Vec<Diagnostic>,
    ) -> Vec<(Named, Vec<FnShape>)> {
        let mut fns = Vec::new();
        let def = &self.tree.adts[adt];
        let name = def.name.as_str();
        // What a path's types mean where the attribute is written: the type's parameters are
        // named, `Self` is the type, and a generic type's arguments may be left out.
        let scope = Scope {
            module: self.module,
            params: &def.generics.params,
            preds: &def.generics.preds,
            self_ty: Some(own.clone()),
            holes: true,
            ..Scope::new(&self.tree)
        };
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
                let is_path = matches!(value, Some(AttrValue::Path(_)));
                let Some(ty) = k.ty else {
                    // No type declared: any literal, or none.
                    if is_path {
                        wrong = Some(format!(
                            "the value of `{key}` is a literal: a key that takes a function or a \
                             const is declared so, `#[reads({}({key}: fn))]`",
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
                    KeyTy::Fn | KeyTy::Const | KeyTy::Type => is_path,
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
            // A path means what it means here, where the attribute is written.
            if let Some(AttrValue::Path(path)) = value {
                let path = path.clone();
                let path = &path;
                // A type, as it is named here, whole: a name the template gives it is one type
                // wherever it is used (`comptime.derive.reads.7`).
                if declared.iter().any(|k| k.ty == Some(KeyTy::Type)) {
                    let whole = Scope {
                        holes: false,
                        ..scope.clone()
                    };
                    match written(path).and_then(|t| resolved(&t, &whole)) {
                        Some(ty) => *value = Some(AttrValue::Type(ty)),
                        None => {
                            ds.push(Diagnostic::error(
                                Code::E1013,
                                a.range,
                                format!(
                                    "the value of `{key}` is a type, with its type arguments: \
                                     `{path}` names none here"
                                ),
                            ));
                            mistyped.push(key.clone());
                        }
                    }
                    continue;
                }
                let konst = declared.iter().any(|k| k.ty == Some(KeyTy::Const));
                let what = if konst { "a const" } else { "a function" };
                let none = || {
                    Diagnostic::error(
                        Code::E1013,
                        a.range,
                        format!(
                            "the value of `{key}` is the path of {what}: `{path}` names none here"
                        ),
                    )
                };
                let Some(segs) = path_parts(path) else {
                    ds.push(none());
                    continue;
                };
                let names: Vec<&str> = segs.iter().map(|(n, _)| n.as_str()).collect();
                let (last, before) = segs.split_last().expect("a path has a segment");
                let given = match &last.1 {
                    Some(args) => match type_args(args, &scope) {
                        Some(given) => Some(given),
                        None => {
                            ds.push(Diagnostic::error(
                                Code::E1013,
                                a.range,
                                format!("the value of `{key}`: `{path}` has type arguments that name no types here"),
                            ));
                            continue;
                        }
                    },
                    None => None,
                };
                let free = before.iter().all(|(_, args)| args.is_none());
                let target = match self.tree.path(self.module, &names) {
                    Ok((Def::Fn(f), n)) if free && n == names.len() => NamedItem::Free(f),
                    // `Trait::name`: a function the trait declares, without a `self`.
                    Ok((Def::Trait(t), n)) if free && n + 1 == names.len() => {
                        let method = self.tree.traits[t as usize]
                            .methods
                            .iter()
                            .copied()
                            .find(|&f| self.tree.fns[f as usize].name == last.0);
                        match method {
                            Some(f) => NamedItem::Trait(t, f),
                            None => {
                                ds.push(none());
                                continue;
                            }
                        }
                    }
                    Err(crate::modules::PathError::Private(..)) => {
                        ds.push(Diagnostic::error(
                            Code::E1013,
                            a.range,
                            format!("the value of `{key}`: `{path}` is private"),
                        ));
                        continue;
                    }
                    // `Type::name`: a function or a const of the type its first segments write.
                    _ if !before.is_empty() => {
                        let ty: Vec<String> = before
                            .iter()
                            .map(|(n, args)| match args {
                                Some(args) => format!("{n}<{args}>"),
                                None => n.clone(),
                            })
                            .collect();
                        match written(&ty.join("::")).and_then(|t| resolved(&t, &scope)) {
                            Some(ty) => NamedItem::Assoc(ty, last.0.clone()),
                            None => {
                                ds.push(none());
                                continue;
                            }
                        }
                    }
                    _ => {
                        ds.push(none());
                        continue;
                    }
                };
                *value = Some(match &target {
                    NamedItem::Free(f) => AttrValue::Fn(*f, given.clone()),
                    NamedItem::Assoc(ty, name) => {
                        AttrValue::Assoc(ty.clone(), name.clone(), given.clone())
                    }
                    NamedItem::Trait(t, f) => AttrValue::TraitFn(*t, *f, given.clone()),
                });
                let shapes = declared.iter().filter_map(|k| k.sig.clone()).collect();
                fns.push((
                    Named {
                        key: key.clone(),
                        path: path.clone(),
                        target,
                        given,
                        konst,
                    },
                    shapes,
                ));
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
