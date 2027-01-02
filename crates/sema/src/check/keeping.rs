//! What a closure may keep of what it is called with (`view.borrow.6`).
//!
//! A bound says it: `F: FnMut(T)` lets the closure keep the `T`, `F: FnMut(&Node)` only lends
//! it the `&Node`. One closure may be used through several: written for one function's
//! `F: FnMut(T)`, it is given on to another as a `G: FnMut(&Node)`, or is called as the
//! `dyn FnMut(&Node)` a generic function made of it. Each of those who call it relies on what
//! their own bound says, so a closure is held to the strictest of them all
//! ([`Checker::settle_keeping`]): each bound met in the body is recorded as its declaration
//! writes it, and, once the types are known, followed to the closures it is met by, through
//! the impls that meet it. A value of a type parameter is some caller's closure, held to what
//! the parameter's own bounds say: it is not used where less may be kept.

use moddil_cast::Fit;
use std::collections::HashMap;

use moddil_syntax::TextRange;

use crate::hir::ExprId;
use crate::items::{ItemTree, Keep, LangTrait, Pred, Seen};
use crate::traits::{Answer, Source, elaborate};
use crate::ty::TraitRef;
use crate::{Code, ImplId, Item, Ty};

use super::{Checker, index};

/// A bound a type must meet.
pub(super) struct Met {
    /// The bound, as its declaration writes it.
    pred: Pred,
    /// The type arguments it is met with.
    args: Vec<Ty>,
    /// Whether whoever calls the closure sees only the types it is called with, not the type
    /// parameters they were written as: a `dyn FnMut(T)`, which a caller that gives `&Node`
    /// for `T` calls as a `dyn FnMut(&Node)`.
    bare: bool,
    range: TextRange,
}

/// What the callers of a closure see of its parameters where they know them only as the types
/// `params`, which the code here may not know: of what may hold a borrow, nothing is kept.
fn bare(items: &ItemTree, params: &[Ty], owned: &[Ty]) -> Vec<Seen> {
    (params.iter())
        .map(|t| match items.seen_as(t) {
            seen if items.may_be_view_but(t, owned) => Seen {
                passed: true,
                held: true,
                keep: Keep::No,
                ..seen
            },
            seen => seen,
        })
        .collect()
}

/// The parameters' types a closure trait is asked for.
fn params_of(tr: &TraitRef) -> Option<Vec<Ty>> {
    match tr.args.first() {
        Some(Ty::Tuple(ts)) => Some(ts.to_vec()),
        Some(Ty::Unit) | None => Some(Vec::new()),
        Some(_) => None,
    }
}

impl Checker<'_> {
    /// The bound `pred` of a declaration is met with the type arguments `args`.
    pub(super) fn met(&mut self, pred: &Pred, args: &[Ty], range: TextRange) {
        self.met.push(Met {
            pred: pred.clone(),
            args: args.to_vec(),
            bare: false,
            range,
        });
    }

    /// `ty` is used as what `trait_ref` says and no more: as a `dyn` value, or an `impl Trait`
    /// result.
    pub(super) fn met_bare(&mut self, ty: &Ty, trait_ref: &TraitRef, range: TextRange) {
        self.met.push(Met {
            pred: Pred {
                ty: ty.clone(),
                trait_ref: trait_ref.clone(),
                assoc: Vec::new(),
                control: 0,
                from: Vec::new(),
                range,
            },
            args: Vec::new(),
            bare: true,
            range,
        });
    }

    /// Holds each closure of the body to the strictest of the bounds it is used through, and
    /// reports a value of a type parameter used where less may be kept than its own bound
    /// says (E0308).
    pub(super) fn settle_keeping(&mut self) {
        let items = self.items;
        let met = std::mem::take(&mut self.met);
        let bounded = match self.owner {
            Item::Fn(i) => items.closure_bounds(i),
            _ => Vec::new(),
        };
        if self.written.closures().is_empty() && bounded.is_empty() {
            return;
        }
        let owned = items.owned_by(&self.solver.env);
        // A closure written for no bound may keep what it is given, as its calls here see.
        let mut contracts: HashMap<ExprId, (Vec<Seen>, bool)> = HashMap::new();
        let mut at: HashMap<u32, ExprId> = HashMap::new();
        for &c in self.written.closures() {
            let Ty::Closure(t) = &self.out.expr_types[index(c)] else {
                continue;
            };
            at.insert(index(c).fit::<u32>(), c);
            let free = || {
                let keeping = |t: &Ty| Seen {
                    keep: Keep::Passed,
                    ..items.seen_as(t)
                };
                (t.params.iter().map(keeping).collect(), false)
            };
            let first = self.out.closure_seen.get(&c).cloned();
            contracts.insert(c, first.unwrap_or_else(free));
        }
        let mine = |t: &Ty| {
            items.holds_where(t, &|x| {
                matches!(x, Ty::Closure(c) if c.owner == self.owner)
                    || bounded.iter().any(|(t, _)| t == x)
            })
        };
        let mut asked: Vec<(ImplId, Vec<Ty>)> = Vec::new();
        let mut refused: Vec<(TextRange, Ty)> = Vec::new();
        let mut todo = met;
        while let Some(m) = todo.pop() {
            let args: Vec<Ty> = m.args.iter().map(|t| self.solver.deep(t)).collect();
            let whole = self.solver.deep(&m.pred.ty.subst(&args));
            let given = args.iter().any(&mine) || mine(&whole);
            if !given && !m.pred.trait_ref.args.iter().any(&mine) {
                continue;
            }
            // The bounds it implies too: `trait H<T>: FnMut(T)`.
            for p in elaborate(items, std::slice::from_ref(&m.pred)) {
                let ty = self.solver.deep(&p.ty.subst(&args));
                let solver = &mut self.solver;
                let tr = p.trait_ref.subst(&args).map(&mut |t| solver.deep(t));
                if self.closure_trait(tr.trait_).is_none() {
                    if !mine(&ty) && !tr.args.iter().any(&mine) {
                        continue;
                    }
                    // What the impl that meets it asks.
                    let saved = self.solver.table.clone();
                    let answer = self.solver.implements(&ty, &tr);
                    if let Answer::Yes(Source::Impl(i, with)) = answer {
                        let with: Vec<Ty> = with.iter().map(|t| self.solver.deep(t)).collect();
                        let key = (i, with);
                        if !asked.contains(&key) {
                            let preds = &items.impls[i].generics.preds;
                            todo.extend(preds.iter().map(|q| Met {
                                pred: q.clone(),
                                args: key.1.clone(),
                                bare: false,
                                range: m.range,
                            }));
                            asked.push(key);
                        }
                    }
                    self.solver.table = saved;
                    continue;
                }
                let seen = match params_of(&p.trait_ref) {
                    Some(ts) if !m.bare => p.seen(items, &ts),
                    _ => match params_of(&tr) {
                        Some(ts) => bare(items, &ts, &owned),
                        None => continue,
                    },
                };
                let once = items.lang(LangTrait::FnOnce) == Some(tr.trait_);
                if let Ty::Closure(c) = &ty {
                    if c.owner == self.owner
                        && let Some(of) = at.get(&c.expr)
                        && let Some((now, now_once)) = contracts.get_mut(of)
                        && now.len() == seen.len()
                    {
                        *now = now.iter().zip(&seen).map(|(a, b)| a.meet(b)).collect();
                        *now_once &= once;
                    }
                    continue;
                }
                let own = bounded.iter().find(|(t, _)| *t == ty);
                if let Some((_, own)) = own
                    && let Some(ts) = params_of(&tr)
                    && own.len() == seen.len()
                    && ts.len() == seen.len()
                {
                    let mut pairs = own.iter().zip(&seen).zip(&ts);
                    let keeps_more = pairs.any(|((a, b), t)| {
                        (items.is_view(t) || items.may_be_view_but(t, &owned)) && a.meet(b) != *a
                    });
                    if keeps_more && !refused.contains(&(m.range, ty.clone())) {
                        refused.push((m.range, ty));
                    }
                }
            }
        }
        self.out.closure_seen.extend(contracts);
        for (range, ty) in refused {
            self.report(
                Code::E0308,
                range,
                format!(
                    "a `{ty}` may keep more of what it is called with, by its bound here, than \
                     this use of it lets a closure keep: what it kept would outlive the call \
                     (where a type it is given holds no borrow, say so: `T: Owned`)"
                ),
            );
        }
    }
}
