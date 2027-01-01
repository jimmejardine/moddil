//! Function wrappers (`attr.around.1`): `#[around(w)]` on a function makes its body a call of the
//! ordinary generic function `w`, given the function's description (`&INFO`), its arguments as
//! one value (`f::Args`) and the original body as a closure taking them back.
//!
//! The two items the expansion names are generated as Moddil source, with the derived impls
//! (`derive`): `struct __Args_f<P₁, …> { p₁: P₁, … }`, generic so that it holds borrows and has
//! `Debug` (and `DebugArgs`), `Clone` and `PartialEq` exactly when the parameters do, and the const
//! item `__INFO_f: FnInfo`. The call itself is built in HIR when the body is lowered.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{PRELUDE_ROOT, SyntaxKind as K, SyntaxNode};

/// The `#[around(…)]` attributes on `node`, in the order written: each `ATTR` node.
pub(crate) fn around_attrs(node: &SyntaxNode) -> Vec<SyntaxNode> {
    ast::attrs(node)
        .into_iter()
        .filter(|a| a.is("around"))
        .map(|a| a.syntax().clone())
        .collect()
}

/// The name of the hidden struct holding `f`'s arguments.
pub(crate) fn args_name(f: &str) -> String {
    format!("__Args_{f}")
}

/// The name of the hidden const describing `f`.
pub(crate) fn info_name(f: &str) -> String {
    format!("__INFO_{f}")
}

/// The name of the hidden alias `f::Args` names: the arguments' struct at the parameters' types.
pub(crate) fn args_type_name(f: &str) -> String {
    format!("__ArgsType_{f}")
}

/// The name a wrapped function's hidden items are keyed by: a free function's name, for a
/// method of an inherent impl `Type_method` (`attr.around.method.1`), and for one of a trait's
/// impl `Type_Trait_method`, and for a trait's own method `Trait_method` (`attr.around.method.3`).
pub(crate) fn key(items: &crate::ItemTree, sig: &crate::items::FnSig) -> Option<String> {
    match sig.container {
        crate::Container::Free => Some(sig.name.clone()),
        crate::Container::Impl(k) => {
            let imp = &items.impls[k as usize];
            match (&imp.trait_ref, &imp.self_ty) {
                (None, crate::Ty::Adt(_, n, _)) => Some(format!("{n}_{}", sig.name)),
                (Some(tr), crate::Ty::Adt(_, n, _)) => {
                    let t = &items.traits[tr.trait_ as usize].name;
                    Some(format!("{n}_{t}_{}", sig.name))
                }
                _ => None,
            }
        }
        crate::Container::Trait(t) => {
            Some(format!("{}_{}", items.traits[t as usize].name, sig.name))
        }
    }
}

/// The hidden items of wrapped function `f`'s `Args` (`attr.around.args.1`): its struct, and the
/// alias naming it at the parameters' types, if there is one. `None` if `f` is not wrapped.
pub(crate) fn args_items(items: &crate::ItemTree, f: u32) -> Option<(u32, Option<u32>)> {
    use crate::items::Def;
    let sig = &items.fns[f as usize];
    let key = key(items, sig)?;
    let Some(Def::Adt(adt)) = items.lookup(sig.module, &args_name(&key)) else {
        return None;
    };
    let alias = match items.lookup(sig.module, &args_type_name(&key)) {
        Some(Def::Type(t)) => Some(t),
        _ => None,
    };
    Some((adt, alias))
}

/// The methods `name` of the impls of struct or enum `adt`, inherent or of a trait, for
/// `Type::method::Args`: it names one only when there is one (`attr.around.method.2`).
pub(crate) fn methods_named(items: &crate::ItemTree, adt: u32, name: &str) -> Vec<u32> {
    items
        .fns
        .iter()
        .enumerate()
        .filter_map(|(i, sig)| {
            let crate::Container::Impl(k) = sig.container else {
                return None;
            };
            let imp = &items.impls[k as usize];
            (sig.name == name && matches!(imp.self_ty, crate::Ty::Adt(a, ..) if a == adt))
                .then_some(i as u32)
        })
        .collect()
}

/// The method `Type::name::Args` names: `adt`'s one method `name`, or E0410 where more than one
/// impl has one, as it says which to write (`<Type as Trait>::name::Args`).
pub(crate) fn args_method(
    items: &crate::ItemTree,
    adt: u32,
    name: &str,
    range: moddil_syntax::TextRange,
) -> Result<u32, crate::Diagnostic> {
    match methods_named(items, adt, name).as_slice() {
        [f] => Ok(*f),
        fs => {
            let ty = &items.adts[adt as usize].name;
            let traits: Vec<String> = fs
                .iter()
                .filter_map(|f| match items.fns[*f as usize].container {
                    crate::Container::Impl(k) => items.impls[k as usize]
                        .trait_ref
                        .as_ref()
                        .map(|t| format!("`<{ty} as {}>::{name}::Args`", t.name)),
                    _ => None,
                })
                .collect();
            Err(crate::Diagnostic::error(
                crate::diag::Code::E0410,
                range,
                format!(
                    "`{ty}::{name}` is a method of more than one impl of `{ty}`: write {}",
                    traits.join(" or ")
                ),
            ))
        }
    }
}

/// The method `name` of the impl of trait `tr` for struct or enum `adt`
/// (`<Type as Trait>::method::Args`).
pub(crate) fn trait_method(items: &crate::ItemTree, adt: u32, tr: u32, name: &str) -> Option<u32> {
    items.fns.iter().enumerate().find_map(|(i, sig)| {
        let crate::Container::Impl(k) = sig.container else {
            return None;
        };
        let imp = &items.impls[k as usize];
        (sig.name == name
            && imp.trait_ref.as_ref().is_some_and(|t| t.trait_ == tr)
            && matches!(imp.self_ty, crate::Ty::Adt(a, ..) if a == adt))
        .then_some(i as u32)
    })
}

/// The impl a wrapped method is in: its self type's name (`Counter` of `impl<T> Counter<T>`)
/// and text as written, and for a trait's impl, the trait's name and text as written.
pub(crate) struct Owner {
    pub(crate) name: String,
    pub(crate) text: String,
    pub(crate) trait_: Option<(String, String)>,
}

impl Owner {
    /// The key of method `method`'s hidden items (`key`).
    pub(crate) fn key(&self, method: &str) -> String {
        match &self.trait_ {
            Some((t, _)) => format!("{}_{t}_{method}", self.name),
            None => format!("{}_{method}", self.name),
        }
    }

    /// How method `method`'s `Args` is named: `Type::method::Args`, or for a trait's impl
    /// `<Type as Trait>::method::Args`, which says which trait's.
    pub(crate) fn args(&self, method: &str) -> String {
        format!("{}::{method}::Args", self.qualified())
    }

    /// The impl's type as a path's head: `Type`, or `<Type as Trait>`.
    pub(crate) fn qualified(&self) -> String {
        match &self.trait_ {
            Some((_, t)) => format!("<{} as {t}>", self.name),
            None => self.name.clone(),
        }
    }
}

/// For impl `node`, the type it is for and the trait it implements, if any (`Owner`).
pub(crate) fn impl_self(node: &SyntaxNode) -> Option<Owner> {
    if node.kind() != K::IMPL_ITEM {
        return None;
    }
    let types: Vec<ast::Type> = node.children().filter_map(ast::Type::cast).collect();
    let (trait_, ty) = match (node.token(K::FOR_KW).is_some(), types.as_slice()) {
        (false, [ty, ..]) => (None, ty),
        (true, [tr, ty, ..]) => {
            let text = squeezed(&tr.syntax().text().to_string());
            (Some((last_name(&text)?, text)), ty)
        }
        _ => return None,
    };
    let text = squeezed(&ty.syntax().text().to_string());
    Some(Owner {
        name: last_name(&text)?,
        text,
        trait_,
    })
}

/// The last segment of a path as written, without its generic arguments (`Counter` of
/// `a::Counter<T>`).
fn last_name(text: &str) -> Option<String> {
    Some(
        text.split('<')
            .next()?
            .rsplit("::")
            .next()?
            .trim()
            .to_string(),
    )
}

/// The generic parameters of `node` (a function or impl), each as an alias declares it: a type
/// parameter's name, or a const parameter as written (`const N: int`).
pub(crate) fn generic_decls(node: &SyntaxNode) -> Vec<String> {
    node.child(K::GENERIC_PARAMS)
        .map(|g| {
            g.children()
                .filter_map(|p| match p.kind() {
                    K::TYPE_PARAM => ast::name(&p).map(|n| n.text()),
                    K::CONST_PARAM => Some(squeezed(&p.text().to_string())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `ty` with each `Self` in it made `self_ty`.
fn with_self(ty: &str, self_ty: &str) -> String {
    let mut out = String::new();
    let mut word = String::new();
    for c in ty.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
            continue;
        }
        if word == "Self" {
            out.push_str(self_ty);
        } else {
            out.push_str(&word);
        }
        word.clear();
        out.push(c);
    }
    out.pop();
    out
}

/// Text with its whitespace runs made single spaces.
fn squeezed(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What a function's `FnInfo` says of it as written (`attr.around.info.1`).
pub(crate) struct Described {
    /// Its attributes, each as written inside `#[…]` (`track_caller`, `around(trace::log)`).
    attrs: Vec<String>,
    /// The effects its `with` clause lists, each as written (`Net`, `suspend`, `fail(E)`).
    effects: Vec<String>,
    /// For each parameter, a receiver first, its attributes, each as written inside `#[…]`
    /// (`attr.around.info.2`).
    params: Vec<Vec<String>>,
}

/// The attributes on `node`, each as written inside `#[…]`; doc comments are none.
fn attr_texts(node: &SyntaxNode) -> Vec<String> {
    ast::attrs(node)
        .iter()
        .map(|a| squeezed(&a.syntax().text().to_string()))
        .collect()
}

/// What function `node`'s `FnInfo` gives of it as written (`attr.around.info.1`).
pub(crate) fn attrs_and_effects(node: &SyntaxNode) -> Described {
    let effects = node
        .child(K::EFFECT_CLAUSE)
        .map(|c| {
            c.children()
                .filter(|e| e.kind() == K::SIG_EFFECT)
                .map(|e| squeezed(&e.text().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let list = ast::FnItem::cast(node.clone()).and_then(|f| f.params());
    let mut params = Vec::new();
    if let Some(l) = &list {
        if l.syntax().child(K::SELF_PARAM).is_some() {
            params.push(Vec::new());
        }
        params.extend(l.params().map(|p| attr_texts(p.syntax())));
    }
    Described {
        attrs: attr_texts(node),
        effects,
        params,
    }
}

/// A wrapped function's parameters, each its name, whether it is `mut`, and its type as
/// written; `None` if one is not a plain name. A method's `self` is the field `this`, of type
/// `Self`, `&Self` or `&mut Self` (`attr.around.method.1`).
pub(crate) fn params(node: &SyntaxNode) -> Option<Vec<(String, bool, String)>> {
    let f = ast::FnItem::cast(node.clone())?;
    let mut out = Vec::new();
    if let Some(s) = f.params().and_then(|l| l.syntax().child(K::SELF_PARAM)) {
        let ty = match (s.token(K::AMP).is_some(), s.token(K::MUT_KW).is_some()) {
            (true, true) => "&mut Self",
            (true, false) => "&Self",
            (false, _) => "Self",
        };
        out.push(("this".to_string(), false, ty.to_string()));
    }
    for p in f
        .params()
        .map(|l| l.params().collect::<Vec<_>>())
        .unwrap_or_default()
    {
        let pat = p.pat()?;
        let pat = pat.syntax();
        // `mut x`, or `x`, which is parsed as a path.
        let (name, mutable) = match pat.kind() {
            K::IDENT_PAT if pat.children().all(|c| c.kind() == K::NAME) => {
                (ast::name(pat)?.text(), true)
            }
            K::PATH_PAT => {
                let segments = pat.child(K::PATH).and_then(ast::Path::cast)?.segments();
                let [one] = segments.as_slice() else {
                    return None;
                };
                if !pat.descendants_of(|k| k == K::GENERIC_ARGS).is_empty() {
                    return None;
                }
                (one.clone(), false)
            }
            _ => return None,
        };
        let ty = p.ty()?.syntax().text().to_string();
        let ty = ty.split_whitespace().collect::<Vec<_>>().join(" ");
        out.push((name, mutable, ty));
    }
    Some(out)
}

/// The wrapper an `#[around(…)]` attribute names, from the file's `text`: its input parsed as
/// an expression, with the ranges it has in the file. `None` if it has no input.
pub(crate) fn input(text: &str, attr: &SyntaxNode) -> Option<ast::Expr> {
    let input = attr.child(K::ATTR_INPUT)?;
    let r = input.text_range();
    // Inside the parentheses, which `#[around` comes before, so the prefix fits.
    let (start, end) = (r.start as usize + 1, (r.end as usize).saturating_sub(1));
    if end <= start || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return None;
    }
    const PREFIX: &str = "fn f(){";
    if start < PREFIX.len() {
        return None;
    }
    let mut padded = String::with_capacity(end + 1);
    padded.push_str(PREFIX);
    padded.push_str(&" ".repeat(start - PREFIX.len()));
    padded.push_str(&text[start..end]);
    padded.push('}');
    let parse = moddil_syntax::parse(&padded);
    if !parse.errors().is_empty() {
        return None;
    }
    let root = parse.syntax();
    let body = ast::FnItem::cast(root.children().find(|c| c.kind() == K::FN_ITEM)?)?.body()?;
    let exprs: Vec<ast::Expr> = body
        .syntax()
        .children()
        .filter_map(ast::Expr::cast)
        .collect();
    let [e] = exprs.as_slice() else {
        return None;
    };
    Some(e.clone())
}

/// How a wrapped function is named in its expansion: the key of its hidden items (`key`), how
/// its `Args` is shown (`f::Args`, `Type::method::Args`), its path for `FnInfo`, its type
/// parameters (and its impl's) as the alias declares them, and an impl's self type as written.
pub(crate) struct Named<'a> {
    pub(crate) key: &'a str,
    pub(crate) shown: String,
    pub(crate) path: String,
    pub(crate) generics: Vec<String>,
    pub(crate) self_ty: Option<String>,
}

/// The Moddil source of the items a wrapped function's expansion names, one per line: the
/// arguments' struct, its derived impls, the alias `f::Args` names (generic over the function's
/// type parameters), and the description, with what `described` says of it as written.
pub(crate) fn items(
    named: &Named<'_>,
    params: &[(String, bool, String)],
    described: &Described,
) -> Vec<String> {
    let (attrs, effects) = (&described.attrs, &described.effects);
    let f = named.key;
    let path = named.path.as_str();
    let args = args_name(f);
    let generics: Vec<String> = (0..params.len()).map(|i| format!("P{i}")).collect();
    let mut out = Vec::new();
    let shown_attr = format!("#[shown({:?})] ", named.shown);
    if params.is_empty() {
        out.push(format!("{shown_attr}struct {args};"));
    } else {
        let fields: Vec<String> = params
            .iter()
            .zip(&generics)
            .map(|((n, _, _), g)| format!("{n}: {g}"))
            .collect();
        out.push(format!(
            "{shown_attr}struct {args}<{}> {{ {} }}",
            generics.join(", "),
            fields.join(", ")
        ));
    }
    let shown = &named.shown;
    let names: Vec<String> = params.iter().map(|(n, _, _)| n.clone()).collect();
    for tr in ["Debug", "Clone", "PartialEq"] {
        out.push(crate::derive::struct_impl(
            tr, &args, shown, &generics, &names,
        ));
    }
    // `DebugArgs` (`attr.around.args.3`): each argument shown by its place among the
    // parameters, when every parameter's type is `Debug`.
    let header = if generics.is_empty() {
        format!("impl {PRELUDE_ROOT}::DebugArgs for {args}")
    } else {
        let bounded: Vec<String> = generics
            .iter()
            .map(|g| format!("{g}: {PRELUDE_ROOT}::Debug"))
            .collect();
        format!(
            "impl<{}> {PRELUDE_ROOT}::DebugArgs for {args}<{}>",
            bounded.join(", "),
            generics.join(", ")
        )
    };
    let each: Vec<String> = names
        .iter()
        .enumerate()
        .map(|(i, n)| format!("if index == {i} {{ {PRELUDE_ROOT}::Debug::fmt(&self.{n}, out); }}"))
        .collect();
    out.push(format!(
        "{header} {{ fn fmt_arg(&self, index: int, out: &mut dyn {PRELUDE_ROOT}::TextWrite) {{ \
         let _ = (index, &out); {} }} }}",
        each.join(" ")
    ));
    // `f::Args` as a type (`attr.around.args.1`): the struct at the parameters' types, generic
    // over the function's type parameters. A parameter of type `impl Trait` has no type to name.
    let types: Vec<String> = params
        .iter()
        .map(|(_, _, t)| match &named.self_ty {
            Some(s) => with_self(t, s),
            None => t.clone(),
        })
        .collect();
    if !types.iter().any(|t| {
        t.starts_with("impl ")
            || t.contains(" impl ")
            || t.contains("<impl ")
            || t.contains("&impl ")
    }) {
        let at = if types.is_empty() {
            String::new()
        } else {
            format!("<{}>", types.join(", "))
        };
        let decl = if named.generics.is_empty() {
            String::new()
        } else {
            format!("<{}>", named.generics.join(", "))
        };
        out.push(format!("type {}{decl} = {args}{at};", args_type_name(f)));
    }
    // A method's `self` is the field `this`, and the parameter `self`.
    let receiver = named.self_ty.is_some()
        && params.first().is_some_and(|(n, _, t)| {
            n == "this" && matches!(t.as_str(), "Self" | "&Self" | "&mut Self")
        });
    let texts = |xs: &[String]| -> String {
        let xs: Vec<String> = xs.iter().map(|x| format!("fmt{:?}", escape(x))).collect();
        format!("[{}]", xs.join(", "))
    };
    let infos: Vec<String> = params
        .iter()
        .enumerate()
        .map(|(i, (n, _, t))| {
            let n = if i == 0 && receiver {
                "self"
            } else {
                n.as_str()
            };
            format!(
                "{PRELUDE_ROOT}::ParamInfo {{ name: fmt{n:?}, ty: fmt{:?}, attrs: {} }}",
                escape(t),
                texts(described.params.get(i).map_or(&[][..], |a| &a[..]))
            )
        })
        .collect();
    out.push(format!(
        "const {}: {PRELUDE_ROOT}::FnInfo = {PRELUDE_ROOT}::FnInfo {{ path: fmt{:?}, params: [{}], \
         attrs: {}, effects: {} }};",
        info_name(f),
        escape(path),
        infos.join(", "),
        texts(attrs),
        texts(effects)
    ));
    out
}

/// `s` with its braces doubled, for a `fmt"…"` literal.
fn escape(s: &str) -> String {
    s.replace('{', "{{").replace('}', "}}")
}
