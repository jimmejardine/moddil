//! Derives: `#[derive(Clone, PartialEq, …)]` on a struct or enum expands to impls, which are
//! then checked and compiled like any other code (`values.md`: Explicit derives). Most are
//! empty here: their methods come from their trait's template, the prelude's
//! `derives.moddil` for the built-in derives (`attr.derive.1`), when the impl is collected.
//! `Copy`, `Eq` and a `Copy` type's `*self` clone are written here, as are a wrapped function's
//! `Args` impls (`struct_impl`).
//!
//! Derived source is in the module of what it is written for, and its names mean what they do
//! there. So what the program wrote (a type's name, an invariant, a parameter's type) is copied
//! as it is, and what the compiler names of the prelude is named from the prelude's module
//! ([`of_prelude`]), which nothing the module declares shadows.

use crate::FileId;
use moddil_cast::Fit;
use std::sync::{Arc, LazyLock};

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{PRELUDE_ROOT, SyntaxKind as K, SyntaxNode, TextRange};

use crate::items::{LangTrait, Src};
use crate::ty::{Num, Ty};

/// The traits that can be derived.
pub(crate) const DERIVABLE: &[LangTrait] = &[
    LangTrait::Copy,
    LangTrait::Clone,
    LangTrait::PartialEq,
    LangTrait::Eq,
    LangTrait::PartialOrd,
    LangTrait::Ord,
    LangTrait::Hash,
    LangTrait::Debug,
    LangTrait::Default,
];

/// Whether `name` is a trait the compiler derives itself (`attr.derive.1`).
pub(crate) fn derivable(name: &str) -> bool {
    DERIVABLE.iter().any(|key| key.name() == name)
}

/// The derived source: the impls derived for structs and enums and the other items the compiler
/// writes for a program, as Moddil source, with where each one comes from. The prelude's come
/// first ([`prelude`]), the same text in every program, then the program's.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Expansion {
    /// The source text: one item per line.
    pub text: String,
    /// For each impl, in order: its range in `text`, and the source and range of the `derive`
    /// attribute it comes from.
    pub origins: Vec<(TextRange, Src, TextRange)>,
    /// The ranges of the items whose names are declared: a component's client and `serve`
    /// (`dist.remote.1`). Other derived items are named only for the compiler's own use.
    pub named: Vec<TextRange>,
    /// The ranges of the items a component's code is (`dist.remote.1`): kept, though they are
    /// impls no derive wrote.
    pub components: Vec<TextRange>,
}

/// The prelude's item `name`, as derived source names it: by its path from the prelude's
/// module.
pub(crate) fn of_prelude(name: &str) -> String {
    format!("{PRELUDE_ROOT}::{name}")
}

/// The trait `#[derive(path)]` names, as derived source names it: the prelude's for a built-in
/// derive (`attr.derive.1`), and otherwise the trait `path` names where the attribute is.
fn trait_of_derive(path: &str) -> String {
    if derivable(path) {
        of_prelude(path)
    } else {
        path.to_string()
    }
}

/// The name of the hidden `type` item a refinement written in a type at `range` of its file is
/// (`refine.inline.1`).
pub(crate) fn inline_refinement_name(range: TextRange) -> String {
    format!("__Refined_{}_{}", range.start, range.end)
}

/// Why the refinement `node`, written in a type, cannot be one, if it names `Self` or a parameter
/// of an item it is in (`refine.inline.1`): its hidden `type` item has no parameters, so such a
/// one has no item. Where the name is, and what to write instead.
pub(crate) fn inline_refinement_refused(node: &SyntaxNode) -> Option<(TextRange, String)> {
    let params: Vec<SyntaxNode> = node
        .ancestors()
        .filter_map(|n| n.child(K::GENERIC_PARAMS))
        .flat_map(|g| g.children().collect::<Vec<_>>())
        .collect();
    (node.descendants_of(|k| k == K::PATH_SEGMENT).into_iter()).find_map(|s| {
        // A path's first name only: the others are found in what it names.
        if s.parent()?.children().next().as_ref() != Some(&s) {
            return None;
        }
        let name = s
            .child_tokens()
            .find(|t| t.kind() == K::IDENT || t.kind().is_keyword())?;
        let (at, name) = (name.text_range(), name.text());
        let (param, base) = if name == "Self" {
            ("T".to_string(), "Vec<T>".to_string())
        } else {
            let p = params.iter().find(|p| name_of(p) == name)?;
            match p.kind() {
                K::TYPE_PARAM => (name.to_string(), format!("Vec<{name}>")),
                _ => (p.text().to_string().trim().to_string(), "…".to_string()),
            }
        };
        let why = format!(
            "a refinement written in a type cannot name `{name}`: declare it with a name, \
             `type Full<{param}> = {base} where …;`, and write `Full<{name}>`"
        );
        Some((at, why))
    })
}

/// A struct's or variant's fields, as a derive sees them.
struct Variant {
    /// How it is written in a pattern or expression: `Point`, `Shape::Circle`.
    path: String,
    /// How `Debug` shows it: its path, but for a wrapped function's `f::Args`.
    shown: String,
    /// The fields' names (empty for positional fields).
    fields: Vec<String>,
    /// Whether the fields are named.
    named: bool,
    /// Whether it has no fields at all (`Colour::Red`, `struct Marker;`).
    unit: bool,
}

/// The traits each `derive(…)` attribute on `node` names, with the attribute's range: each by
/// its path as written, without spaces (`Clone`, `mod::codec::Encode`).
pub(crate) fn derive_attrs(node: &SyntaxNode) -> Vec<(TextRange, Vec<String>)> {
    ast::attrs(node)
        .into_iter()
        .filter(|a| a.is("derive"))
        .map(|a| {
            let tokens: Vec<_> = a
                .input()
                .map(|i| i.child_tokens().filter(|t| !t.kind().is_trivia()).collect())
                .unwrap_or_default();
            // The input is `(`, the paths with commas between them, and `)`.
            let inner = tokens.get(1..tokens.len().max(2) - 1).unwrap_or_default();
            let paths = inner
                .split(|t| t.kind() == K::COMMA)
                .map(|path| path.iter().map(|t| t.text()).collect::<String>())
                .filter(|path| !path.is_empty())
                .collect();
            (a.syntax().text_range(), paths)
        })
        .collect()
}

/// The types `#[derive_for(…)]` on derive function `node` lists (`comptime.derive.for.1`), with
/// the attribute's range.
pub(crate) fn derive_for_attr(node: &SyntaxNode) -> Option<(TextRange, Vec<String>)> {
    let a = ast::attrs(node).into_iter().find(|a| a.is("derive_for"))?;
    let input = a.input().map(|i| i.text().to_string()).unwrap_or_default();
    let input = input.trim();
    let inner = input
        .strip_prefix('(')
        .and_then(|i| i.strip_suffix(')'))
        .unwrap_or(input);
    let types = inner
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    Some((a.syntax().text_range(), types))
}

/// The types one entry of `#[derive_for(…)]` stands for, each with the impl's generic
/// parameters (`<A: Tr, B: Tr>`, or nothing): a built-in type's name, or `tuples(m..=n)`, the
/// tuples of `m` to `n` elements `A`, `B`, …, each bounded by trait `tr`, if there is one.
/// (`odd_ints`, `odd_signed` and `odd_unsigned` stand for what a program names: [`OddTemplate`].)
fn for_types(entry: &str, tr: Option<&str>) -> Vec<(String, String)> {
    let sizes = entry
        .strip_prefix("tuples(")
        .and_then(|r| r.strip_suffix(')'))
        .and_then(|r| r.split_once("..="))
        .and_then(|(m, n)| {
            Some((
                m.trim().parse::<usize>().ok()?,
                n.trim().parse::<usize>().ok()?,
            ))
        });
    let Some((m, n)) = sizes else {
        return vec![(String::new(), entry.to_string())];
    };
    const NAMES: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    (m.max(2)..=n.min(NAMES.len()))
        .map(|k| {
            let names: Vec<String> = NAMES[..k]
                .iter()
                .map(|c| (*c as char).to_string())
                .collect();
            let bounds: Vec<String> = (names.iter())
                .map(|p| tr.map_or_else(|| p.clone(), |tr| format!("{p}: {tr}")))
                .collect();
            (
                format!("<{}>", bounds.join(", ")),
                format!("({})", names.join(", ")),
            )
        })
        .collect()
}

/// The `#[repr(packed)]` structs of the program's files (`num.packed.1`): each one's file,
/// attribute, name, and the integer type as wide as its fields, found by their names (an
/// integer's width, a `bool`'s 1, another packed struct's, by its name).
fn packed_structs(items: &[(FileId, SyntaxNode)]) -> Vec<(FileId, TextRange, String, String)> {
    let mut structs: Vec<(FileId, TextRange, String, Vec<String>)> = Vec::new();
    for (file, node) in items {
        // A generic one is refused where it is collected (E0231).
        if node.kind() != K::STRUCT_ITEM || node.child(K::GENERIC_PARAMS).is_some() {
            continue;
        }
        let attr = ast::attrs(node).into_iter().find(|a| {
            a.is("repr")
                && a.input()
                    .is_some_and(|i| i.text().replace(char::is_whitespace, "") == "(packed)")
        });
        let Some(attr) = attr else { continue };
        let fields = node
            .child(K::STRUCT_BODY)
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
            .filter(|f| f.kind() == K::FIELD)
            .filter_map(|f| f.children().find_map(ast::Type::cast))
            .map(|t| t.syntax().text().to_string().trim().to_string())
            .collect();
        structs.push((*file, attr.syntax().text_range(), name_of(node), fields));
    }
    fn width(t: &str, structs: &[(FileId, TextRange, String, Vec<String>)], depth: u32) -> u32 {
        let last = t.rsplit("::").next().unwrap_or(t);
        match Ty::primitive(last) {
            Some(Ty::Int) => 64,
            Some(Ty::Bool) => 1,
            Some(Ty::Num(n)) => n.bits(),
            None if depth < 16 => structs.iter().find(|s| s.2 == last).map_or(0, |s| {
                s.3.iter().map(|f| width(f, structs, depth + 1)).sum()
            }),
            _ => 0,
        }
    }
    structs
        .iter()
        .map(|(file, range, name, fields)| {
            let w: u32 = fields.iter().map(|f| width(f, &structs, 0)).sum();
            let w = w.clamp(1, 128);
            let bits = match w {
                8 | 16 | 32 | 64 | 128 => format!("u{w}"),
                w => Num::odd(false, w.fit::<u8>())
                    .map_or("u128".to_string(), |n| n.name().to_string()),
            };
            (*file, *range, name.clone(), bits)
        })
        .collect()
}

/// The integers of odd widths (`num.types.3`) the program's files name, each once, in order:
/// the prelude makes their impls (`#[derive_for(odd_ints)]`) only for them.
fn odd_widths(items: &[(FileId, SyntaxNode)]) -> Vec<Num> {
    let mut found = std::collections::BTreeSet::new();
    for (_, node) in items {
        for t in node.tokens() {
            if t.kind() == K::IDENT
                && let Some(n) = Num::from_name(t.text())
                && n.is_odd()
            {
                found.insert(n);
            }
        }
    }
    found.into_iter().collect()
}

/// A derive function's template, as its impls are written from it: read once from the
/// function, whatever the number of types it is derived for.
struct Template {
    /// The trait its `-> Impl<Tr>` names; `None` for an impl of the type's own methods
    /// (`-> Impl`).
    trait_: Option<String>,
    /// The template's associated types (`type Output = t;`), each followed by a space: their
    /// tokens, `None` where the function's parameter stands for the type.
    assoc: Vec<Option<String>>,
}

impl Template {
    /// The template of derive function `node`, if its result names a trait.
    fn of(node: &SyntaxNode) -> Option<Template> {
        let trait_ = impl_trait(node)?;
        let trait_ = (!trait_.is_empty()).then_some(trait_);
        let var = ast::FnItem::cast(node.clone())
            .and_then(|f| f.params())
            .and_then(|l| l.params().next())
            .and_then(|p| p.pat())
            .map(|p| p.syntax().text().trim().to_string())
            .unwrap_or_default();
        let mut assoc = Vec::new();
        let template = node
            .child(K::BLOCK)
            .and_then(|b| b.descendants_of(|k| k == K::IMPL_ITEM).into_iter().next());
        for m in template
            .and_then(|t| t.child(K::IMPL_BODY))
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
            .filter(|m| m.kind() == K::ASSOC_TYPE)
        {
            for t in m.tokens() {
                let stands = t.kind() == K::IDENT && t.text() == var;
                assoc.push((!stands).then(|| t.text().to_string()));
            }
            assoc.push(Some(" ".to_string()));
        }
        Some(Template { trait_, assoc })
    }

    /// The impl of the trait the template makes for type `ty`, with the impl's generic
    /// parameters `params`: empty but for its associated types, the function's parameter
    /// replaced by `ty`, its methods being the template's, collected from the template itself.
    fn impl_for(&self, params: &str, ty: &str) -> String {
        let assoc: String = self
            .assoc
            .iter()
            .map(|piece| piece.as_deref().unwrap_or(ty))
            .collect();
        match &self.trait_ {
            Some(tr) => format!("impl{params} {tr} for {ty} {{ {assoc}}}"),
            None => format!("impl{params} {ty} {{ }}"),
        }
    }

    /// The impls the template makes for `entry` of its `#[derive_for(…)]`, put in `out` as
    /// made by the attribute, `attr` of `src`.
    fn impls_for(&self, entry: &str, src: Src, attr: TextRange, out: &mut Expansion) {
        for (params, ty) in for_types(entry, self.trait_.as_deref()) {
            out.push(&self.impl_for(&params, &ty), src, attr);
        }
    }
}

/// The trait a derive function's `-> Impl<Tr>` names: empty text for `-> Impl`, the type's own
/// methods. `None` if its result is neither.
pub(crate) fn impl_trait(node: &SyntaxNode) -> Option<String> {
    let ret = ast::FnItem::cast(node.clone())?.ret_type()?;
    let text = ret.syntax().text().to_string();
    let text = text.trim_start_matches("->").trim();
    if text == "Impl" {
        return Some(String::new());
    }
    let inner = text.strip_prefix("Impl<")?.strip_suffix('>')?;
    Some(inner.trim().to_string())
}

/// Whether `entry` of a `#[derive_for(…)]` stands for the integers of odd widths a program
/// names: the prelude's alone, whose impls are made for each program.
pub(crate) fn is_odd_entry(entry: &str) -> bool {
    matches!(entry, "odd_ints" | "odd_signed" | "odd_unsigned")
}

fn name_of(node: &SyntaxNode) -> String {
    ast::name(node).map(|n| n.text()).unwrap_or_default()
}

/// Whether a variant is marked `#[default]`.
pub(crate) fn is_default(node: &SyntaxNode) -> bool {
    ast::attrs(node).iter().any(|a| a.is("default"))
}

impl Variant {
    /// A pattern binding each field to `prefix0`, `prefix1`, …: `Shape::Circle(a0)`.
    fn bind(&self, prefix: &str) -> String {
        if self.unit {
            return self.path.clone();
        }
        let names: Vec<String> = (0..self.fields.len())
            .map(|i| format!("{prefix}{i}"))
            .collect();
        self.build(&names)
    }

    /// The struct or variant built (or matched) from one expression per field.
    fn build(&self, values: &[String]) -> String {
        if self.unit {
            return self.path.clone();
        }
        if self.named {
            let fields: Vec<String> = self
                .fields
                .iter()
                .zip(values)
                .map(|(f, v)| format!("{f}: {v}"))
                .collect();
            format!("{} {{ {} }}", self.path, fields.join(", "))
        } else {
            format!("{}({})", self.path, values.join(", "))
        }
    }
}

impl Expansion {
    /// Appends `item`, which comes from `at` in `src`, on a line of its own: where it is.
    pub(crate) fn push(&mut self, item: &str, src: Src, at: TextRange) -> TextRange {
        let start = self.text.len().fit::<u32>();
        self.text.push_str(item);
        let range = TextRange::new(start, self.text.len().fit::<u32>());
        self.text.push('\n');
        self.origins.push((range, src, at));
        range
    }
}

/// What the prelude's own items expand to, the same in every program: the derived source
/// starts with it.
pub(crate) fn prelude() -> &'static Expansion {
    &PRELUDE.expansion
}

/// The prelude's expansion, made once a process.
static PRELUDE: LazyLock<Prelude> = LazyLock::new(|| {
    let mut prelude = Prelude {
        expansion: Expansion::default(),
        odd: Vec::new(),
    };
    for node in crate::collect::prelude_parse().syntax().children() {
        // A derive function's `#[derive_for(…)]`: its template's impl for each type listed
        // (`comptime.derive.for.1`). Elsewhere it is reported where it is collected.
        if node.kind() == K::FN_ITEM
            && let Some((attr, entries)) = derive_for_attr(&node)
            && let Some(template) = Template::of(&node)
        {
            let template = Arc::new(template);
            for entry in entries {
                if is_odd_entry(&entry) {
                    prelude.odd.push(OddTemplate {
                        template: template.clone(),
                        attr,
                        entry,
                    });
                    continue;
                }
                template.impls_for(&entry, Src::Prelude, attr, &mut prelude.expansion);
            }
            continue;
        }
        adt_impls(Src::Prelude, &node, &mut prelude.expansion);
    }
    prelude
});

/// The prelude's expansion, and what of it waits for a program.
struct Prelude {
    expansion: Expansion,
    /// Each `odd_ints`, `odd_signed` or `odd_unsigned` a derive function's `#[derive_for(…)]`
    /// lists, in order.
    odd: Vec<OddTemplate>,
}

/// A prelude derive function whose `#[derive_for(…)]` lists the integers of odd widths
/// (`num.types.3`): its impls are made only for those a program names, so with the program's
/// derived items.
struct OddTemplate {
    /// The derive function's template.
    template: Arc<Template>,
    /// Its `#[derive_for(…)]`.
    attr: TextRange,
    /// What it lists: all of them (`odd_ints`), or those of one signedness.
    entry: String,
}

impl OddTemplate {
    /// Whether it is for integer type `n`.
    fn is_for(&self, n: Num) -> bool {
        match self.entry.as_str() {
            "odd_signed" => n.is_signed(),
            "odd_unsigned" => !n.is_signed(),
            _ => true,
        }
    }
}

/// The derived source of a program: the prelude's ([`prelude`]), then the impls its files'
/// structs and enums derive, and the items each wrapped function's expansion names
/// (`crate::wrap`). `items` are the files' top-level nodes, each with its file; `paths` is each
/// file's module path.
pub(crate) fn expand(items: &[(FileId, SyntaxNode)], paths: &[Vec<String>]) -> Expansion {
    let mut out = PRELUDE.expansion.clone();
    expand_onto(&mut out, items, paths, &[]);
    out
}

/// The integers of odd widths that `items` name, or that their packed structs are as wide
/// as: those the prelude's impls are made for.
pub(crate) fn odd_of(items: &[(FileId, SyntaxNode)]) -> Vec<Num> {
    let mut odd = odd_widths(items);
    for (.., bits) in &packed_structs(items) {
        if let Some(n) = Num::from_name(bits)
            && n.is_odd()
            && !odd.contains(&n)
        {
            odd.push(n);
        }
    }
    odd
}

/// Whether `node` is a `#[repr(packed)]` struct: one whose width may be of another's.
pub(crate) fn is_packed(node: &SyntaxNode) -> bool {
    !packed_structs(&[(FileId::new(0), node.clone())]).is_empty()
}

/// [`expand`], onto `out`: the derived source of `items`, after that of the items `out` is
/// of, which name the integers of odd widths `has`.
pub(crate) fn expand_onto(
    out: &mut Expansion,
    items: &[(FileId, SyntaxNode)],
    paths: &[Vec<String>],
    has: &[Num],
) {
    let packed = packed_structs(items);
    let mut odd = odd_of(items);
    odd.retain(|n| !has.contains(n));
    // Each `#[repr(packed)]` struct's bits (`num.packed.1`): the prelude's `Packed`, its
    // `Bits` the integer as wide as its fields (which the collector settles).
    for (file, range, name, bits) in &packed {
        let item = format!("impl {PRELUDE_ROOT}::Packed for {name} {{ type Bits = {bits}; }}");
        out.push(&item, Src::File(*file), *range);
    }
    // The prelude's impls for the integers of odd widths the program names
    // (`comptime.derive.for.1`).
    for t in &PRELUDE.odd {
        for n in odd.iter().filter(|n| t.is_for(**n)) {
            let item = t.template.impl_for("", n.name());
            out.push(&item, Src::Prelude, t.attr);
        }
    }
    for (file, node) in items {
        let src = Src::File(*file);
        // A refinement written in a type, `(u32 where self >= 1)` (`refine.inline.1`): a hidden
        // `type` item of its own, which the type names by where it is.
        for r in node.descendants_of(|k| k == K::REFINED_TYPE).into_iter() {
            // One that names what the item has not is an error where it is written.
            if inline_refinement_refused(&r).is_some() {
                continue;
            }
            let base = r.children().find_map(ast::Type::cast);
            let pred = r.children().find_map(ast::Expr::cast);
            let (Some(base), Some(pred)) = (base, pred) else {
                continue;
            };
            let line = format!(
                "type {} = {} where {};",
                inline_refinement_name(r.text_range()),
                base.syntax().text(),
                pred.syntax().text()
            );
            out.push(&line, src, r.text_range());
        }
        let module = || paths.get(file.index()).cloned().unwrap_or_default();
        match node.kind() {
            // A wrapped function's items (`attr.around.1`).
            K::FN_ITEM => {
                wrapped_items(src, node, None, module(), out);
                // A derive function's `#[derive_for(…)]` (`comptime.derive.for.1`).
                if let Some((attr, entries)) = derive_for_attr(node)
                    && let Some(template) = Template::of(node)
                {
                    for entry in entries.iter().filter(|e| !is_odd_entry(e)) {
                        template.impls_for(entry, src, attr, out);
                    }
                }
            }
            // Those of each wrapped method of an impl, inherent or of a trait
            // (`attr.around.method.1`).
            K::IMPL_ITEM => {
                if let Some(owner) = crate::wrap::impl_self(node) {
                    let fns: Vec<SyntaxNode> = node
                        .child(K::IMPL_BODY)
                        .map(|b| b.children().filter(|c| c.kind() == K::FN_ITEM).collect())
                        .unwrap_or_default();
                    for func in fns {
                        wrapped_items(src, &func, Some((node, &owner)), module(), out);
                    }
                }
            }
            // A trait's own method, its default body (`attr.around.method.3`): its items are
            // the trait's, generic over the type that implements it.
            K::TRAIT_ITEM => trait_wrapped_items(src, node, &module(), out),
            _ => adt_impls(src, node, out),
        }
    }
}

/// The items the expansion of wrapped function `func` names (`attr.around.1`), if it is
/// wrapped: a free function of module `module`, or a method of the impl `owner` (its node, and
/// what it is for).
fn wrapped_items(
    src: Src,
    func: &SyntaxNode,
    owner: Option<(&SyntaxNode, &crate::wrap::Owner)>,
    module: Vec<String>,
    out: &mut Expansion,
) {
    let attrs = crate::wrap::around_attrs(func);
    let (Some(first), Some(params)) = (attrs.first(), crate::wrap::params(func)) else {
        return;
    };
    let name = name_of(func);
    let mut path = module;
    let mut generics = Vec::new();
    let (key, shown) = match owner {
        Some((node, o)) => {
            path.push(o.name.clone());
            generics.extend(crate::wrap::generic_decls(node));
            (o.key(&name), o.args(&name))
        }
        None => (name.clone(), format!("{name}::Args")),
    };
    path.push(name.clone());
    // A trait's impl's method is `<Type as Trait>::method`.
    let mut path = path.join("::");
    if let Some(Some((_, tr))) = owner.map(|(_, o)| &o.trait_) {
        let (head, method) = path.rsplit_once("::").unwrap_or(("", &path));
        path = format!("<{head} as {tr}>::{method}");
    }
    generics.extend(crate::wrap::generic_decls(func));
    let named = crate::wrap::Named {
        key: &key,
        shown,
        path,
        generics,
        self_ty: owner.map(|(_, o)| o.text.clone()),
    };
    let described = crate::wrap::attrs_and_effects(func);
    for line in crate::wrap::items(&named, &params, &described) {
        out.push(&line, src, first.text_range());
    }
}

/// The items the expansions of trait `node`'s wrapped methods with default bodies name
/// (`attr.around.method.3`), the trait being of module `module`.
fn trait_wrapped_items(src: Src, node: &SyntaxNode, module: &[String], out: &mut Expansion) {
    let trait_name = name_of(node);
    let fns: Vec<SyntaxNode> = node
        .child(K::TRAIT_BODY)
        .map(|b| b.children().filter(|c| c.kind() == K::FN_ITEM).collect())
        .unwrap_or_default();
    for func in fns {
        let attrs = crate::wrap::around_attrs(&func);
        let (Some(first), Some(params)) = (attrs.first(), crate::wrap::params(&func)) else {
            continue;
        };
        if func.child(K::BLOCK).is_none() {
            continue;
        }
        let name = name_of(&func);
        let mut path = module.to_vec();
        path.push(trait_name.clone());
        path.push(name.clone());
        let mut generics = vec!["__Self".to_string()];
        generics.extend(crate::wrap::generic_decls(node));
        generics.extend(crate::wrap::generic_decls(&func));
        let key = format!("{trait_name}_{name}");
        let named = crate::wrap::Named {
            key: &key,
            shown: format!("{trait_name}::{name}::Args"),
            path: path.join("::"),
            generics,
            self_ty: Some("__Self".to_string()),
        };
        let described = crate::wrap::attrs_and_effects(&func);
        for line in crate::wrap::items(&named, &params, &described) {
            out.push(&line, src, first.text_range());
        }
    }
}

/// The impls struct or enum `node` of `src` derives, and that of its invariants; nothing for
/// any other item.
fn adt_impls(src: Src, node: &SyntaxNode, out: &mut Expansion) {
    if !matches!(node.kind(), K::STRUCT_ITEM | K::ENUM_ITEM | K::VIEW_ITEM) {
        return;
    }
    let name = name_of(node);
    // Its generic parameters, in order: each a type parameter, or a const parameter with
    // its declaration (`const S: int`), which the impl declares as it is, with no bound.
    let generics: Vec<(String, Option<String>)> = node
        .child(K::GENERIC_PARAMS)
        .map(|g| {
            g.children()
                .filter(|c| matches!(c.kind(), K::TYPE_PARAM | K::CONST_PARAM))
                .map(|p| {
                    let decl = (p.kind() == K::CONST_PARAM)
                        .then(|| p.text().to_string().trim().to_string());
                    (name_of(&p), decl)
                })
                .collect()
        })
        .unwrap_or_default();
    let type_params = generics.iter().any(|(_, decl)| decl.is_none());
    // A struct's invariants (`contract.invariant.1`): the prelude's `__Invariant`, whose
    // `__holds` is them all, the fields named as they are.
    if let Some(line) = invariant_impl(node, &name, &generics) {
        let at = node
            .child(K::STRUCT_BODY)
            .and_then(|b| b.children().find(|c| c.kind() == K::INVARIANT))
            .map_or(node.text_range(), |i| i.text_range());
        out.push(&line, src, at);
    }
    let attrs = derive_attrs(node);
    let all: Vec<&String> = attrs.iter().flat_map(|(_, n)| n).collect();
    let copy = all.iter().any(|n| *n == "Copy");
    let has_clone = all.iter().any(|n| *n == "Clone");
    for (range, names) in &attrs {
        for d in names {
            // `Copy` without `Clone` is reported where the item is collected.
            if d == "Copy" && !has_clone {
                continue;
            }
            // A `Copy` type without type parameters clones by copying.
            let copies = d == "Clone" && copy && !type_params;
            // A trait whose derive is a template (the prelude's `derives.moddil` for
            // `Clone`, `PartialEq`, `PartialOrd`, `Ord`, `Hash`, `Debug` and `Default`), or a
            // stub mod's, whose derive declares the impl (`mod.stub.1`): an impl whose
            // methods and bounds are added where it is collected. An impl of any other
            // trait is dropped there.
            if !matches!(d.as_str(), "Copy" | "Eq") && !copies {
                let item = format!(
                    "impl{} {} for {name}{} {{ }}",
                    unbounded(&generics),
                    trait_of_derive(d),
                    args_of(&generics)
                );
                out.push(&item, src, *range);
                continue;
            }
            // `Copy` and `Eq` have no methods; a copying `Clone` is `*self`. A const
            // parameter does not stop `*self`: only a type parameter, which might not be
            // `Copy`, does.
            let header = header(&trait_of_derive(d), &name, &generics);
            let body = if copies {
                "fn clone(&self) -> Self { *self }"
            } else {
                ""
            };
            out.push(&format!("{header} {{ {body} }}"), src, *range);
        }
    }
}

/// The invariants of struct `node`, in order (`contract.invariant.1`).
pub(crate) fn invariants(node: &SyntaxNode) -> impl Iterator<Item = ast::Expr> {
    let body = node.child(K::STRUCT_BODY);
    let all: Vec<SyntaxNode> = body.map_or(Vec::new(), |b| b.children().collect());
    (all.into_iter())
        .filter(|c| c.kind() == K::INVARIANT)
        .filter_map(|c| c.children().find_map(ast::Expr::cast))
}

/// The impl of the prelude's `__Invariant` for struct `node`, named `name` with `generics`, if it
/// has `invariant`s (`contract.invariant.1`): `__holds` binds each field by its name, borrowed,
/// and is every invariant joined by `&&`.
fn invariant_impl(
    node: &SyntaxNode,
    name: &str,
    generics: &[(String, Option<String>)],
) -> Option<String> {
    let body = node.child(K::STRUCT_BODY)?;
    let conds: Vec<String> = invariants(node)
        .map(|e| format!("({})", e.syntax().text()))
        .collect();
    if conds.is_empty() {
        return None;
    }
    let fields: Vec<String> = body
        .children()
        .filter(|c| c.kind() == K::FIELD)
        .map(|f| name_of(&f))
        .collect();
    Some(format!(
        "impl{} {PRELUDE_ROOT}::__Invariant for {name}{} {{ fn __holds(&self) -> bool {{ let \
         Self {{ {} }} = self; {} }} }}",
        unbounded(generics),
        args_of(generics),
        fields.join(", "),
        conds.join(" && ")
    ))
}

/// The derived impl of the prelude's trait `tr` for struct `name` with type parameters `params`
/// and named fields `fields` (a unit struct if none), shown by `Debug` as `shown`.
pub(crate) fn struct_impl(
    tr: &str,
    name: &str,
    shown: &str,
    params: &[String],
    fields: &[String],
) -> String {
    let v = [Variant {
        path: name.to_string(),
        shown: shown.to_string(),
        fields: fields.to_vec(),
        named: !fields.is_empty(),
        unit: fields.is_empty(),
    }];
    let body = match tr {
        "Debug" => debug(&v),
        "Clone" => clone(&v),
        _ => partial_eq(&v),
    };
    let generics: Vec<(String, Option<String>)> =
        params.iter().map(|p| (p.clone(), None)).collect();
    format!("{} {{ {body} }}", header(&of_prelude(tr), name, &generics))
}

/// `<A, S>` for generic parameters `generics` (type parameters, and const parameters with their
/// declarations), or nothing.
fn args_of(generics: &[(String, Option<String>)]) -> String {
    if generics.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = generics.iter().map(|(n, _)| n.as_str()).collect();
        format!("<{}>", names.join(", "))
    }
}

/// `<T, const S: int>` for `generics`, each declared with no bound, or nothing: an impl of a
/// trait whose derive gives no bounds here. A template's derive is given its bounds where it is
/// collected (`comptime.template.1`).
fn unbounded(generics: &[(String, Option<String>)]) -> String {
    let decls: Vec<&str> = generics
        .iter()
        .map(|(n, d)| d.as_deref().unwrap_or(n))
        .collect();
    if decls.is_empty() {
        String::new()
    } else {
        format!("<{}>", decls.join(", "))
    }
}

/// `impl<T: Trait, const S: int> Trait for Name<T, S>`.
fn header(tr: &str, name: &str, generics: &[(String, Option<String>)]) -> String {
    if generics.is_empty() {
        return format!("impl {tr} for {name}");
    }
    let decls: Vec<String> = generics
        .iter()
        .map(|(n, decl)| decl.clone().unwrap_or_else(|| format!("{n}: {tr}")))
        .collect();
    format!(
        "impl<{}> {tr} for {name}{}",
        decls.join(", "),
        args_of(generics)
    )
}

fn clone(variants: &[Variant]) -> String {
    let arms: Vec<String> = variants
        .iter()
        .map(|v| {
            let values: Vec<String> = (0..v.fields.len())
                .map(|i| format!("a{i}.clone()"))
                .collect();
            format!("{} => {},", v.bind("a"), v.build(&values))
        })
        .collect();
    format!(
        "fn clone(&self) -> Self {{ match self {{ {} }} }}",
        arms.join(" ")
    )
}

/// `Debug` (`attr.derive.debug.1`): the value as Moddil source writes it, `Point { x: 1, y: 2 }`
/// or `Shape::Circle(3)`, each field by its own `Debug`.
fn debug(variants: &[Variant]) -> String {
    let arms: Vec<String> = variants
        .iter()
        .map(|v| {
            let mut parts = Vec::new();
            let text = |s: &str| format!("out.write_str({s:?});");
            if v.unit {
                parts.push(text(&v.shown));
            } else if v.named {
                parts.push(text(&format!("{} {{ ", v.shown)));
                for (i, f) in v.fields.iter().enumerate() {
                    let sep = if i == 0 { "" } else { ", " };
                    parts.push(text(&format!("{sep}{f}: ")));
                    parts.push(format!("{PRELUDE_ROOT}::Debug::fmt(a{i}, out);"));
                }
                parts.push(text(" }"));
            } else {
                parts.push(text(&format!("{}(", v.shown)));
                for i in 0..v.fields.len() {
                    if i > 0 {
                        parts.push(text(", "));
                    }
                    parts.push(format!("{PRELUDE_ROOT}::Debug::fmt(a{i}, out);"));
                }
                parts.push(text(")"));
            }
            format!("{} => {{ {} }}", v.bind("a"), parts.join(" "))
        })
        .collect();
    format!(
        "fn fmt(&self, out: &mut dyn {PRELUDE_ROOT}::TextWrite) {{ match self {{ {} }} }}",
        arms.join(" ")
    )
}

fn partial_eq(variants: &[Variant]) -> String {
    let arms: Vec<String> = variants
        .iter()
        .map(|v| {
            let mut same: Vec<String> = (0..v.fields.len())
                .map(|i| format!("*a{i} == *b{i}"))
                .collect();
            if same.is_empty() {
                same.push("true".to_string());
            }
            let other = if variants.len() > 1 {
                " _ => false,"
            } else {
                ""
            };
            format!(
                "{} => match other {{ {} => {},{other} }},",
                v.bind("a"),
                v.bind("b"),
                same.join(" && ")
            )
        })
        .collect();
    format!(
        "fn eq(&self, other: &Self) -> bool {{ match self {{ {} }} }}",
        arms.join(" ")
    )
}
