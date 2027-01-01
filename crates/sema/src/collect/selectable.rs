//! The hidden parts of a `#[selectable]` trait method (`task.select.5`), for a `select` that
//! reaches it through a bound (`S: Source`), where which impl runs is known only once `S` is.
//!
//! The trait gets, for its method `take`, an associated type for what its channel carries
//! (`take::Received`) and two methods with no body: `take::{receiver}`, taking `take`'s
//! parameters and giving the receiver its body waits on (`&Receiver<Self::take::Received>`), and
//! `take::{rest}`, taking them and what was received (`Option<Self::take::Received>`) and giving
//! `take`'s result. Each impl's `take` fills them in from its own body, split as a selectable
//! function's is, and defines the associated type as what its receiver carries.

use crate::items::Lang;
use std::sync::Arc;

use moddil_syntax::ast::{self, AstNode};

use super::Collector;
use crate::items::{FnKind, FnSig, ParamSig};
use crate::lower::selectable::receive_first;
use crate::ty::AssocTy;
use crate::{Code, Diagnostic, Ty};

impl Collector<'_> {
    /// The hidden parts of trait `t`'s method `f`, if it is `#[selectable]`.
    pub(super) fn trait_select_fns(&mut self, t: u32, f: u32) {
        let sig = self.tree.fns[f as usize].clone();
        if !sig.selectable {
            return;
        }
        if sig.has_body {
            let d =
                Diagnostic::unsupported(sig.name_range, "a `#[selectable]` trait method's default");
            self.reporter.report(sig.src, sig.origin, vec![d]);
            return;
        }
        let k = self.tree.traits[t as usize].assoc.len() as u32;
        let name = format!("{}::Received", sig.name);
        let def = &mut self.tree.traits[t as usize];
        def.assoc.push((name.clone(), sig.name_range));
        def.assoc_defaults.push(None);
        let item = Ty::Assoc(Arc::new(AssocTy {
            self_ty: Ty::Param(0, "Self".into()),
            trait_ref: self.self_pred(t).trait_ref,
            index: k,
            name: name.into(),
        }));
        let fns = self.push_parts(f, &sig, &item);
        self.tree.traits[t as usize].methods.extend([fns.0, fns.1]);
    }

    /// The hidden parts of impl `index`'s method `f`, written `node`, if the trait's method it
    /// defines is `#[selectable]`: E0217 if it is not marked so too. A body that does not
    /// receive first is reported with the method (E0217), and its parts have none.
    pub(super) fn impl_select_fns(&mut self, index: u32, f: u32, node: &ast::FnItem) {
        let sig = self.tree.fns[f as usize].clone();
        let Some(tr) = self.tree.impls[index as usize].trait_ref.clone() else {
            return;
        };
        let def = &self.tree.traits[tr.trait_ as usize];
        let Some(m) = def
            .methods
            .iter()
            .copied()
            .find(|&m| self.tree.fns[m as usize].name == sig.name)
        else {
            return;
        };
        let Some((recv, _)) = self.tree.fns[m as usize].select_fns else {
            return;
        };
        if !sig.selectable {
            let d = Diagnostic::error(
                Code::E0217,
                sig.name_range,
                format!(
                    "`{}`'s `{}` is `#[selectable]`, so each impl's is too: mark it \
                     `#[selectable]`",
                    def.name, sig.name
                ),
            );
            // Its parts are still made: the impl is not also missing them.
            self.reporter.report(sig.src, sig.origin, vec![d]);
        }
        // What its receiver carries, from the type of the place it receives from.
        let item = node
            .body()
            .and_then(|b| receive_first(&b))
            .and_then(|(_, place)| self.place_ty(&sig, &place))
            .and_then(|t| self.received_item(&t))
            .unwrap_or(Ty::Error);
        let k = match &self.tree.fns[recv as usize].ret {
            Ty::Ref(_, r) => match &**r {
                Ty::Adt(_, _, args) => match args.first() {
                    Some(Ty::Assoc(a)) => Some(a.index as usize),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        if let Some(slot) = k.and_then(|k| self.tree.impls[index as usize].assoc.get_mut(k)) {
            *slot = Some(item.clone());
        }
        let fns = self.push_parts(f, &sig, &item);
        self.tree.impls[index as usize]
            .methods
            .extend([fns.0, fns.1]);
    }

    /// Adds method `f`'s (whose signature is `sig`) two hidden parts, for a receiver carrying
    /// `item`: its receiver and its rest, by index among the functions.
    fn push_parts(&mut self, f: u32, sig: &FnSig, item: &Ty) -> (u32, u32) {
        let (Some(rx), Some(opt)) = (self.tree.lang(Lang::Receiver), self.tree.lang(Lang::Option))
        else {
            return (f, f);
        };
        let part = |name: &str, rest: bool| FnSig {
            name_range: sig.name_range,
            node: sig.node,
            container: sig.container,
            generics: sig.generics.clone(),
            self_kind: sig.self_kind,
            params: sig.params.clone(),
            has_body: sig.has_body,
            origin: sig.origin,
            kind: FnKind::SelectPart { of: f, rest },
            ..FnSig::free(
                format!("{}::{name}", sig.name),
                sig.src,
                sig.module,
                sig.vis,
            )
        };
        let receiver = FnSig {
            ret: Ty::reference(
                false,
                Ty::Adt(rx, "Receiver".into(), vec![item.clone()].into()),
            ),
            // From any of the parameters: the place may be reached through any of them.
            ret_from: (0..sig.params.len() as u32).collect(),
            ..part("{receiver}", false)
        };
        let mut rest = part("{rest}", true);
        rest.params.push(ParamSig {
            name: Some("{received}".to_string()),
            mutable: false,
            range: sig.name_range,
            ty: Ty::Adt(opt, "Option".into(), vec![item.clone()].into()),
            destructures: false,
            from: Vec::new(),
        });
        rest.ret = sig.ret.clone();
        rest.ret_range = sig.ret_range;
        rest.fails = sig.fails.clone();
        rest.fails_range = sig.fails_range;
        rest.effects = sig.effects.clone();
        rest.control = sig.control;
        let at = self.tree.fns.len() as u32;
        self.tree.fns.push(receiver);
        self.tree.fns.push(rest);
        self.tree.fns[f as usize].select_fns = Some((at, at + 1));
        (at, at + 1)
    }

    /// The type of `place`, a parameter of `sig` or a field of one, as written: a borrow's
    /// fields are the borrowed value's.
    fn place_ty(&self, sig: &FnSig, place: &ast::Expr) -> Option<Ty> {
        match place {
            ast::Expr::Path(_) => {
                let name = place.syntax().text().to_string();
                let name = name.trim();
                sig.params
                    .iter()
                    .find(|p| p.name.as_deref() == Some(name))
                    .map(|p| p.ty.clone())
            }
            ast::Expr::Paren(_) => self.place_ty(sig, place.sub_exprs().first()?),
            ast::Expr::Field(_) => {
                let base = self.place_ty(sig, place.sub_exprs().first()?)?;
                let field = ast::member_name(place.syntax())?;
                let mut t = base;
                while let Ty::Ref(_, inner) = t {
                    t = (*inner).clone();
                }
                let Ty::Adt(a, _, args) = t else {
                    return None;
                };
                let def = self.tree.adts.get(a as usize)?;
                if def.is_enum {
                    return None;
                }
                def.variants
                    .first()?
                    .fields
                    .iter()
                    .find(|x| x.name == field.text())
                    .map(|x| x.ty.subst(&args))
            }
            _ => None,
        }
    }

    /// What a receiver of type `t` (or a borrow of one) carries.
    fn received_item(&self, t: &Ty) -> Option<Ty> {
        match t {
            Ty::Ref(_, inner) => self.received_item(inner),
            Ty::Adt(a, _, args) if Some(*a) == self.tree.lang(Lang::Receiver) => {
                args.first().cloned()
            }
            _ => None,
        }
    }
}
