//! Derives written in Moddil (`comptime.derive.1`): a trait's `#[derive_by(f)]`, the derive
//! function `f`, `const fn f(t: type) -> Impl<Tr> { impl Tr for t { … } }`, and the impl a
//! `#[derive(Tr)]` instantiates from it. The template's methods are collected in the template's
//! own scope, with `t` and `Self` naming the struct; their bodies are lowered from the
//! template's source ([`crate::lower`]), which expands `inline for` and `if const`.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::items::{Container, Def, FnSig, Generics, ParamSig, Src, Template};
use crate::{Code, Diagnostic, Ty};

use super::{Collector, name_of};

/// Whether `node` is written as a derive function: a `const fn` whose one parameter's type is
/// `type`. Its shape is checked when its signature is collected.
pub(super) fn is_deriver(node: &SyntaxNode) -> bool {
    let Some(f) = ast::FnItem::cast(node.clone()) else {
        return false;
    };
    let params: Vec<ast::Param> = f.params().map(|l| l.params().collect()).unwrap_or_default();
    !super::parts::is_part(node)
        && matches!(params.as_slice(), [p] if p.ty().is_some_and(|t| t.syntax().kind() == K::TYPE_TYPE))
}

/// The name `#[derive_by(f)]` on trait `node` gives, and where it is.
pub(super) fn derive_by_attr(node: &SyntaxNode) -> Option<(String, TextRange)> {
    let a = ast::attrs(node).into_iter().find(|a| a.is("derive_by"))?;
    let name = a
        .input()
        .and_then(|i| i.child_tokens().find(|t| t.kind() == K::IDENT))
        .map(|t| t.text().to_string())
        .unwrap_or_default();
    Some((name, a.syntax().text_range()))
}

/// The name of a derive function's parameter (`t`).
fn param_name(node: &SyntaxNode) -> String {
    ast::FnItem::cast(node.clone())
        .and_then(|f| f.params())
        .and_then(|l| l.params().next())
        .and_then(|p| p.pat())
        .map(|p| p.syntax().text().trim().to_string())
        .unwrap_or_default()
}

/// The template a derive function's body holds: its one `impl` item.
fn template_impl(node: &SyntaxNode) -> Option<SyntaxNode> {
    let body = node.child(K::BLOCK)?;
    let items: Vec<SyntaxNode> = body
        .descendants_of(|k| k == K::IMPL_ITEM)
        .into_iter()
        .filter(|n| {
            n.parent().is_some_and(|p| {
                p.kind() == K::BLOCK || p.parent().is_some_and(|q| q.kind() == K::BLOCK)
            })
        })
        .collect();
    match items.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    }
}

impl Collector<'_> {
    /// The derive function of the trait `path` names here, if its `#[derive_by]` names one
    /// (resolved, or still to be).
    pub(super) fn derive_fn(&self, path: &str) -> Option<u32> {
        let t = self.trait_named(path)?;
        self.tree
            .traits
            .get(t as usize)
            .and_then(|d| d.derive_by)
            .or_else(|| self.derive_by_names.get(&t).map(|_| u32::MAX))
    }

    /// Trait `i`'s `#[derive_by(f)]` (`attr.derive-by.1`): `f` is a derive function of this
    /// module, and its template implements the trait. Any other attribute waits.
    pub(super) fn derive_by(&mut self, i: usize, src: Src, node: &SyntaxNode) {
        let mut ds = Vec::new();
        for attr in ast::attrs(node) {
            // `#[placement(…)]` is read with the trait (`dist.placement.1`).
            if !attr.is("derive_by") && !attr.is("placement") {
                ds.push(Diagnostic::unsupported(
                    attr.syntax().text_range(),
                    "this attribute",
                ));
            }
        }
        if let Some((name, range)) = derive_by_attr(node) {
            let f = match self.tree.path(self.module, &[name.as_str()]) {
                Ok((Def::Fn(f), 1)) if self.derivers.contains_key(&f) => Some(f),
                _ => None,
            };
            match f {
                Some(f) => self.tree.traits[i].derive_by = Some(f),
                None => ds.push(Diagnostic::error(
                    Code::E1006,
                    range,
                    format!(
                        "`#[derive_by({name})]` names the derive function of this trait: a \
                         `const fn {name}(t: type) -> Impl<{}>` in this module",
                        self.tree.traits[i].name
                    ),
                )),
            }
        }
        self.reporter.report(src, None, ds);
    }

    /// A derive function's signature (`comptime.derive.1`), its shape checked: one parameter of
    /// type `type`, the result `Impl<Tr>`, and a body that is one `impl Tr for t { … }`.
    pub(super) fn deriver_sig(&mut self, node: &SyntaxNode, src: Src) -> FnSig {
        let (name, name_range) = name_of(node);
        let mut ds = Vec::new();
        let f = ast::FnItem::cast(node.clone());
        let param = f
            .as_ref()
            .and_then(ast::FnItem::params)
            .and_then(|l| l.params().next());
        let var = param_name(node);
        let is_const = node
            .child_tokens()
            .take_while(|t| t.kind() != K::FN_KW)
            .any(|t| t.kind() == K::CONST_KW);
        let for_attr = crate::derive::derive_for_attr(node);
        // `-> Impl`, the type's own methods, is for the types a `#[derive_for]` lists.
        let made = crate::derive::impl_trait(node);
        let own = made.as_deref() == Some("");
        let ret_ok = made.is_some() && (!own || for_attr.is_some());
        let template = template_impl(node);
        let header_ok = template.as_ref().is_some_and(|i| {
            let types: Vec<ast::Type> = i.children().filter_map(ast::Type::cast).collect();
            i.token(K::FOR_KW).is_some() != own
                && types
                    .get(usize::from(!own))
                    .is_some_and(|t| t.syntax().text().to_string().trim() == var)
        });
        if !is_const || !ret_ok || template.is_none() || !header_ok || var.is_empty() {
            ds.push(Diagnostic::error(
                Code::E1006,
                name_range,
                "a derive function is `const fn f(t: type) -> Impl<Tr>`, its body one \
                 `impl Tr for t { … }`; or, with `#[derive_for(…)]`, `-> Impl` and \
                 `impl t { … }`",
            ));
        }
        // The integers of odd widths are those a program names, so only the prelude's impls
        // are made for them (`comptime.derive.for.1`).
        if src != Src::Prelude
            && let Some((range, entries)) = for_attr
            && entries.iter().any(|e| crate::derive::is_odd_entry(e))
        {
            ds.push(Diagnostic::unsupported(
                range,
                "`odd_ints`, `odd_signed` and `odd_unsigned` outside the prelude",
            ));
        }
        // The attributes it reads on a type's fields and variants (`comptime.derive.reads.1`).
        let module = self.module;
        let _ = super::attrs::reads_of(node, &mut |text| self.fn_shape(module, text), &mut ds);
        let origin = self.reporter.origin(src, node.text_range());
        self.reporter.report(src, origin, ds);
        let mut sig = FnSig::free(name, src, self.module, super::vis_of(node));
        sig.name_range = name_range;
        sig.node = node.text_range();
        sig.is_const = true;
        sig.params = vec![ParamSig {
            name: Some(var.clone()),
            mutable: false,
            range: param.map_or(name_range, |p| p.syntax().text_range()),
            ty: Ty::Error,
            destructures: false,
            from: Vec::new(),
        }];
        sig.deriver = Some(var);
        sig
    }

    /// The template of derive function `f`, which is `node`: looked for in its body once,
    /// however many impls are derived by it.
    fn template_of(&mut self, f: u32, node: &SyntaxNode) -> Option<SyntaxNode> {
        let found = self.templates.entry(f);
        found.or_insert_with(|| template_impl(node)).clone()
    }

    /// The methods of impl `index`, a derive of a trait whose derive function `f` is a
    /// template, or an impl `f`'s `#[derive_for]` makes (`for_types`): each of the template's
    /// methods, collected where the template is, with its parameter and `Self` naming the type it is for.
    pub(super) fn template_methods(
        &mut self,
        f: u32,
        index: u32,
        generics: &Generics,
        for_types: bool,
    ) {
        let imp = &self.tree.impls[index as usize];
        let (self_ty, trait_ref) = (&imp.self_ty.clone(), imp.trait_ref.clone());
        let (mut assoc, origin) = (imp.assoc.clone(), imp.origin);
        let Some((src, module, node)) = self.derivers.get(&f).cloned() else {
            return;
        };
        let Some(template) = self.template_of(f, &node) else {
            return;
        };
        // The function's signature is collected after the impls: its parameter is read here.
        let var = param_name(&node);
        let adt = match self_ty {
            Ty::Adt(adt, ..) => Some(*adt),
            // A built-in type, from `#[derive_for]`: it has no fields to reflect on.
            _ if for_types => None,
            _ => {
                let d = Diagnostic::unsupported(
                    origin.map(|o| o.range).unwrap_or_default(),
                    "deriving with a template for anything but a struct",
                );
                self.reporter.report(Src::Derived, origin, vec![d]);
                return;
            }
        };
        let (old_module, old_derived) = (self.module, self.derived);
        self.module = module;
        self.derived = false;
        let reads = self.reads(f);
        self.template = Some(Template {
            var,
            ty: self_ty.clone(),
            adt,
            reads,
        });
        let members: Vec<SyntaxNode> = template
            .child(K::IMPL_BODY)
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
            .collect();
        // Its associated types (`comptime.template.1`), where the template is, with its
        // parameter naming the type: before the methods, whose signatures may name them. One
        // may be chosen by `if const` (`comptime.template.type.1`).
        if let Some(tr) = &trait_ref {
            let names = self.tree.traits[tr.trait_ as usize].assoc.clone();
            let mut ds = Vec::new();
            for m in members.iter().filter(|m| m.kind() == K::ASSOC_TYPE) {
                let (n, r) = name_of(m);
                let Some(k) = names.iter().position(|(x, _)| *x == n) else {
                    ds.push(Diagnostic::error(
                        Code::E0413,
                        r,
                        format!("`{}` has no associated type `{n}`", tr.name),
                    ));
                    continue;
                };
                let Some(t) = m.children().find_map(ast::Type::cast) else {
                    continue;
                };
                let scope = crate::resolve::Scope {
                    params: &generics.params,
                    preds: &generics.preds,
                    self_ty: Some(self_ty.clone()),
                    ..self.scope()
                };
                assoc[k] = Some(crate::resolve::resolve_type(&t, &scope, &mut ds));
            }
            self.reporter.report(src, origin, ds);
            self.tree.impls[index as usize].assoc = assoc.clone();
        }
        for m in members {
            let container = Container::Impl(index);
            let mut sig = if m.kind() == K::CONST_ITEM {
                let mut sig = self.const_sig_in(&m, src, container, generics, Some(self_ty));
                sig.template.clone_from(&self.template);
                sig
            } else if let Some(fi) = ast::FnItem::cast(m) {
                self.fn_sig(
                    &fi,
                    src,
                    super::sigs::Declared {
                        container,
                        parent: generics,
                        self_ty: Some(self_ty),
                        impl_assoc: trait_ref.clone().map(|t| (t, assoc.clone())),
                    },
                )
            } else {
                continue;
            };
            sig.origin = origin;
            self.tree.impls[index as usize]
                .methods
                .push(self.tree.fns.len() as u32);
            self.tree.fns.push(sig);
        }
        self.template = None;
        self.module = old_module;
        self.derived = old_derived;
    }
}
