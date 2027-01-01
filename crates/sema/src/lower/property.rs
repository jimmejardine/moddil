//! A property's body (`test.property.1`): `property "name" for f (a: A, b: B) { body }` is the
//! test `prop::holds("name", |(a, b): (A, B)| { body })?`, with `prop` the mod its own mod
//! depends on by that name. A parameter of a refined type is made as a value of its base, which
//! `prop::within` takes into the refinement or leaves out. Where one has `#[prop(range = a..b)]`
//! or `#[prop(by = f)]` (`test.property.7`), the call is `prop::holds_from`, given a tuple of
//! where each one's values come from: `prop::range`, `prop::by`, or `prop::any` for one that
//! does not say. With no body, the closure calls `f` with the parameters, and the call is
//! `prop::holds_contracts`, told by a closure that calls `prop::site` at `f`'s name where a broken
//! `requires` of that call is reported.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use super::{Binds, Lowerer};
use crate::collect::node_at;
use crate::hir::{ExprId, ExprKind, Local, LocalId, PatKind, Stmt};
use crate::items::{Def, TestSig};
use crate::{Code, Ty};

/// Where a parameter's values come from.
enum From {
    /// Its type's `Arbitrary`.
    Any,
    /// `#[prop(range = low..high)]`: the ends, and whether the last is one of them.
    Range(ast::Expr, ast::Expr, bool),
    /// `#[prop(by = f)]`.
    By(ast::Expr),
}

impl Lowerer<'_> {
    /// A body that does nothing.
    pub(super) fn nothing(&mut self) {
        let block = ExprKind::Block {
            stmts: Vec::new(),
            tail: None,
            observe_tail: false,
        };
        self.out.body.root = Some(self.alloc(block, TextRange::new(0, 0)));
    }

    /// The body of the property `test`, whose source's root is `root`.
    pub(super) fn property(&mut self, test: &TestSig, root: &SyntaxNode) {
        // One that is not written has its function's parameters (`test.property.8`).
        let item = node_at(root, K::PROPERTY_ITEM, test.node).and_then(ast::PropertyItem::cast);
        if item.is_none() && !test.implied {
            return;
        }
        let item = item.filter(|_| !test.implied);
        let range = item
            .as_ref()
            .map_or(test.name_range, |i| i.syntax().text_range());
        let at = item
            .as_ref()
            .and_then(ast::PropertyItem::subject)
            .map_or(test.name_range, |p| p.syntax().text_range());
        let block = item.as_ref().and_then(ast::PropertyItem::body);
        // Whether a parameter says where its values come from.
        let said = item
            .as_ref()
            .and_then(ast::PropertyItem::params)
            .is_some_and(|l| l.params().any(|p| !ast::attrs(p.syntax()).is_empty()));
        let driver = match (test.implied, test.bare, said) {
            (true, _, _) => "keeps_contracts",
            (_, true, false) => "holds_contracts",
            (_, true, true) => "holds_contracts_from",
            (_, false, false) => "holds",
            (_, false, true) => "holds_from",
        };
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
        // Where each one's values come from, of what type, and where that is said.
        let mut sources: Vec<(From, Ty, TextRange)> = Vec::new();
        // What `f` is called with, where the property has no body: its parameters, by name.
        let mut named: Vec<Option<LocalId>> = Vec::new();
        let params: Vec<ast::Param> = item
            .as_ref()
            .and_then(ast::PropertyItem::params)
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
            let (from, said) = self.values_of(p);
            // What a function gives is the refined type's own; a range is of its base.
            if !matches!(ty, Ty::Refined(..)) || matches!(from, From::By(_)) {
                sources.push((from, ty.clone(), said));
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
            sources.push((from, base.clone(), said));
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
        if test.implied
            && let Some(f) = test.subject
        {
            for p in &self.items.fns[f as usize].params {
                let ty = crate::collect::implied::made_as(self.items, &p.ty);
                let local = self.out.body.locals.alloc(Local {
                    name: p.name.clone().unwrap_or_else(|| "_".to_string()),
                    mutable: false,
                    range: at,
                    closure: Some(closure),
                });
                pats.push(self.alloc_pat(PatKind::Bind { local, sub: None }, at));
                named.push(Some(local));
                types.push(ty);
            }
        }
        self.bring_into_scope(binds);
        let inner = match (&block, test.bare) {
            (Some(b), false) => self.block(b),
            _ => self.subject_call(test, &named, at),
        };
        // An error it fails with is one it may: only a trap breaks it.
        let inner = if test.implied {
            let marked = self.alloc(ExprKind::Pass(inner), at);
            let tried = self.alloc(
                ExprKind::Try {
                    body: marked,
                    catch: None,
                },
                at,
            );
            self.alloc(ExprKind::Discard(tried), at)
        } else {
            inner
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
        if said {
            let mut sources: Vec<ExprId> = sources
                .into_iter()
                .map(|(from, ty, at)| self.source_of(&from, ty, at))
                .collect();
            args.push(if sources.len() == 1 {
                sources.remove(0)
            } else {
                self.alloc(ExprKind::Tuple(sources), range)
            });
        }
        if test.bare {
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

    /// Where the values of parameter `p` come from (`test.property.7`), and where that is said.
    fn values_of(&mut self, p: &ast::Param) -> (From, TextRange) {
        let here = p.syntax().text_range();
        let mut from = From::Any;
        let mut said = here;
        for attr in ast::attrs(p.syntax()) {
            let at = attr.syntax().text_range();
            if !attr.is("prop") {
                self.report(
                    Code::E1014,
                    at,
                    "a property's parameter has only the attribute `prop`",
                );
                continue;
            }
            let found = attr.input().and_then(|i| self.generator(&i));
            match found {
                Some(f) if matches!(from, From::Any) => (from, said) = (f, at),
                _ => self.report(
                    Code::E1014,
                    at,
                    "where a parameter's values come from is said once: `#[prop(range = low..high)]`, \
                     or `low..=high`, or `#[prop(by = f)]` with `f` a function of a `&mut prop::Gen`",
                ),
            }
        }
        (from, said)
    }

    /// What `input`, of a parameter's `#[prop(…)]`, says: `(range = low..high)` or `(by = f)`.
    fn generator(&self, input: &SyntaxNode) -> Option<From> {
        // The expression's tokens are an attribute's: they are parsed as an expression where
        // they are, in a source of spaces, so that its ranges are the file's.
        const OPEN: &str = "fn f(){";
        let range = input.text_range();
        let inner = self
            .text
            .get(range.start as usize + 1..range.end as usize - 1)?;
        let (key, value) = inner.split_once('=')?;
        let start = range.start as usize + 1 + key.len() + 1;
        let mut source = " ".repeat(start.checked_sub(OPEN.len())?);
        source.push_str(OPEN);
        source.push_str(value);
        source.push('}');
        let parsed = moddil_syntax::parse(&source);
        if !parsed.errors().is_empty() {
            return None;
        }
        let body = (parsed.syntax().descendants().into_iter()).find_map(ast::Block::cast)?;
        let mut all = body.syntax().children().filter_map(ast::Expr::cast);
        let (e, None) = (all.next()?, all.next()) else {
            return None;
        };
        match (key.trim(), &e) {
            ("range", ast::Expr::Range(_)) => match e.operands() {
                (Some(low), Some(high)) => {
                    let last = ast::operator(e.syntax()).is_some_and(|t| t.text() == "..=");
                    Some(From::Range(low, high, last))
                }
                _ => None,
            },
            ("by", _) => Some(From::By(e)),
            _ => None,
        }
    }

    /// The `prop::Source` of values of `ty` that `from` says, reported at `at`.
    fn source_of(&mut self, from: &From, ty: Ty, at: TextRange) -> ExprId {
        let (name, args) = match from {
            From::Any => ("any", Vec::new()),
            From::Range(low, high, last) => {
                let (low, high) = (self.expr(low), self.expr(high));
                (
                    "range",
                    vec![low, high, self.alloc(ExprKind::Bool(*last), at)],
                )
            }
            From::By(f) => ("by", vec![self.expr(f)]),
        };
        let Some(func) = self.prop_fn(name) else {
            return self.missing(at);
        };
        let mut types = vec![ty];
        if matches!(from, From::By(_)) {
            types.push(Ty::Infer(Ty::HOLE));
        }
        let callee = self.alloc(ExprKind::Fn { func, args: types }, at);
        self.alloc(ExprKind::Call { callee, args }, at)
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
        // How it takes each, its receiver first: by value, or borrowed, and then whether as a
        // slice of it.
        let takes: Vec<Option<(bool, bool)>> = sig
            .params
            .iter()
            .map(|p| match &p.ty {
                Ty::Ref(mutable, t) => Some((*mutable, matches!(**t, Ty::Slice(_)))),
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
            if let Some((mutable, slice)) = borrowed {
                // Borrowed to be changed, the value made is the property's own to change.
                if mutable {
                    self.out.body.locals[local].mutable = true;
                }
                if slice {
                    arg = self.alloc(
                        ExprKind::Slice {
                            base: arg,
                            start: None,
                            end: None,
                            inclusive: false,
                        },
                        at,
                    );
                }
                arg = self.alloc(ExprKind::Ref { mutable, expr: arg }, at);
            }
            args.push(arg);
        }
        let callee = self.fn_value_of(subject, at);
        self.alloc(ExprKind::Call { callee, args }, at)
    }
}
