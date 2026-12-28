//! A property's body (`test.property.1`): `property "name" for f (a: A, b: B) { body }` is the
//! test `prop::check("name", |(a, b): (A, B)| { body })?`, with `prop` the mod its own mod
//! depends on by that name. A parameter of a refined type is made as a value of its base,
//! which `prop::within` takes into the refinement or leaves out. With no body, the closure
//! calls `f` with the parameters, and the call is `prop::check_contracts`, told by a closure
//! that calls `prop::site` at `f`'s name where a broken `requires` of that call is reported.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use super::{Binds, Lowerer};
use crate::collect::node_at;
use crate::hir::{ExprId, ExprKind, Local, LocalId, PatKind, Stmt};
use crate::items::{Def, TestSig};
use crate::{Code, Ty};

impl Lowerer<'_> {
    /// The body of the property `test`, whose source's root is `root`.
    pub(super) fn property(&mut self, test: &TestSig, root: &SyntaxNode) {
        let Some(item) =
            node_at(root, K::PROPERTY_ITEM, test.node).and_then(ast::PropertyItem::cast)
        else {
            return;
        };
        let range = item.syntax().text_range();
        let at = item
            .subject()
            .map_or(test.name_range, |p| p.syntax().text_range());
        let block = item.body();
        // With no body, it is its function's contracts that are tested.
        let bare = block
            .as_ref()
            .is_none_or(|b| b.syntax().children().next().is_none());
        let driver = if bare { "check_contracts" } else { "check" };
        let (Some(check), Some(within), Some(site)) = (
            self.prop_fn(driver),
            self.prop_fn("within"),
            self.prop_fn("site"),
        ) else {
            self.report(
                Code::E0101,
                test.name_range,
                "a property needs the mod `prop`: add `prop` to this mod's `[dependencies]`",
            );
            self.out.body.root = Some(self.missing(range));
            return;
        };

        let closure = self.alloc(ExprKind::Missing, range);
        let parent = self.closure.replace(closure);
        let mark = self.names.mark();
        let outer = self.names.enter_closure();
        let mut binds = Binds::default();
        let mut pats = Vec::new();
        let mut types = Vec::new();
        let mut lets = Vec::new();
        // What `f` is called with, where the property has no body: its parameters, by name.
        let mut named: Vec<Option<LocalId>> = Vec::new();
        let params: Vec<ast::Param> = item
            .params()
            .map(|l| l.params().collect())
            .unwrap_or_default();
        for p in &params {
            let here = p.syntax().text_range();
            let pat = match p.pat() {
                Some(pat) => self.pat(&pat, &mut binds),
                None => self.alloc_pat(PatKind::Missing, here),
            };
            named.push(match self.out.body.pats[pat].kind {
                PatKind::Bind { local, sub: None } => Some(local),
                _ => None,
            });
            let ty = match p.ty() {
                Some(t) => {
                    let mut ds = Vec::new();
                    let ty = crate::resolve::resolve_type(&t, &self.types, &mut ds);
                    self.out.diagnostics.extend(ds);
                    ty
                }
                None => {
                    self.report(
                        Code::E0405,
                        here,
                        "a property's parameter needs its type, which its values are made from",
                    );
                    Ty::Error
                }
            };
            if !matches!(ty, Ty::Refined(..)) {
                pats.push(pat);
                types.push(ty);
                continue;
            }
            // A refinement's values are its base's that are within it: innermost first.
            let mut chain = vec![ty.clone()];
            let mut base = self.items.base(&ty);
            while matches!(base, Ty::Refined(..)) {
                chain.push(base.clone());
                base = self.items.base(&base);
            }
            let hidden = self.out.body.locals.alloc(Local {
                name: "{value}".to_string(),
                mutable: false,
                range: here,
                closure: Some(closure),
            });
            pats.push(self.alloc_pat(
                PatKind::Bind {
                    local: hidden,
                    sub: None,
                },
                here,
            ));
            types.push(base);
            let mut value = self.alloc(ExprKind::Local(hidden), here);
            for refined in chain.into_iter().rev() {
                let callee = self.alloc(
                    ExprKind::Fn {
                        func: within,
                        args: vec![refined],
                    },
                    here,
                );
                value = self.alloc(
                    ExprKind::Call {
                        callee,
                        args: vec![value],
                    },
                    here,
                );
            }
            lets.push(Stmt::Let {
                pat,
                ty: Some(ty),
                init: Some(value),
                else_: None,
            });
        }
        self.bring_into_scope(binds);
        let inner = match (&block, bare) {
            (Some(b), false) => self.block(b),
            _ => self.subject_call(test, &named, at),
        };
        // Whatever the body's value, the closure's is nothing.
        lets.push(Stmt::Expr {
            expr: inner,
            semi: true,
            observe: false,
        });
        let body = self.alloc(
            ExprKind::Block {
                stmts: lets,
                tail: None,
                observe_tail: false,
            },
            range,
        );
        self.names.exit_closure(outer);
        self.names.restore(mark);
        self.closure = parent;
        // One parameter is the value made; more, or none, a tuple of them.
        let param = if pats.len() == 1 {
            (pats[0], Some(types.remove(0)))
        } else {
            let pat = self.alloc_pat(PatKind::Tuple { pats, rest: None }, range);
            (pat, Some(Ty::Tuple(types.into())))
        };
        self.out.body.exprs[closure].kind = ExprKind::Closure {
            params: vec![param],
            ret: None,
            body,
            parent,
        };

        let name = self.alloc(ExprKind::Str(test.name.clone()), test.name_range);
        let mut args = vec![name];
        if bare {
            let probe = self.value_closure(at, 0, |cx, _| {
                let callee = cx.fn_value_of(site, at);
                cx.alloc(
                    ExprKind::Call {
                        callee,
                        args: Vec::new(),
                    },
                    at,
                )
            });
            args.push(probe);
        }
        args.push(closure);
        let callee = self.fn_value_of(check, range);
        let call = self.alloc(ExprKind::Call { callee, args }, range);
        self.out.body.root = Some(self.alloc(ExprKind::Question(call), range));
    }

    /// The function `name` of the mod this one depends on as `prop`.
    fn prop_fn(&self, name: &str) -> Option<u32> {
        let path = [moddil_syntax::DEPS_ROOT, "prop", name];
        match self.items.path(self.types.module, &path) {
            Ok((Def::Fn(f), 3)) => Some(f),
            _ => None,
        }
    }

    /// Function `func` as a value, its type arguments inferred.
    fn fn_value_of(&mut self, func: u32, range: TextRange) -> ExprId {
        let generics = &self.items.fns[func as usize].generics;
        let want = generics.params.len() - generics.parent as usize;
        self.alloc(
            ExprKind::Fn {
                func,
                args: vec![Ty::Infer(Ty::HOLE); want],
            },
            range,
        )
    }

    /// The call of the property's function with its parameters `named`, each borrowed as the
    /// function takes it, reported at `at`.
    fn subject_call(&mut self, test: &TestSig, named: &[Option<LocalId>], at: TextRange) -> ExprId {
        // One that is not a function is reported where the property names it (E0101).
        let Some(subject) = test.subject else {
            return self.missing(at);
        };
        let sig = &self.items.fns[subject as usize];
        // How it takes each, its receiver first: by value, or borrowed.
        let takes: Vec<Option<bool>> = sig
            .params
            .iter()
            .map(|p| match &p.ty {
                Ty::Ref(mutable, _) => Some(*mutable),
                _ => None,
            })
            .collect();
        if takes.len() != named.len() {
            let name = sig.name.clone();
            let n = takes.len();
            self.report(
                Code::E0202,
                at,
                format!(
                    "a property with no body calls `{name}` with its parameters: `{name}` takes {n}, and the property has {}",
                    named.len()
                ),
            );
            return self.missing(at);
        }
        let mut args = Vec::new();
        for (local, borrowed) in named.iter().zip(takes) {
            let Some(local) = *local else {
                self.report(
                    Code::E0202,
                    at,
                    "a property with no body calls its function with its parameters, so each must be a name",
                );
                return self.missing(at);
            };
            let mut arg = self.alloc(ExprKind::Local(local), at);
            if let Some(mutable) = borrowed {
                // Borrowed to be changed, the value made is the property's own to change.
                if mutable {
                    self.out.body.locals[local].mutable = true;
                }
                arg = self.alloc(ExprKind::Ref { mutable, expr: arg }, at);
            }
            args.push(arg);
        }
        let callee = self.fn_value_of(subject, at);
        self.alloc(ExprKind::Call { callee, args }, at)
    }
}
