//! Traits and impls: trait headers, their methods and associated types, and each impl.

use crate::items::Lang;
use std::collections::HashMap;

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::items::{
    Container, ContractPart, Def, FnKind, FnSig, GenericParam, Generics, ImplDef, Origin, Pred,
    Src, TraitDef, Vis,
};
use crate::resolve::{Scope, bounds, preds_of, resolve_type, trait_path};
use crate::ty::TraitRef;
use crate::{Code, Diagnostic, Ty};

use super::{Collector, name_of, vis_of};

impl Collector<'_> {
    pub(super) fn trait_skeleton(&mut self, src: Src, node: &SyntaxNode) {
        let (name, name_range) = name_of(node);
        let self_param = GenericParam {
            name: "Self".to_string(),
            range: name_range,
            konst: false,
            const_ty: None,
            unit: false,
            default: None,
            dim: None,
        };
        let (params, _) = self.params(src, None, node.child(K::GENERIC_PARAMS), &[self_param]);
        let mut assoc = Vec::new();
        let mut ds = Vec::new();
        if let Some(t) = node.token(K::UNSAFE_KW) {
            ds.push(Diagnostic::unsupported(t.text_range(), "an `unsafe` trait"));
        }
        for m in node
            .child(K::TRAIT_BODY)
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
        {
            if m.kind() == K::ASSOC_TYPE {
                let (n, r) = name_of(&m);
                if let Some((_, first)) = assoc.iter().find(|(x, _): &&(String, TextRange)| *x == n)
                {
                    ds.push(
                        Diagnostic::error(
                            Code::E0103,
                            r,
                            format!("the associated type `{n}` is declared twice"),
                        )
                        .with_label(*first, "first declared here"),
                    );
                }
                assoc.push((n, r));
            }
        }
        self.reporter.report(src, None, ds);
        let vis = match src {
            Src::File(_) => vis_of(node),
            _ => Vis::Pub,
        };
        let index = self.tree.traits.len() as u32;
        self.declare(src, &name, Def::Trait(index), vis, name_range);
        if let Some(d) = super::templates::derive_by_attr(node) {
            self.derive_by_names.insert(index, d);
        }
        let placements = self.placement_attr(src, node);
        self.tree.traits.push(TraitDef {
            name,
            name_range,
            src,
            generics: Generics {
                params,
                parent: 0,
                preds: Vec::new(),
            },
            supertraits: Vec::new(),
            assoc_defaults: vec![None; assoc.len()],
            assoc_bounds: vec![Vec::new(); assoc.len()],
            assoc,
            methods: Vec::new(),
            vis,
            module: self.module,
            derive_by: None,
            placements,
        });
    }

    pub(super) fn trait_header(&mut self, i: usize, src: Src, node: &SyntaxNode) {
        self.unsupported_parts(src, node, true);
        self.derive_by(i, src, node);
        let def = &self.tree.traits[i];
        let params = def.generics.params.clone();
        let bounded: Vec<(usize, SyntaxNode)> = node
            .child(K::GENERIC_PARAMS)
            .into_iter()
            .flat_map(|g| g.children().collect::<Vec<_>>())
            .filter(|c| c.kind() == K::TYPE_PARAM)
            .enumerate()
            .map(|(k, p)| (k + 1, p))
            .collect();
        let self_ty = Ty::Param(0, "Self".into());
        let scope = Scope {
            params: &params,
            self_ty: Some(self_ty.clone()),
            trait_ctx: Some(i as u32),
            ..self.scope()
        };
        let mut ds = Vec::new();
        let supers: Vec<TraitRef> = bounds(node, &self_ty, &scope, &mut ds)
            .into_iter()
            .map(|p| p.trait_ref)
            .collect();
        let preds = preds_of(
            node,
            &bounded,
            &Scope {
                params: &params,
                self_ty: Some(self_ty),
                trait_ctx: Some(i as u32),
                ..self.scope()
            },
            &mut ds,
        );
        // The associated types' defaults (`trait.assoc.default.1`) and bounds
        // (`item.trait.assoc.bound.1`).
        let mut defaults = Vec::new();
        let mut assoc_bounds = Vec::new();
        let identity: Vec<Ty> = params
            .iter()
            .enumerate()
            .skip(1)
            .map(|(k, p)| Ty::Param(k as u32, p.name.as_str().into()))
            .collect();
        for (k, m) in node
            .child(K::TRAIT_BODY)
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
            .filter(|m| m.kind() == K::ASSOC_TYPE)
            .enumerate()
        {
            let this = Ty::Assoc(std::sync::Arc::new(crate::ty::AssocTy {
                self_ty: Ty::Param(0, "Self".into()),
                trait_ref: TraitRef {
                    trait_: i as u32,
                    name: self.tree.traits[i].name.as_str().into(),
                    args: identity.clone().into(),
                },
                index: k as u32,
                name: name_of(&m).0.as_str().into(),
            }));
            assoc_bounds.push(bounds(
                &m,
                &this,
                &Scope {
                    params: &params,
                    self_ty: Some(Ty::Param(0, "Self".into())),
                    trait_ctx: Some(i as u32),
                    ..self.scope()
                },
                &mut ds,
            ));
            let ty = match m.token(K::EQ) {
                Some(_) => m.children().find_map(ast::Type::cast).map(|t| {
                    resolve_type(
                        &t,
                        &Scope {
                            params: &params,
                            trait_ctx: Some(i as u32),
                            ..self.scope()
                        },
                        &mut ds,
                    )
                }),
                None => None,
            };
            defaults.push(ty);
        }
        // Its type parameters' defaults (`generic.default.1`): `Rhs = Self`.
        let mut with_defaults = params.clone();
        Self::param_defaults(
            node,
            1,
            &mut with_defaults,
            &Scope {
                params: &params,
                self_ty: Some(Ty::Param(0, "Self".into())),
                trait_ctx: Some(i as u32),
                ..self.scope()
            },
            &mut ds,
        );
        self.reporter.report(src, None, ds);
        let def = &mut self.tree.traits[i];
        def.generics.params = with_defaults;
        def.supertraits = supers;
        def.generics.preds = preds;
        if defaults.len() == def.assoc.len() {
            def.assoc_defaults = defaults;
            def.assoc_bounds = assoc_bounds;
        }
    }

    /// The bound a trait's items have on `Self`: `Self: Trait<…>`.
    pub(super) fn self_pred(&self, t: u32) -> Pred {
        let def = &self.tree.traits[t as usize];
        let args: Vec<Ty> = def.generics.identity().into_iter().skip(1).collect();
        Pred {
            ty: Ty::Param(0, "Self".into()),
            trait_ref: TraitRef {
                trait_: t,
                name: def.name.as_str().into(),
                args: args.into(),
            },
            assoc: Vec::new(),
            control: 0,
            from: Vec::new(),
            range: def.name_range,
        }
    }

    pub(super) fn trait_methods(&mut self, i: usize, src: Src, node: &SyntaxNode) {
        let mut generics = self.tree.traits[i].generics.clone();
        generics.preds.insert(0, self.self_pred(i as u32));
        generics.parent = generics.params.len() as u32;
        let mut names: HashMap<String, TextRange> = HashMap::new();
        for m in node
            .child(K::TRAIT_BODY)
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
        {
            let m_node = m.clone();
            let self_ty = Ty::Param(0, "Self".into());
            let sig = if m.kind() == K::CONST_ITEM {
                self.const_sig_in(
                    &m,
                    src,
                    Container::Trait(i as u32),
                    &generics,
                    Some(&self_ty),
                )
            } else if let Some(f) = ast::FnItem::cast(m) {
                self.fn_sig(
                    &f,
                    src,
                    super::sigs::Declared {
                        container: Container::Trait(i as u32),
                        parent: &generics,
                        self_ty: Some(&self_ty),
                        impl_assoc: None,
                    },
                )
            } else {
                continue;
            };
            if let Some(first) = names.get(&sig.name) {
                let d = Diagnostic::error(
                    Code::E0103,
                    sig.name_range,
                    format!("the method `{}` is declared twice", sig.name),
                )
                .with_label(*first, "first declared here");
                self.reporter.report(src, None, vec![d]);
            } else {
                names.insert(sig.name.clone(), sig.name_range);
            }
            let f = self.tree.fns.len() as u32;
            self.tree.traits[i].methods.push(f);
            self.tree.fns.push(sig);
            self.contract_fns(f, &m_node);
            self.trait_select_fns(i as u32, f);
        }
    }

    /// The hidden functions of trait method `f`'s contracts, if it has any
    /// (`contract.trait.1`): its `requires`, the values its `ensures` name with `old`, and its
    /// `ensures`, each taking its parameters as borrows, in the trait's file and scope, for each
    /// impl's method to call.
    fn contract_fns(&mut self, f: u32, node: &SyntaxNode) {
        let contracts: Vec<SyntaxNode> = node
            .children()
            .filter(|c| c.kind() == K::CONTRACT)
            .collect();
        if contracts.is_empty() {
            return;
        }
        let sig = self.tree.fns[f as usize].clone();
        let requires = contracts.iter().any(|c| c.token(K::REQUIRES_KW).is_some());
        let ensures: Vec<&SyntaxNode> = contracts
            .iter()
            .filter(|c| c.token(K::REQUIRES_KW).is_none())
            .collect();
        let olds = ensures.iter().any(|c| {
            c.descendants_of(|k| k == K::CALL_EXPR).iter().any(|d| {
                d.child(K::PATH_EXPR)
                    .is_some_and(|p| p.text().to_string().trim() == "old")
            })
        });
        // A borrow, or a number, `bool` or `char`, as it is; anything else as a borrow.
        let borrowed = |t: &Ty| match t {
            Ty::Ref(..) | Ty::Int | Ty::Num(_) | Ty::Bool | Ty::Char | Ty::Unit => t.clone(),
            t => Ty::reference(false, t.clone()),
        };
        let params: Vec<crate::items::ParamSig> = sig
            .params
            .iter()
            .map(|p| crate::items::ParamSig {
                ty: borrowed(&p.ty),
                mutable: false,
                from: Vec::new(),
                ..p.clone()
            })
            .collect();
        let hidden = |name: &str, part, params: Vec<crate::items::ParamSig>, ret: Ty| FnSig {
            name_range: sig.name_range,
            node: sig.node,
            container: sig.container,
            generics: sig.generics.clone(),
            params,
            ret,
            has_body: true,
            origin: sig.origin,
            kind: FnKind::Contract { of: f, part },
            ..FnSig::free(
                format!("{}::{name}", sig.name),
                sig.src,
                sig.module,
                sig.vis,
            )
        };
        // The parameters the `ensures` name outside `old(e)`.
        let named = |name: &str| {
            ensures.iter().any(|c| {
                c.descendants_of(|k| k == K::PATH_EXPR).iter().any(|d| {
                    d.text().to_string().trim() == name
                        && !d.ancestors().any(|a| {
                            a.kind() == K::CALL_EXPR
                                && a.child(K::PATH_EXPR)
                                    .is_some_and(|p| p.text().to_string().trim() == "old")
                        })
                })
            })
        };
        // A parameter that destructures is named by the names its pattern binds.
        let pattern_names = |p: &crate::items::ParamSig| -> Vec<String> {
            node.descendants_of(|k| k == K::PARAM)
                .into_iter()
                .find(|d| {
                    let r = d.text_range();
                    (r.start <= p.range.start && p.range.end <= r.end)
                        || (p.range.start <= r.start && r.end <= p.range.end)
                })
                .map(|d| {
                    // A name in a pattern is a one-segment path pattern, or `mut x`.
                    d.descendants_of(|k| matches!(k, K::IDENT_PAT | K::PATH_PAT))
                        .into_iter()
                        .map(|x| {
                            x.text()
                                .to_string()
                                .trim()
                                .trim_start_matches("mut ")
                                .to_string()
                        })
                        .filter(|n| !n.contains("::"))
                        .collect()
                })
                .unwrap_or_default()
        };
        let ensures_params: Vec<usize> = sig
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| match &p.name {
                Some(n) => named(n),
                None => pattern_names(p).iter().any(|n| named(n)),
            })
            .map(|(i, _)| i)
            .collect();
        let mut fns = crate::items::ContractFns {
            requires: None,
            olds: None,
            ensures: None,
            ensures_params: ensures_params.clone(),
        };
        if requires {
            fns.requires = Some(self.tree.fns.len() as u32);
            let h = hidden("requires", ContractPart::Requires, params.clone(), Ty::Bool);
            self.tree.fns.push(h);
        }
        // The olds' type is the tuple their function's body gives: an opaque result, which the
        // `ensures` function sees as it is (`contract.old.1`).
        let olds_ty = olds.then(|| {
            let index = self.tree.fns.len() as u32;
            let ty = Ty::Opaque(std::sync::Arc::new(crate::ty::OpaqueTy {
                func: index,
                args: sig.generics.identity().into(),
                name: "old values".into(),
            }));
            fns.olds = Some(index);
            let h = hidden("olds", ContractPart::Olds, params.clone(), ty.clone());
            self.tree.fns.push(h);
            ty
        });
        if !ensures.is_empty() {
            let mut ps: Vec<crate::items::ParamSig> =
                ensures_params.iter().map(|&i| params[i].clone()).collect();
            ps.push(crate::items::ParamSig {
                name: Some("result".to_string()),
                mutable: false,
                range: sig.name_range,
                ty: borrowed(&sig.ret),
                destructures: false,
                from: Vec::new(),
            });
            if let Some(t) = olds_ty {
                ps.push(crate::items::ParamSig {
                    name: Some("{olds}".to_string()),
                    mutable: false,
                    range: sig.name_range,
                    ty: t,
                    destructures: false,
                    from: Vec::new(),
                });
            }
            fns.ensures = Some(self.tree.fns.len() as u32);
            let h = hidden("ensures", ContractPart::Ensures, ps, Ty::Unit);
            self.tree.fns.push(h);
        }
        self.tree.fns[f as usize].contract_fns = Some(fns);
    }

    pub(super) fn impl_item(&mut self, src: Src, node: &SyntaxNode) {
        let origin = self.reporter.origin(src, node.text_range());
        self.unsupported_parts(src, node, false);
        let index = self.tree.impls.len() as u32;
        let (params, bounded) = self.params(src, origin, node.child(K::GENERIC_PARAMS), &[]);
        let header = self.impl_header(src, origin, node, &params);
        let (self_ty, trait_ref) = (&header.self_ty, header.trait_ref.as_ref());
        let scope = Scope {
            params: &params,
            self_ty: Some(self_ty.clone()),
            ..self.scope()
        };
        let mut ds = Vec::new();
        let mut preds = preds_of(node, &bounded, &scope, &mut ds);
        if src == Src::Derived {
            self.derived_preds(node, &params, &header, &mut preds);
        }
        ds.extend(unfixed_params(&params, &preds, &header));
        let members: Vec<SyntaxNode> = node
            .child(K::IMPL_BODY)
            .into_iter()
            .flat_map(|b| b.children().collect::<Vec<_>>())
            .collect();
        // The associated types see the impl's bounds: `type Fails = I::Fails | F::Fails;`.
        let scope = Scope {
            preds: &preds,
            ..scope
        };
        let assoc = self.impl_assoc(&members, &scope, trait_ref, self_ty, &mut ds);
        self.reporter.report(src, origin, ds);
        // A derive of a trait whose derive function is a template (`comptime.derive.1`), or an
        // impl a prelude derive function's `#[derive_for]` makes (`comptime.derive.for.1`): its
        // methods are the template's. Derived code that writes its own (a wrapped function's
        // `Args`, `attr.around.1`) keeps them.
        let derived = src == Src::Derived;
        let derive_for = derived
            .then(|| self.derive_for_of(node.text_range()))
            .flatten();
        let fn_free = members.iter().all(|m| m.kind() != K::FN_ITEM);
        let of_trait = trait_ref.and_then(|t| self.tree.traits[t.trait_ as usize].derive_by);
        let template = derive_for.or(of_trait).filter(|_| derived && fn_free);
        let generics = Generics {
            parent: params.len() as u32,
            params: params.clone(),
            preds: preds.clone(),
        };
        self.tree.impls.push(ImplDef {
            src,
            range: header.range,
            generics: Generics {
                params,
                parent: 0,
                preds,
            },
            trait_ref: trait_ref.cloned(),
            self_ty: self_ty.clone(),
            assoc: assoc.clone(),
            methods: Vec::new(),
            module: self.module,
            origin,
        });
        match template {
            Some(f) => self.template_methods(f, index, &generics, derive_for.is_some()),
            None => self.impl_methods(index, members, &generics),
        }
    }

    /// What the impl `node`, with the type parameters `params`, is of and for.
    fn impl_header(
        &mut self,
        src: Src,
        origin: Option<Origin>,
        node: &SyntaxNode,
        params: &[GenericParam],
    ) -> ImplHeader {
        let types: Vec<ast::Type> = node.children().filter_map(ast::Type::cast).collect();
        let is_trait = node.token(K::FOR_KW).is_some();
        let mut ds = Vec::new();
        if let Some(t) = node.token(K::UNSAFE_KW) {
            ds.push(Diagnostic::unsupported(t.text_range(), "an `unsafe` impl"));
        }
        let scope = Scope {
            params,
            ..self.scope()
        };
        let self_node = if is_trait {
            types.get(1)
        } else {
            types.first()
        };
        let self_ty = match self_node {
            Some(t) => resolve_type(t, &scope, &mut ds),
            None => Ty::Error,
        };
        let header_end = self_node.map_or(node.text_range().end, |t| t.syntax().text_range().end);
        let start = node
            .child_tokens()
            .find(|t| matches!(t.kind(), K::IMPL_KW | K::UNSAFE_KW))
            .map_or(node.text_range().start, |t| t.text_range().start);
        let range = TextRange::new(start, header_end);
        let trait_ref = if is_trait {
            types
                .first()
                .and_then(|t| t.syntax().child(K::PATH))
                .and_then(|p| {
                    // A default argument naming `Self` names the impl's type (`generic.default.1`).
                    let scope = Scope {
                        default_self: Some(self_ty.clone()),
                        ..scope.clone()
                    };
                    let r = trait_path(&p, &scope, &mut ds);
                    if let Some((_, fixed)) = &r
                        && !fixed.is_empty()
                    {
                        ds.push(Diagnostic::error(
                            Code::E0413,
                            p.text_range(),
                            "an impl defines associated types in its body, not in the trait's \
                             arguments",
                        ));
                    }
                    r.map(|(t, _)| t)
                })
        } else {
            None
        };
        self.reporter.report(src, origin, ds);
        // An impl of something that is not a trait is already reported; it is not inherent.
        let self_ty = match is_trait && trait_ref.is_none() {
            true => Ty::Error,
            false => self_ty,
        };
        ImplHeader {
            range,
            trait_ref,
            self_ty,
        }
    }

    /// Adds to `preds`, a derive's impl's bounds, those no one wrote.
    fn derived_preds(
        &self,
        node: &SyntaxNode,
        params: &[GenericParam],
        header: &ImplHeader,
        preds: &mut Vec<Pred>,
    ) {
        // A template's derive for a generic struct bounds each of its type parameters by the
        // trait, as the built-in derives do (`comptime.template.1`).
        if self.derive_for_of(node.text_range()).is_none()
            && let Some(t) = &header.trait_ref
            && self.tree.traits[t.trait_ as usize].derive_by.is_some()
        {
            for (k, p) in params.iter().enumerate().filter(|(_, p)| !p.konst) {
                preds.push(Pred {
                    ty: Ty::Param(k as u32, p.name.as_str().into()),
                    trait_ref: t.clone(),
                    assoc: Vec::new(),
                    control: 0,
                    from: Vec::new(),
                    range: p.range,
                });
            }
        }
        // A derive of a struct or enum with bounds has them too (`generic.bound.2`): its
        // parameters are the type's, in order.
        if let Ty::Adt(a, _, args) = &header.self_ty
            && args
                .iter()
                .enumerate()
                .all(|(k, t)| matches!(t, Ty::Param(i, _) if *i == k as u32))
        {
            for p in &self.tree.adts[*a as usize].generics.preds {
                if !preds
                    .iter()
                    .any(|q| q.ty == p.ty && q.trait_ref == p.trait_ref)
                {
                    preds.push(p.clone());
                }
            }
        }
    }

    /// The associated types an impl's `members` define, and those its trait gives a default, in
    /// the trait's order.
    fn impl_assoc(
        &self,
        members: &[SyntaxNode],
        scope: &Scope<'_>,
        trait_ref: Option<&TraitRef>,
        self_ty: &Ty,
        ds: &mut Vec<Diagnostic>,
    ) -> Vec<Option<Ty>> {
        let n_assoc = trait_ref.map_or(0, |t| self.tree.traits[t.trait_ as usize].assoc.len());
        let mut assoc: Vec<Option<Ty>> = vec![None; n_assoc];
        let defaults: Vec<Option<Ty>> = trait_ref.map_or_else(Vec::new, |t| {
            self.tree.traits[t.trait_ as usize].assoc_defaults.clone()
        });
        for m in members {
            if m.token(K::DEFAULT_KW).is_some() {
                ds.push(Diagnostic::unsupported(
                    m.text_range(),
                    "specialisation (`default`)",
                ));
            }
            if m.kind() == K::ASSOC_TYPE {
                let (n, r) = name_of(m);
                let Some(tr) = trait_ref else {
                    ds.push(Diagnostic::unsupported(
                        m.text_range(),
                        "an associated type in an inherent impl",
                    ));
                    continue;
                };
                let tdef = &self.tree.traits[tr.trait_ as usize];
                let Some(k) = tdef.assoc.iter().position(|(x, _)| *x == n) else {
                    ds.push(Diagnostic::error(
                        Code::E0408,
                        r,
                        format!("`{}` has no associated type `{n}`", tdef.name),
                    ));
                    continue;
                };
                // One type, or an error set (`type Fails = I::Fails | F::Fails;`).
                let written: Vec<ast::Type> = m.children().filter_map(ast::Type::cast).collect();
                let ty = match written.as_slice() {
                    [] => Ty::Error,
                    [t] => resolve_type(t, scope, ds),
                    ts => {
                        let mut members = Vec::new();
                        for t in ts {
                            let ty = resolve_type(t, scope, ds);
                            if super::error_type(&ty, t.syntax().text_range(), &members, ds) {
                                members.push(ty);
                            }
                        }
                        Ty::errors(members)
                    }
                };
                assoc[k] = Some(ty);
            }
        }
        // A packed struct's bits (`num.packed.1`): the integer as wide as its fields.
        if let Some(t) = trait_ref
            && self.tree.lang(Lang::Packed) == Some(t.trait_)
            && self.tree.is_packed(self_ty)
            && let Some(slot) = assoc.get_mut(0)
        {
            *slot = Some(self.tree.packed_bits(self_ty));
        }
        for (k, d) in defaults.into_iter().enumerate() {
            if let Some(slot @ None) = assoc.get_mut(k) {
                *slot = d;
            }
        }
        assoc
    }

    /// The methods and constants among `members` of impl `index`.
    fn impl_methods(&mut self, index: u32, members: Vec<SyntaxNode>, generics: &Generics) {
        let imp = &self.tree.impls[index as usize];
        let (src, origin, self_ty) = (imp.src, imp.origin, imp.self_ty.clone());
        let (trait_ref, assoc) = (imp.trait_ref.clone(), imp.assoc.clone());
        // A function and a method may share a name, told apart by `self`
        // (`item.impl.same-name.1`): two of one kind may not.
        let mut names: HashMap<(String, bool), TextRange> = HashMap::new();
        for m in members {
            let fn_node = ast::FnItem::cast(m.clone());
            let sig = if m.kind() == K::CONST_ITEM {
                self.const_sig_in(&m, src, Container::Impl(index), generics, Some(&self_ty))
            } else if let Some(f) = ast::FnItem::cast(m) {
                self.fn_sig(
                    &f,
                    src,
                    super::sigs::Declared {
                        container: Container::Impl(index),
                        parent: generics,
                        self_ty: Some(&self_ty),
                        impl_assoc: trait_ref.clone().map(|t| (t, assoc.clone())),
                    },
                )
            } else {
                continue;
            };
            let key = (sig.name.clone(), sig.self_kind.is_some());
            if let Some(first) = names.get(&key) {
                let d = Diagnostic::error(
                    Code::E0103,
                    sig.name_range,
                    format!("the method `{}` is defined twice", sig.name),
                )
                .with_label(*first, "first defined here");
                self.reporter.report(src, origin, vec![d]);
            } else {
                names.insert(key, sig.name_range);
            }
            let f = self.tree.fns.len() as u32;
            self.tree.impls[index as usize].methods.push(f);
            self.tree.fns.push(sig);
            if let Some(n) = &fn_node {
                self.impl_select_fns(index, f, n);
            }
        }
    }
}

/// What an impl is of and for.
struct ImplHeader {
    /// Where it is written: from `impl` to the type.
    range: TextRange,
    /// The trait, unless the impl is inherent.
    trait_ref: Option<TraitRef>,
    self_ty: Ty,
}

/// An error for each of an impl's `params` that nothing fixes. Every parameter must be fixed by
/// the self type or the trait's arguments, or by what a bound on such a parameter fixes
/// (`F: FnMut(A) -> B` fixes `B` by `F`).
fn unfixed_params(params: &[GenericParam], preds: &[Pred], header: &ImplHeader) -> Vec<Diagnostic> {
    let mut fixed: Vec<bool> = params
        .iter()
        .enumerate()
        .map(|(k, p)| {
            let me = Ty::Param(k as u32, p.name.as_str().into());
            header.self_ty.any(&|t| *t == me)
                || header
                    .trait_ref
                    .as_ref()
                    .is_some_and(|t| t.args.iter().any(|a| a.any(&|x| *x == me)))
        })
        .collect();
    loop {
        let mut more = false;
        for p in preds {
            let by_fixed = match &p.ty {
                Ty::Param(k, _) => fixed.get(*k as usize).copied().unwrap_or(true),
                _ => true,
            };
            if !by_fixed {
                continue;
            }
            for (_, t) in &p.assoc {
                for (k, f) in fixed.iter_mut().enumerate() {
                    let me = Ty::Param(k as u32, params[k].name.as_str().into());
                    if !*f && t.any(&|x| *x == me) {
                        *f = true;
                        more = true;
                    }
                }
            }
        }
        if !more {
            break;
        }
    }
    (params.iter().zip(fixed))
        .filter(|(_, fixed)| !fixed)
        .map(|(p, _)| {
            Diagnostic::error(
                Code::E0415,
                p.range,
                format!(
                    "`{}` is not used by the type or trait the impl is for, so nothing can say \
                     what it is",
                    p.name
                ),
            )
        })
        .collect()
}
