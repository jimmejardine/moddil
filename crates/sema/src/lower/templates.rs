//! Lowering a derive's template (`comptime.template.1`): in a method instantiated from a derive
//! function, `inline for f in fields(t) { … }` is the block once per field of the struct, and
//! `f` names that field there: `f.name` is its name, `x.[f]` and `[f]: e` the field itself,
//! `f.is_refined()` whether its type is a refinement and `f.new(e)` that refinement's `new`.
//! `if const c { … } else { … }` is the branch `c` chooses, `c` being such reflection. What
//! comes out is ordinary HIR, checked like hand-written code.

use crate::items::{LangTrait, LangType};
use moddil_cast::Fit;
use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use super::Lowerer;
use crate::hir::{Arm, ExprId, ExprKind, Local, PatKind, Stmt};
use crate::reflect::{Predicate, Subject};
use crate::{AdtId, Code, FnId, Ty};

/// A field: of variant `variant` (0 for a struct or a tuple), the `k`th.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FieldRef {
    pub(super) variant: u32,
    pub(super) k: u32,
}

/// In an arm of the match `inline for v in variants(t) { if v.is(x) { … } }` lowers to: `x` as
/// written, the variant it is there, and the local each of its fields is bound to, once used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Known {
    base: String,
    variant: u32,
    locals: Vec<Option<crate::hir::LocalId>>,
}

/// What a name an `inline for` binds reflects: a field, or an enum's variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reflect {
    Field(FieldRef),
    Variant(u32),
}

impl Lowerer<'_> {
    /// What a reflected name `node` (a path of one name) stands for, if it is one.
    fn reflected_any(&self, node: &SyntaxNode) -> Option<Reflect> {
        if node.kind() != K::PATH_EXPR {
            return None;
        }
        let path = node.child(K::PATH)?;
        let segs = ast::Path::cast(path)?.segments();
        let [name] = segs.as_slice() else {
            return None;
        };
        self.reflected
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, r)| *r)
    }

    /// The field a reflected name `node` stands for, if it names a field.
    pub(super) fn reflected(&self, node: &SyntaxNode) -> Option<FieldRef> {
        match self.reflected_any(node)? {
            Reflect::Field(f) => Some(f),
            Reflect::Variant(_) => None,
        }
    }

    /// The variant a reflected name `node` stands for, if it names a variant
    /// (`comptime.template.variant.1`).
    pub(super) fn reflected_variant(&self, node: &SyntaxNode) -> Option<u32> {
        match self.reflected_any(node)? {
            Reflect::Variant(v) => Some(v),
            Reflect::Field(_) => None,
        }
    }

    /// For a struct literal `node` whose path is a reflected variant (`v { [f]: e, … }`): the
    /// template's enum and that variant (`comptime.template.variant.1`).
    pub(super) fn variant_literal(&self, node: &SyntaxNode) -> Option<(AdtId, u32)> {
        let path = node.child(K::PATH).and_then(ast::Path::cast)?;
        let segs = path.segments();
        let [one] = segs.as_slice() else {
            return None;
        };
        let v = self
            .reflected
            .iter()
            .rev()
            .find(|(n, _)| n == one)
            .and_then(|(_, r)| match r {
                Reflect::Variant(v) => Some(*v),
                Reflect::Field(_) => None,
            })?;
        Some((self.template_enum()?, v))
    }

    /// `t.name`, for `base` the template's parameter: the name of the type it is instantiated
    /// for, as written in its declaration, without type arguments (`comptime.template.1`).
    pub(super) fn template_name(&self, base: &SyntaxNode) -> Option<String> {
        if !self.names_template(base) {
            return None;
        }
        let t = self.template?;
        Some(match t.adt {
            Some(adt) => self.items.adts[adt].name.clone(),
            None => t.ty.to_string(),
        })
    }

    /// For `base` the template's parameter, `t`: the doc comment of the type the template is
    /// instantiated for (`comptime.template.doc.1`); a built-in type or a tuple has none.
    pub(super) fn template_doc(&self, base: &SyntaxNode) -> Option<String> {
        if !self.names_template(base) {
            return None;
        }
        let t = self.template?;
        Some(
            t.adt
                .map(|adt| self.items.adts[adt].doc.clone())
                .unwrap_or_default(),
        )
    }

    /// The name that stands for the template's type here: the template's parameter, or in a
    /// part of it, the part's (`comptime.template.part.1`); empty if the part has none.
    pub(super) fn template_var(&self) -> &str {
        self.types.template.map_or("", |(var, _)| var)
    }

    /// Whether `node` is the template's parameter, `t`.
    pub(super) fn names_template(&self, node: &SyntaxNode) -> bool {
        self.template.is_some_and(|_| {
            node.kind() == K::PATH_EXPR && node.text().trim() == self.template_var()
        })
    }

    /// The enum the template is instantiated for, if it is one.
    fn template_enum(&self) -> Option<AdtId> {
        let adt = self.template?.adt?;
        self.items.adts[adt].is_enum.then_some(adt)
    }

    /// How many fields the template's type has: a struct's, or a tuple's elements, named `0`,
    /// `1`, …; `None` for a type with none to reflect on (an enum has variants instead).
    fn field_count(&self) -> Option<u32> {
        let t = self.template?;
        if self.template_enum().is_some() {
            return None;
        }
        match (t.adt, &t.ty) {
            (Some(adt), _) => Some(self.items.variant(adt, 0).fields.len().fit::<u32>()),
            (None, Ty::Tuple(elems)) => Some(elems.len().fit::<u32>()),
            _ => None,
        }
    }

    /// Field `f` of the template's type (of its variant, for an enum): its name and its type. A
    /// tuple's elements are named `0`, `1`, …
    pub(super) fn field_of(&self, f: FieldRef) -> (String, Ty) {
        let FieldRef { variant, k } = f;
        if let Some(t) = self.template
            && t.adt.is_none()
            && let Ty::Tuple(elems) = &t.ty
        {
            let ty = elems.get(k as usize).cloned().unwrap_or(Ty::Error);
            return (k.to_string(), ty);
        }
        let Some((t, adt)) = self.template.and_then(|t| t.adt.map(|a| (t, a))) else {
            return (String::new(), Ty::Error);
        };
        let name = self
            .items
            .variant(adt, variant)
            .fields
            .get(k as usize)
            .map(|f| f.name.clone())
            .unwrap_or_default();
        let ty = self
            .items
            .field_types(&t.ty, variant)
            .get(k as usize)
            .cloned()
            .unwrap_or(Ty::Error);
        (name, ty)
    }

    /// What `inline for`'s head ranges over, and the name it binds: `inline for f in fields(t)`;
    /// for an enum, `inline for v in variants(t)`, and in one, `inline for f in fields(v)`
    /// (`comptime.template.variant.1`). The name, and what it reflects each time. E1007
    /// otherwise.
    fn inline_head(&mut self, node: &SyntaxNode) -> Option<(String, Vec<Reflect>)> {
        let range = node.text_range();
        let var = self.template_var();
        if self.template.is_none() {
            self.report(
                Code::E1007,
                range,
                "`inline for` unrolls only in a derive's template (`comptime.template.1`)",
            );
            return None;
        }
        let name = node
            .children()
            .find_map(ast::Pat::cast)
            .filter(|p| matches!(p.syntax().kind(), K::IDENT_PAT | K::PATH_PAT))
            .map(|p| p.syntax().text().trim().to_string());
        let iter = node.children().find_map(ast::Expr::cast);
        let head: String = iter
            .as_ref()
            .map(|e| {
                e.syntax()
                    .text()
                    .to_string()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect()
            })
            .unwrap_or_default();
        let fields_of_t = head == format!("fields({var})");
        let variants_of_t = head == format!("variants({var})");
        // `fields(v)`, for a reflected variant `v`: that variant's fields.
        let of_variant = head
            .strip_prefix("fields(")
            .and_then(|r| r.strip_suffix(')'))
            .and_then(|v| {
                self.reflected
                    .iter()
                    .rev()
                    .find(|(n, _)| n == v)
                    .and_then(|(_, r)| match r {
                        Reflect::Variant(k) => Some(*k),
                        Reflect::Field(_) => None,
                    })
            });
        if let (Some(n), Some(v), Some(adt)) = (&name, of_variant, self.template_enum()) {
            let count = self.items.variant(adt, v).fields.len().fit::<u32>();
            let each = (0..count)
                .map(|k| Reflect::Field(FieldRef { variant: v, k }))
                .collect();
            return Some((n.clone(), each));
        }
        match name {
            Some(n) if fields_of_t => {
                let Some(count) = self.field_count() else {
                    let why = if self.template_enum().is_some() {
                        format!(
                            "an enum has no fields to unroll over: its variants are \
                             `variants({var})` (`comptime.template.variant.1`)"
                        )
                    } else {
                        "a template for a built-in type other than a tuple has no fields to \
                         unroll over (`comptime.derive.for.1`)"
                            .to_string()
                    };
                    self.report(Code::E1007, range, why);
                    return None;
                };
                let each = (0..count)
                    .map(|k| Reflect::Field(FieldRef { variant: 0, k }))
                    .collect();
                Some((n, each))
            }
            Some(n) if variants_of_t => {
                let Some(adt) = self.template_enum() else {
                    self.report(
                        Code::E1007,
                        range,
                        "only an enum has variants to unroll over (`comptime.template.variant.1`)",
                    );
                    return None;
                };
                let count = self.items.adts[adt].variants.len().fit::<u32>();
                Some((n, (0..count).map(Reflect::Variant).collect()))
            }
            _ => {
                self.report(
                    Code::E1007,
                    range,
                    format!(
                        "`inline for` is written `inline for f in fields({var})`: once for \
                         each field, `f` naming it"
                    ),
                );
                None
            }
        }
    }

    /// `inline for f in fields(t) { … }`: the block once for each field, in order, as a block
    /// of those blocks.
    pub(super) fn inline_for(&mut self, node: &SyntaxNode) -> ExprId {
        let range = node.text_range();
        let Some((name, each)) = self.inline_head(node) else {
            return self.missing(range);
        };
        let Some(block) = node.child(K::BLOCK).and_then(ast::Block::cast) else {
            return self.missing(range);
        };
        if let Some((x, then)) = self.variant_switch(&block, &name, &each) {
            return self.variant_match(range, &name, &each, &x, &then);
        }
        let mut stmts = Vec::new();
        for r in each {
            self.reflected.push((name.clone(), r));
            let expr = self.block(&block);
            self.reflected.pop();
            stmts.push(Stmt::Expr {
                expr,
                semi: true,
                observe: false,
            });
        }
        self.alloc(
            ExprKind::Block {
                stmts,
                tail: None,
                observe_tail: false,
            },
            range,
        )
    }

    /// For an `inline for v in variants(t)` whose block is only `if v.is(x) { … }`, with `x` a
    /// name: `x`, and the `if`'s block.
    fn variant_switch(
        &self,
        block: &ast::Block,
        name: &str,
        each: &[Reflect],
    ) -> Option<(ast::Expr, ast::Expr)> {
        if each.is_empty() || !each.iter().all(|r| matches!(r, Reflect::Variant(_))) {
            return None;
        }
        if !block.stmts().is_empty() {
            return None;
        }
        let tail = block.tail_expr()?;
        let ast::Expr::If(_) = &tail else {
            return None;
        };
        if tail.syntax().token(K::CONST_KW).is_some() {
            return None;
        }
        let [cond, then] = tail.sub_exprs().try_into().ok()?;
        let ast::Expr::MethodCall(_) = &cond else {
            return None;
        };
        let receiver = cond.sub_exprs().into_iter().next()?;
        let is_v = receiver.syntax().kind() == K::PATH_EXPR
            && receiver.syntax().text().trim() == name
            && ast::member_name(cond.syntax()).is_some_and(|m| m.text() == "is");
        let args: Vec<ast::Expr> = cond
            .syntax()
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .map(|l| l.args().filter_map(|a| a.expr()).collect())
            .unwrap_or_default();
        match args.as_slice() {
            [x] if is_v && x.syntax().kind() == K::PATH_EXPR => Some((x.clone(), then)),
            _ => None,
        }
    }

    /// `inline for v in variants(t) { if v.is(x) { body } }` as one match on `x`: an arm for each
    /// variant, binding the fields `x.[f]` reads in its body, which then reads those bindings.
    fn variant_match(
        &mut self,
        range: TextRange,
        name: &str,
        each: &[Reflect],
        x: &ast::Expr,
        body: &ast::Expr,
    ) -> ExprId {
        let Some(adt) = self.template_enum() else {
            return self.missing(range);
        };
        let scrutinee = self.expr(x);
        let base = x.syntax().text().trim().to_string();
        let mut arms = Vec::new();
        for r in each {
            let Reflect::Variant(k) = *r else {
                continue;
            };
            let count = self.items.variant(adt, k).fields.len();
            self.reflected.push((name.to_string(), *r));
            self.known.push(Known {
                base: base.clone(),
                variant: k,
                locals: vec![None; count],
            });
            let lowered = self.expr(body);
            let known = self.known.pop().expect("pushed above");
            self.reflected.pop();
            let pat = self.known_pat(adt, &known, range);
            arms.push(Arm {
                pat,
                guard: None,
                body: lowered,
            });
        }
        self.alloc(ExprKind::Match { scrutinee, arms }, range)
    }

    /// The pattern of the variant of enum `adt` that `known` says a value is, which binds the
    /// fields the code lowered with it known read.
    fn known_pat(&mut self, adt: AdtId, known: &Known, range: TextRange) -> crate::hir::PatId {
        let mut fields = Vec::new();
        for (i, local) in known.locals.iter().enumerate() {
            if let Some(local) = *local {
                let bind = self.alloc_pat(PatKind::Bind { local, sub: None }, range);
                fields.push((i.fit::<u32>(), bind));
            }
        }
        let variant = known.variant;
        let pat = PatKind::Adt {
            adt,
            variant,
            fields,
        };
        self.alloc_pat(pat, range)
    }

    /// `if v.is(x) { a } else { b }`, for a reflected variant `v` and `x` a name, as
    /// `match x { V { … } => a, _ => b }`: in `a`, `x.[f]` reads the arm's binding of the field.
    /// `None` for any other `if`.
    pub(super) fn variant_if(&mut self, node: &SyntaxNode, e: &ast::Expr) -> Option<ExprId> {
        let range = node.text_range();
        let adt = self.template_enum()?;
        let subs = e.sub_exprs();
        let (cond, then) = (subs.first()?, subs.get(1)?);
        let ast::Expr::MethodCall(_) = cond else {
            return None;
        };
        if !ast::member_name(cond.syntax()).is_some_and(|m| m.text() == "is") {
            return None;
        }
        let v = self.reflected_variant(cond.sub_exprs().into_iter().next()?.syntax())?;
        let args: Vec<ast::Expr> = cond
            .syntax()
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .map(|l| l.args().filter_map(|a| a.expr()).collect())
            .unwrap_or_default();
        let [x] = args.as_slice() else {
            return None;
        };
        if x.syntax().kind() != K::PATH_EXPR {
            return None;
        }
        let scrutinee = self.expr(x);
        let count = self.items.variant(adt, v).fields.len();
        self.known.push(Known {
            base: x.syntax().text().trim().to_string(),
            variant: v,
            locals: vec![None; count],
        });
        let yes = self.expr(then);
        let known = self.known.pop().expect("pushed above");
        // An enum's only variant is every value of it: there is no arm for the others, which
        // no value would reach (W0201, reported in the template), so an `else` that is written
        // is no part of the impl, as the branch an `if const` does not take is none.
        let only = self.items.adts[adt].variants.len() == 1;
        let no = match subs.get(2) {
            _ if only => None,
            Some(other) => Some(self.expr(other)),
            None => Some(self.alloc(ExprKind::Unit, range)),
        };
        let pat = self.known_pat(adt, &known, range);
        let mut arms = vec![Arm {
            pat,
            guard: None,
            body: yes,
        }];
        if let Some(no) = no {
            let wild = self.alloc_pat(PatKind::Wild, range);
            arms.push(Arm {
                pat: wild,
                guard: None,
                body: no,
            });
        }
        Some(self.alloc(ExprKind::Match { scrutinee, arms }, range))
    }

    /// For `x.[f]` in an arm of such a match, where `x` is that arm's variant: the local field
    /// `f` is bound to there, made on first use.
    fn known_field(&mut self, base: &ast::Expr, f: FieldRef, range: TextRange) -> Option<ExprId> {
        let text = base.syntax().text().trim().to_string();
        let closure = self.closure;
        let i = self
            .known
            .iter()
            .rposition(|k| k.base == text && k.variant == f.variant)?;
        let local = match self.known[i].locals.get(f.k as usize).copied().flatten() {
            Some(l) => l,
            None => {
                let l = self.out.body.locals.alloc(Local {
                    name: "{field}".to_string(),
                    mutable: false,
                    range,
                    closure,
                });
                *self.known[i].locals.get_mut(f.k as usize)? = Some(l);
                l
            }
        };
        let value = self.alloc(ExprKind::Local(local), range);
        Some(self.alloc(ExprKind::Deref(value), range))
    }

    /// A struct literal's fields, as names, where each name is, and values: `name: e` and
    /// `name`, and in a template `[f]: e` and `inline for f in fields(t) { … }`.
    pub(super) fn struct_inits(&mut self, node: &SyntaxNode) -> Vec<(String, TextRange, ExprId)> {
        let mut out = Vec::new();
        for init in node.children() {
            let init_range = init.text_range();
            match init.kind() {
                K::FIELD_INIT => {
                    if init.token(K::DOT_DOT).is_some() {
                        self.error(crate::Diagnostic::unsupported(
                            init_range,
                            "struct update syntax",
                        ));
                        continue;
                    }
                    let Some(name_tok) = ast::member_name(&init) else {
                        continue;
                    };
                    let name = name_tok.text().to_string();
                    let value = match init.children().find_map(ast::Expr::cast) {
                        Some(v) => self.expr(&v),
                        None => match self.lookup(&name) {
                            Some(l) => self.alloc(ExprKind::Local(l), name_tok.text_range()),
                            None => {
                                self.report(
                                    Code::E0101,
                                    name_tok.text_range(),
                                    format!("there is nothing called `{name}` here"),
                                );
                                self.missing(init_range)
                            }
                        },
                    };
                    out.push((name, name_tok.text_range(), value));
                }
                K::REFLECTED_FIELD_INIT => {
                    let exprs: Vec<ast::Expr> =
                        init.children().filter_map(ast::Expr::cast).collect();
                    let field = exprs.first().and_then(|e| self.reflected(e.syntax()));
                    let value = match exprs.get(1) {
                        Some(v) => self.expr(v),
                        None => self.missing(init_range),
                    };
                    match field {
                        Some(k) => {
                            let (name, _) = self.field_of(k);
                            out.push((name, init_range, value));
                        }
                        None => self.report(
                            Code::E1007,
                            init_range,
                            "`[f]: e` gives a reflected field `f`: one an `inline for` names",
                        ),
                    }
                }
                K::INLINE_FOR_FIELDS => {
                    let Some((name, each)) = self.inline_head(&init) else {
                        continue;
                    };
                    if each.iter().any(|r| matches!(r, Reflect::Variant(_))) {
                        self.report(
                            Code::E1007,
                            init_range,
                            "a struct literal's `inline for` unrolls over fields: `fields(t)`, \
                             or `fields(v)` for a variant `v`",
                        );
                        continue;
                    }
                    for r in each {
                        self.reflected.push((name.clone(), r));
                        let inner = self.struct_inits(&init);
                        self.reflected.pop();
                        out.extend(inner);
                    }
                }
                K::SPREAD => {
                    self.error(crate::Diagnostic::unsupported(
                        init_range,
                        "struct update syntax",
                    ));
                }
                _ => {}
            }
        }
        out
    }

    /// `x.[f]`: field `f` of `x`.
    pub(super) fn reflected_field(&mut self, node: &SyntaxNode) -> ExprId {
        let range = node.text_range();
        let exprs: Vec<ast::Expr> = node.children().filter_map(ast::Expr::cast).collect();
        // In an arm where `x` is known to be the field's variant: the arm's binding.
        if let (Some(b), Some(f)) = (
            exprs.first(),
            exprs.get(1).and_then(|f| self.reflected(f.syntax())),
        ) && self.template_enum().is_some()
            && let Some(e) = self.known_field(b, f, range)
        {
            return e;
        }
        let base = match exprs.first() {
            Some(b) => self.expr(b),
            None => self.missing(range),
        };
        match exprs.get(1).and_then(|f| self.reflected(f.syntax())) {
            // A variant's field: `x` is a borrow of an enum value, and the field is reached
            // through a match (`comptime.template.variant.1`). If `x` is another variant, it
            // traps.
            Some(f) if self.template_enum().is_some() => self.variant_field(base, f, range),
            Some(k) => {
                let (name, _) = self.field_of(k);
                self.alloc(
                    ExprKind::Field {
                        base,
                        name,
                        name_range: range,
                    },
                    range,
                )
            }
            None => {
                self.report(
                    Code::E1007,
                    range,
                    "`x.[f]` names a reflected field `f`: one an `inline for` names",
                );
                self.missing(range)
            }
        }
    }

    /// Field `f` of `base`, a borrow of a value of the template's enum that is `f`'s variant:
    /// `*match base { V { k: x, .. } => x, _ => { assert(false); loop {} } }`, a place of the
    /// field's type.
    fn variant_field(&mut self, base: ExprId, f: FieldRef, range: TextRange) -> ExprId {
        let Some(adt) = self.template_enum() else {
            return self.missing(range);
        };
        let local = self.out.body.locals.alloc(Local {
            name: "{field}".to_string(),
            mutable: false,
            range,
            closure: self.closure,
        });
        let bind = self.alloc_pat(PatKind::Bind { local, sub: None }, range);
        let pat = self.alloc_pat(
            PatKind::Adt {
                adt,
                variant: f.variant,
                fields: vec![(f.k, bind)],
            },
            range,
        );
        let wild = self.alloc_pat(PatKind::Wild, range);
        let value = self.alloc(ExprKind::Local(local), range);
        let no = self.alloc(ExprKind::Bool(false), range);
        let assert = self.alloc(ExprKind::Assert(no), range);
        let empty = self.alloc(
            ExprKind::Block {
                stmts: Vec::new(),
                tail: None,
                observe_tail: false,
            },
            range,
        );
        let never = self.alloc(ExprKind::Loop { body: empty }, range);
        let trap = self.alloc(
            ExprKind::Block {
                stmts: vec![Stmt::Expr {
                    expr: assert,
                    semi: true,
                    observe: false,
                }],
                tail: Some(never),
                observe_tail: false,
            },
            range,
        );
        let projected = self.alloc(
            ExprKind::Match {
                scrutinee: base,
                arms: vec![
                    Arm {
                        pat,
                        guard: None,
                        body: value,
                    },
                    Arm {
                        pat: wild,
                        guard: None,
                        body: trap,
                    },
                ],
            },
            range,
        );
        self.alloc(ExprKind::Deref(projected), range)
    }

    /// `f.name` of reflected field `k`: its name, as text; `f.type_name`, its type's
    /// (`comptime.template.field.2`).
    pub(super) fn reflected_member(
        &mut self,
        k: FieldRef,
        member: &str,
        range: TextRange,
    ) -> ExprId {
        if member == "name" {
            let (name, _) = self.field_of(k);
            return self.alloc(ExprKind::Str(name), range);
        }
        if member == "type_name" {
            let (_, ty) = self.field_of(k);
            return self.alloc(ExprKind::Str(ty.to_string()), range);
        }
        // `f.doc`: its doc comment (`comptime.template.doc.1`); a tuple's element has none.
        if member == "doc" {
            let doc = self.field_def(k).map(|f| f.doc.clone()).unwrap_or_default();
            return self.alloc(ExprKind::Str(doc), range);
        }
        if member == "ty" {
            self.report(
                Code::E1007,
                range,
                "`f.ty` is the field's type, a value of type `type`: a block names it, `const \
                 F: type = f.ty;`, and uses the name where a type is written",
            );
            return self.missing(range);
        }
        self.report(
            Code::E1007,
            range,
            format!(
                "a reflected field has `name`, `type_name`, `ty`, `doc`, `is_pub()`, \
                 `is_refined()`, `is_option()`, `is_default()`, `new(e)`, `has_attr(\"k\")`, \
                 `attr(\"k\")` and `attr_or(\"k\", e)`, not `{member}`"
            ),
        );
        self.missing(range)
    }

    /// The declaration of reflected field `k`, if it is a struct's or a variant's.
    fn field_def(&self, k: FieldRef) -> Option<&crate::items::FieldDef> {
        let adt = self.template.and_then(|t| t.adt)?;
        self.items.variant(adt, k.variant).fields.get(k.k as usize)
    }

    /// Whether reflected field `k` is `pub` (`comptime.template.field.2`): one of an enum's
    /// variants, or of a tuple, is as visible as its type, so it is.
    fn field_is_pub(&self, k: FieldRef) -> bool {
        let Some(adt) = self.template.and_then(|t| t.adt) else {
            return true;
        };
        if self.items.adts[adt].is_enum {
            return true;
        }
        self.items
            .variant(adt, k.variant)
            .fields
            .get(k.k as usize)
            .is_some_and(|f| matches!(f.vis, crate::items::Vis::Pub))
    }

    /// `v.name` of reflected variant `k`: its name, as text (`comptime.template.variant.1`).
    pub(super) fn variant_member(&mut self, k: u32, member: &str, range: TextRange) -> ExprId {
        if member == "name"
            && let Some(adt) = self.template_enum()
        {
            let name = self.items.variant(adt, k).name.clone();
            return self.alloc(ExprKind::Str(name), range);
        }
        // `v.doc`: its doc comment (`comptime.template.doc.1`).
        if member == "doc"
            && let Some(adt) = self.template_enum()
        {
            let doc = self.items.variant(adt, k).doc.clone();
            return self.alloc(ExprKind::Str(doc), range);
        }
        // `v.index`: the variant's place in the enum's order, from 0, as an `int`.
        if member == "index" {
            return self.alloc(ExprKind::Int(i128::from(k).into()), range);
        }
        self.report(
            Code::E1007,
            range,
            format!(
                "a reflected variant has `name`, `index`, `doc`, `is(x)` and `make()`, not \
                 `{member}`"
            ),
        );
        self.missing(range)
    }

    /// `v.is(x)` and `v.make()` of reflected variant `k`: whether `x` is that variant, and its
    /// value (`comptime.template.variant.1`).
    pub(super) fn variant_call(
        &mut self,
        k: u32,
        method: &str,
        args: &[ast::Expr],
        range: TextRange,
    ) -> ExprId {
        let Some(adt) = self.template_enum() else {
            return self.missing(range);
        };
        let attrs = self.items.variant(adt, k).attrs.clone();
        let what = format!(
            "the variant `{}` of `{}`",
            self.items.variant(adt, k).name,
            self.template.map(|t| t.ty.to_string()).unwrap_or_default()
        );
        if let Some(e) = self.attr_call(&attrs, &what, method, args, range) {
            return e;
        }
        let ty_args = match self.template.map(|t| &t.ty) {
            Some(Ty::Adt(_, _, args)) => args.to_vec(),
            _ => Vec::new(),
        };
        match (method, args) {
            ("make", []) if !self.items.variant(adt, k).fields.is_empty() => {
                self.report(
                    Code::E1007,
                    range,
                    "`v.make()` makes a unit variant; this one has fields, so it is written \
                     `v { inline for f in fields(v) { [f]: e, } }`",
                );
                self.missing(range)
            }
            ("make", []) => self.alloc(
                ExprKind::Adt {
                    adt,
                    variant: k,
                    fields: Vec::new(),
                    args: ty_args,
                },
                range,
            ),
            ("is", [x]) => {
                let scrutinee = self.expr(x);
                let pat = self.alloc_pat(
                    PatKind::Adt {
                        adt,
                        variant: k,
                        fields: Vec::new(),
                    },
                    range,
                );
                let yes = self.alloc(ExprKind::Bool(true), range);
                let mut arms = vec![Arm {
                    pat,
                    guard: None,
                    body: yes,
                }];
                // An enum's only variant is every value of it: an arm for the others would be
                // one no value reaches (W0201), reported in the template.
                if self.items.adts[adt].variants.len() > 1 {
                    let wild = self.alloc_pat(PatKind::Wild, range);
                    let no = self.alloc(ExprKind::Bool(false), range);
                    arms.push(Arm {
                        pat: wild,
                        guard: None,
                        body: no,
                    });
                }
                self.alloc(ExprKind::Match { scrutinee, arms }, range)
            }
            _ => {
                self.report(
                    Code::E1007,
                    range,
                    format!("a reflected variant has `name`, `is(x)` and `make()`, not `{method}`"),
                );
                self.missing(range)
            }
        }
    }

    /// The key the string literal `e` names, if the template's derive function reads it
    /// (`comptime.derive.reads.1`): else E1007, and `None`.
    fn attr_key(&mut self, e: &ast::Expr) -> Option<String> {
        let range = e.syntax().text_range();
        let key = match e {
            ast::Expr::Literal(_) => e
                .syntax()
                .child_tokens()
                .find(|t| t.kind() == K::STRING)
                .and_then(|t| crate::lower::text::string_value(t.text()).ok()),
            _ => None,
        };
        let Some(key) = key else {
            self.report(
                Code::E1007,
                range,
                "an attribute's key is named by a string literal: `f.attr(\"rename\")`",
            );
            return None;
        };
        let reads = self
            .template
            .map(|t| t.reads.as_slice())
            .unwrap_or_default();
        if !reads
            .iter()
            .any(|(_, keys)| keys.iter().any(|k| k.name == key))
        {
            self.report(
                Code::E1007,
                range,
                format!(
                    "this derive function reads no key `{key}`: it names the attributes it \
                     reads and their keys (`#[reads(name({key}))]`)"
                ),
            );
            return None;
        }
        Some(key)
    }

    /// Whether key `key` is written among `attrs`, in an attribute the template's derive
    /// function reads; and its value, if it has one.
    fn attr_value(
        &self,
        attrs: &[crate::items::AttrUse],
        key: &str,
    ) -> Option<Option<crate::items::AttrValue>> {
        let reads = self
            .template
            .map(|t| t.reads.as_slice())
            .unwrap_or_default();
        crate::items::attr_key(attrs, reads, key).cloned()
    }

    /// The attributes written on the type the template is instantiated for
    /// (`comptime.derive.reads.2`): none on a built-in type.
    fn type_attrs(&self) -> Vec<crate::items::AttrUse> {
        self.template
            .and_then(|t| t.adt)
            .map(|adt| self.items.adts[adt].attrs.clone())
            .unwrap_or_default()
    }

    /// `t.has_attr("key")`, `t.attr("key")`, `t.attr_or("key", e)` and `t.error("why")`, for
    /// `receiver` the template's parameter: the attributes of the type it is instantiated for
    /// (`comptime.template.attrs.1`). `None` if the call is none of them.
    pub(super) fn type_attr_call(
        &mut self,
        receiver: &SyntaxNode,
        method: &str,
        args: &[ast::Expr],
        range: TextRange,
    ) -> Option<ExprId> {
        if !self.names_template(receiver) {
            return None;
        }
        if let ("new", [literal]) = (method, args) {
            return Some(self.type_new(literal, range));
        }
        let attrs = self.type_attrs();
        let what = format!(
            "`{}`",
            self.template.map(|t| t.ty.to_string()).unwrap_or_default()
        );
        self.attr_call(&attrs, &what, method, args, range)
    }

    /// `t.new(t { … })` (`comptime.template.new.1`): `Ok` of the struct, or `Err` of the first
    /// of its invariants that the fields' values break, as text, there then being no such struct
    /// made. It is a call of the struct's hidden function that asks them.
    fn type_new(&mut self, literal: &ast::Expr, range: TextRange) -> ExprId {
        let made = self.expr(literal);
        let own = (literal.syntax().child(K::PATH))
            .is_some_and(|p| p.text().trim() == self.template_var());
        let fields = match &self.out.body.exprs[made].kind {
            ExprKind::Adt { fields, .. } if own => Some(fields.clone()),
            ExprKind::Tuple(_) if own => None,
            _ => {
                let why = "`t.new(…)` is given a literal of the type, `t { … }`";
                self.report(Code::E1007, range, why);
                return self.missing(range);
            }
        };
        let ty = self.template.map_or(Ty::Error, |t| t.ty.clone());
        let adt = self.template.and_then(|t| t.adt);
        let asks = adt.and_then(|a| Some((self.items.adts[a].made?, fields?)));
        let Some((func, fields)) = asks else {
            return self.made_or_clause(&ty, 0, made, range);
        };
        let count = self.items.fns[func].params.len();
        let whole = fields.len() == count
            && (fields.iter().enumerate()).all(|(i, (k, _))| i.fit::<u32>() == *k);
        let linear = crate::traits::Solver::new(self.items, &[]).is_linear(&ty);
        if !whole || linear {
            let why = if linear {
                "`t.new(…)` drops the fields whose values break an invariant, and a linear \
                 type's are not dropped"
            } else {
                "`t.new(…)` is given each field once, in the order they are declared"
            };
            self.report(Code::E1007, range, why);
            return self.missing(range);
        }
        let Ty::Adt(_, _, given) = &ty else {
            return self.missing(range);
        };
        let callee = ExprKind::Fn {
            func,
            args: given.to_vec(),
        };
        let callee = self.alloc(callee, range);
        let args = fields.into_iter().map(|(_, e)| e).collect();
        self.alloc(ExprKind::Call { callee, args }, range)
    }

    /// `x.has_attr("key")`, `x.attr("key")`, `x.attr_or("key", e)` and `x.error("why")` of a
    /// reflected field or variant, or of the type, `what` (``the field `n` of `T` ``), whose
    /// attributes are `attrs` (`comptime.template.field.4`); `None` if `method` is none of
    /// them.
    fn attr_call(
        &mut self,
        attrs: &[crate::items::AttrUse],
        what: &str,
        method: &str,
        args: &[ast::Expr],
        range: TextRange,
    ) -> Option<ExprId> {
        use crate::items::AttrValue;
        // `x.error("why")`: the type cannot be derived as its attributes ask.
        if let ("error", [why]) = (method, args) {
            let message = match why {
                ast::Expr::Literal(_) => why
                    .syntax()
                    .child_tokens()
                    .find(|t| t.kind() == K::STRING)
                    .and_then(|t| crate::lower::text::string_value(t.text()).ok()),
                _ => None,
            };
            match message {
                Some(m) => self.report(Code::E1013, range, format!("{what}: {m}")),
                None => self.report(
                    Code::E1007,
                    range,
                    "`error(\"why\")` takes a string literal",
                ),
            }
            return Some(self.missing(range));
        }
        let (key, or) = match (method, args) {
            ("has_attr" | "attr", [key]) => (key, None),
            ("attr_or", [key, or]) => (key, Some(or)),
            _ => return None,
        };
        let Some(key) = self.attr_key(key) else {
            return Some(self.missing(range));
        };
        let found = self.attr_value(attrs, &key);
        if method == "has_attr" {
            return Some(self.alloc(ExprKind::Bool(found.is_some()), range));
        }
        Some(match (found, or) {
            (Some(Some(v)), _) => {
                let kind = match v {
                    // A function, as its path names it where the attribute is written
                    // (`comptime.derive.reads.3`).
                    AttrValue::Fn(func, given) => {
                        let sig = &self.items.fns[func];
                        let own = sig.generics.params.len() - sig.generics.parent as usize;
                        let callee = ExprKind::Fn {
                            func,
                            args: given.unwrap_or_else(|| vec![Ty::Infer(Ty::HOLE); own]),
                        };
                        // A const's value: a call of it (`comptime.derive.reads.6`).
                        if sig.is_const_item() {
                            let callee = self.alloc(callee, range);
                            ExprKind::Call {
                                callee,
                                args: Vec::new(),
                            }
                        } else {
                            callee
                        }
                    }
                    // A function of a type, found as one written `Type::name` is; a const of
                    // one is its value, a call of it (`comptime.derive.reads.6`).
                    AttrValue::Assoc(ty, name, args) => {
                        let callee = ExprKind::AssocFn {
                            ty,
                            name,
                            name_range: range,
                            args,
                        };
                        let konst = self.template.is_some_and(|t| {
                            t.reads
                                .iter()
                                .flat_map(|(_, keys)| keys)
                                .any(|k| k.name == key && k.ty == Some(crate::items::KeyTy::Const))
                        });
                        if konst {
                            let callee = self.alloc(callee, range);
                            let call = self.alloc(
                                ExprKind::Call {
                                    callee,
                                    args: Vec::new(),
                                },
                                range,
                            );
                            self.out.body.const_paths.insert(call);
                            return Some(call);
                        }
                        callee
                    }
                    // A trait's function, for the type its use gives it.
                    AttrValue::TraitFn(trait_, func, args) => {
                        let n = self.items.traits[trait_].generics.params.len();
                        ExprKind::TraitFn {
                            trait_,
                            func,
                            trait_args: vec![Ty::Infer(Ty::HOLE); n - 1],
                            args,
                        }
                    }
                    // A path that names no function, reported where it is written.
                    AttrValue::Path(_) => ExprKind::Missing,
                    AttrValue::Type(_) => {
                        self.report(
                            Code::E1007,
                            range,
                            format!(
                                "`{key}` is a type, a value of type `type`: a block names it, \
                                 `const W: type = f.attr(\"{key}\");`, and uses the name where \
                                 a type is written"
                            ),
                        );
                        ExprKind::Missing
                    }
                    AttrValue::Str(s) => ExprKind::Str(s),
                    AttrValue::Int(n) => ExprKind::Int(i128::from(n).into()),
                    AttrValue::Bool(b) => ExprKind::Bool(b),
                    AttrValue::Char(c) => ExprKind::Char(c),
                };
                self.alloc(kind, range)
            }
            (Some(None), _) => {
                self.report(
                    Code::E1007,
                    range,
                    format!(
                        "`{key}` is written without a value here: `has_attr(\"{key}\")` says \
                         whether it is written"
                    ),
                );
                self.missing(range)
            }
            (None, Some(or)) => self.expr(or),
            (None, None) => {
                self.report(
                    Code::E1007,
                    range,
                    format!(
                        "`{key}` is not written here: ask `has_attr(\"{key}\")` with `if \
                         const`, or give what it is without it, `attr_or(\"{key}\", e)`"
                    ),
                );
                self.missing(range)
            }
        })
    }

    /// The attributes written on what `receiver` names in a template: its parameter, a
    /// reflected variant or a reflected field; and how a message names it.
    fn attrs_of(&self, receiver: &SyntaxNode) -> Option<Vec<crate::items::AttrUse>> {
        if self.names_template(receiver) {
            Some(self.type_attrs())
        } else if let Some(v) = self.reflected_variant(receiver) {
            let adt = self.template_enum()?;
            Some(self.items.variant(adt, v).attrs.clone())
        } else {
            let k = self.reflected(receiver)?;
            Some(
                self.field_def(k)
                    .map(|f| f.attrs.clone())
                    .unwrap_or_default(),
            )
        }
    }

    /// `const W: type = e;` among a template's block's statements, the `CONST_ITEM` `node`:
    /// `W` names the type `e` is, from there to the block's end (`comptime.type.2`).
    pub(super) fn type_const(&mut self, node: &SyntaxNode) {
        let Some(name) = node
            .descendants_of(|k| k == K::NAME)
            .first()
            .map(|n| n.text().trim().to_string())
            .or_else(|| node.token(K::IDENT).map(|t| t.text().to_string()))
        else {
            return;
        };
        let ty = match node.children().find_map(ast::Expr::cast) {
            Some(e) => self.type_value(&e).unwrap_or(Ty::Error),
            None => Ty::Error,
        };
        self.types.named.push((name, ty));
    }

    /// The type `node`, an expression, names if it is the name a block gave one with `const W:
    /// type = …;` (`comptime.type.2`): the innermost so called.
    pub(super) fn named_type(&self, node: &SyntaxNode) -> Option<Ty> {
        let text = node.text().to_string();
        let name = text.trim();
        self.types
            .named
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, ty)| ty.clone())
    }

    /// The type the expression `e` is, a value of type `type` (`comptime.type.2`): `f.ty`, an
    /// attribute's key declared `type` (`x.attr("k")`, `x.attr_or("k", e)`), or a type's
    /// name. E1007 otherwise, and `None`.
    fn type_value(&mut self, e: &ast::Expr) -> Option<Ty> {
        let node = e.syntax();
        let range = node.text_range();
        match e {
            ast::Expr::Paren(_) => {
                let inner = e.sub_exprs().into_iter().next()?;
                return self.type_value(&inner);
            }
            // `f.ty`: a reflected field's type.
            ast::Expr::Field(_) => {
                let base = e.sub_exprs().into_iter().next()?;
                if let Some(k) = self.reflected(base.syntax())
                    && ast::member_name(node).is_some_and(|m| m.text() == "ty")
                {
                    return Some(self.field_of(k).1);
                }
            }
            ast::Expr::MethodCall(_) => {
                let method = ast::member_name(node).map(|m| m.text().to_string());
                let receiver = e.sub_exprs().into_iter().next()?;
                let args: Vec<ast::Expr> = node
                    .child(K::ARG_LIST)
                    .and_then(ast::ArgList::cast)
                    .map(|l| l.args().filter_map(|a| a.expr()).collect())
                    .unwrap_or_default();
                // `W.arg(k)`: the `k`th type argument of a type, `T` of an `Option<T>`.
                if method.as_deref() == Some("arg")
                    && let [k] = args.as_slice()
                {
                    let ty = self.type_value(&receiver)?;
                    let k = k.syntax().text().to_string();
                    let given = match &ty {
                        Ty::Adt(_, _, xs) | Ty::Refined(_, _, xs) | Ty::Tuple(xs) => xs.to_vec(),
                        _ => Vec::new(),
                    };
                    let found = k.trim().parse::<usize>().ok().and_then(|k| given.get(k));
                    if found.is_none() {
                        self.report(
                            Code::E1007,
                            range,
                            format!(
                                "`arg` takes the number of a type argument, from 0, and this \
                                 type has {}",
                                given.len()
                            ),
                        );
                    }
                    return found.cloned();
                }
                let or = match (method.as_deref(), args.as_slice()) {
                    (Some("attr"), [_]) => Some(None),
                    (Some("attr_or"), [_, or]) => Some(Some(or.clone())),
                    _ => None,
                };
                if let (Some(or), Some(attrs)) = (or, self.attrs_of(receiver.syntax())) {
                    let key = self.attr_key(&args[0])?;
                    return match (self.attr_value(&attrs, &key), or) {
                        (Some(Some(crate::items::AttrValue::Type(ty))), _) => Some(ty),
                        (Some(_), _) => {
                            self.report(
                                Code::E1007,
                                range,
                                format!(
                                    "`{key}` is no type here: a key whose value is one is \
                                     declared so, `#[reads(name({key}: type))]`"
                                ),
                            );
                            None
                        }
                        (None, Some(or)) => self.type_value(&or),
                        (None, None) => {
                            self.report(
                                Code::E1007,
                                range,
                                format!(
                                    "`{key}` is not written here: ask `has_attr(\"{key}\")` \
                                     with `if const`, or give the type it is without it, \
                                     `attr_or(\"{key}\", f.ty)`"
                                ),
                            );
                            None
                        }
                    };
                }
            }
            // A type's name: the template's parameter, `Self`, one a block named, or a type
            // the template's module names.
            ast::Expr::Path(_) => {
                if let Some(segs) = node
                    .child(K::PATH)
                    .and_then(|p| crate::resolve::path_segments(&p))
                {
                    let mut ds = Vec::new();
                    let ty = crate::resolve::path_type(&segs, range, &self.types, &mut ds);
                    self.out.diagnostics.extend(ds);
                    return (ty != Ty::Error).then_some(ty);
                }
            }
            _ => {}
        }
        self.report(
            Code::E1007,
            range,
            "a type as a value is a reflected field's `f.ty`, the value of a key declared \
             `type` (`f.attr(\"k\")`, `f.attr_or(\"k\", f.ty)`), a type's name, or a type \
             argument of one of these (`f.ty.arg(0)`)",
        );
        None
    }

    /// The hidden const that is reflected field `k`'s default value, if it has one
    /// (`item.struct.default.1`).
    fn field_default(&self, k: FieldRef) -> Option<FnId> {
        self.field_def(k)
            .and_then(|f| f.default_value)
            .and_then(|(_, func)| func)
    }

    /// The default the refinement `ty` has from its base (`comptime.template.field.6`), made with
    /// its `new`, a call that may fail: of its base's default, made so too, and its error passed
    /// on, where that is a refinement that has it from its own base. `None` if `ty` has none from
    /// it.
    fn inherited_default(&mut self, ty: &Ty, range: TextRange) -> Option<ExprId> {
        let trait_ref = self.items.lang_ref(LangTrait::Default)?;
        let func = *self.items.traits[trait_ref.trait_].methods.first()?;
        let mut solver = crate::traits::Solver::new(self.items, &[]);
        let mut news = Vec::new();
        let mut of = ty.clone();
        while let Ty::Refined(t, _, given) = &of
            && solver.inherits(&of, &trait_ref)
            && let Some(r) = &self.items.types[*t].refinement
        {
            news.push((r.new, given.to_vec()));
            of = self.items.base(&of);
        }
        if news.is_empty() {
            return None;
        }
        let callee = ExprKind::TraitFn {
            trait_: trait_ref.trait_,
            func,
            trait_args: Vec::new(),
            args: None,
        };
        let callee = self.alloc(callee, range);
        let args = Vec::new();
        let mut made = self.alloc(ExprKind::Call { callee, args }, range);
        for (k, (func, args)) in news.into_iter().rev().enumerate() {
            if k > 0 {
                made = self.alloc(ExprKind::Question(made), range);
            }
            let callee = self.alloc(ExprKind::Fn { func, args }, range);
            let args = vec![made];
            made = self.alloc(ExprKind::Call { callee, args }, range);
        }
        Some(made)
    }

    /// `f.is_refined()` and `f.new(e)` of reflected field `k`, and its attributes
    /// (`comptime.template.field.4`).
    pub(super) fn reflected_call(
        &mut self,
        k: FieldRef,
        method: &str,
        args: &[ast::Expr],
        range: TextRange,
    ) -> ExprId {
        let attrs = self
            .field_def(k)
            .map(|f| f.attrs.clone())
            .unwrap_or_default();
        let what = format!(
            "the field `{}` of `{}`",
            self.field_of(k).0,
            self.template.map(|t| t.ty.to_string()).unwrap_or_default()
        );
        if let Some(e) = self.attr_call(&attrs, &what, method, args, range) {
            return e;
        }
        let (_, ty) = self.field_of(k);
        // The refinement's `new`, with the arguments the field's type gives the refinement
        // (`NonEmpty<int>`'s `T`).
        let refined = match &ty {
            Ty::Refined(t, _, given) => self.items.types[*t]
                .refinement
                .as_ref()
                .map(|r| (r.new, given.to_vec())),
            _ => None,
        };
        match (method, args) {
            ("is_refined", []) => self.alloc(ExprKind::Bool(refined.is_some()), range),
            // Whether the field has a default value, and the value: a use of its hidden
            // const, computed where the template's code is (`comptime.template.field.5`).
            ("has_default", []) => {
                let has = self.field_default(k).is_some();
                self.alloc(ExprKind::Bool(has), range)
            }
            ("default", []) => match self.field_default(k) {
                Some(func) => {
                    // Of a type that names a type parameter, that of the template's type.
                    let args = match self.template.map(|t| &t.ty) {
                        Some(Ty::Adt(_, _, args))
                            if !self.items.fns[func].generics.params.is_empty() =>
                        {
                            args.to_vec()
                        }
                        _ => Vec::new(),
                    };
                    let callee = self.alloc(ExprKind::Fn { func, args }, range);
                    self.alloc(
                        ExprKind::Call {
                            callee,
                            args: Vec::new(),
                        },
                        range,
                    )
                }
                None => {
                    self.report(
                        Code::E1007,
                        range,
                        "`f.default()` is a field's default value; this field has none (ask \
                         `f.has_default()` with `if const`)",
                    );
                    self.missing(range)
                }
            },
            ("new", [arg]) => match refined {
                Some((new, given)) => {
                    let callee = self.alloc(
                        ExprKind::Fn {
                            func: new,
                            args: given,
                        },
                        range,
                    );
                    let arg = self.expr(arg);
                    self.alloc(
                        ExprKind::Call {
                            callee,
                            args: vec![arg],
                        },
                        range,
                    )
                }
                None => {
                    self.report(
                        Code::E1007,
                        range,
                        "`f.new(e)` makes a refined field's value; this field's type is no \
                         refinement (ask `f.is_refined()` with `if const`)",
                    );
                    self.missing(range)
                }
            },
            ("inherited_default", []) => self.inherited_default(&ty, range).unwrap_or_else(|| {
                self.report(
                    Code::E1007,
                    range,
                    "`f.inherited_default()` is the default a refined field's type has from its \
                     base; this field's has none from it (ask `f.inherits(Default)` with \
                     `if const`)",
                );
                self.missing(range)
            }),
            _ => {
                self.report(
                    Code::E1007,
                    range,
                    format!(
                        "a reflected field has `name`, `is_refined()`, `new(e)`, \
                         `inherited_default()`, `has_default()` and `default()`, not `{method}`"
                    ),
                );
                self.missing(range)
            }
        }
    }

    /// The value of `if const`'s condition: reflection (`f.is_refined()`, `f.name == "x"`),
    /// `true`, `false`, `!`, `&&` and `||`. E1007 otherwise.
    fn comptime_bool(&mut self, e: &ast::Expr) -> Option<bool> {
        let node = e.syntax();
        // `t.variant_count() <= 8`: the enum's number of variants, compared with an integer.
        if let Some(t) = self.template {
            let reflected = crate::reflect::Reflected {
                tree: self.items,
                var: self.template_var(),
                ty: &t.ty,
            };
            match reflected.count_compare(e) {
                Some(Ok(b)) => return Some(b),
                Some(Err((at, why))) => {
                    self.report(Code::E1007, at, why);
                    return None;
                }
                None => {}
            }
        }
        // `v.field_count() == 1`: a variant's number of fields
        // (`comptime.template.variant.1`).
        let of_variant = crate::reflect::compare_count(e, |x| {
            let ast::Expr::MethodCall(_) = x else {
                return None;
            };
            if ast::member_name(x.syntax())?.text() != "field_count"
                || first_arg(x.syntax()).is_some()
            {
                return None;
            }
            let v = self.reflected_variant(x.sub_exprs().first()?.syntax())?;
            let adt = self.template_enum()?;
            Some(Ok(self.items.variant(adt, v).fields.len() as i128))
        });
        match of_variant {
            Some(Ok(b)) => return Some(b),
            Some(Err((at, why))) => {
                self.report(Code::E1007, at, why);
                return None;
            }
            None => {}
        }
        let subs = e.sub_exprs();
        let op = node
            .child_tokens()
            .find(|t| !t.kind().is_trivia())
            .map(|t| t.kind());
        let value = match e {
            ast::Expr::Paren(_) => subs.first().and_then(|s| self.comptime_bool(s)),
            ast::Expr::Literal(_) => match node.tokens().first().map(|t| t.kind()) {
                Some(K::TRUE_KW) => Some(true),
                Some(K::FALSE_KW) => Some(false),
                _ => None,
            },
            ast::Expr::Prefix(_) if op == Some(K::BANG) => {
                subs.first().and_then(|s| self.comptime_bool(s)).map(|b| !b)
            }
            ast::Expr::Bin(_) | ast::Expr::CompareChain(_)
                if matches!(op, Some(K::EQ_EQ | K::BANG_EQ)) =>
            {
                self.compare_names(node, &subs, op == Some(K::EQ_EQ))
            }
            ast::Expr::Bin(_) if matches!(op, Some(K::AMP_AMP | K::PIPE_PIPE)) => {
                // What the left side decides, the right is not asked: `f.has_attr("k") &&
                // f.attr("k") == "…"`.
                let a = subs.first().and_then(|s| self.comptime_bool(s))?;
                if a != (op == Some(K::AMP_AMP)) {
                    return Some(a);
                }
                subs.get(1).and_then(|s| self.comptime_bool(s))
            }
            ast::Expr::MethodCall(_) => {
                let method = ast::member_name(node)?.text().to_string();
                let receiver = subs.first()?;
                // `t.is_enum()`: whether the template is instantiated for an enum; and the
                // shape of a struct `t` or a variant `v` (`comptime.template.variant.1`).
                let shape = |this: &Self, asked: Predicate, adt: AdtId, variant: u32| {
                    let def = this.items.variant(adt, variant);
                    match asked {
                        Predicate::IsUnit => Some(def.fields.is_empty()),
                        Predicate::IsPositional => {
                            Some(!def.fields.is_empty() && def.shape != crate::items::Shape::Named)
                        }
                        _ => None,
                    }
                };
                // Whether the key it names is among `attrs`.
                let has = |this: &mut Self, attrs: &[crate::items::AttrUse]| {
                    let key = this.attr_key(&first_arg(node)?)?;
                    Some(this.attr_value(attrs, &key).is_some())
                };
                if self.names_template(receiver.syntax()) {
                    match self.predicate(node, receiver, &method, Subject::Type)? {
                        Predicate::IsEnum => Some(self.template_enum().is_some()),
                        Predicate::HasAttr => {
                            let attrs = self.type_attrs();
                            return has(self, &attrs);
                        }
                        asked => match self.template.and_then(|t| t.adt) {
                            Some(adt) if self.template_enum().is_none() => {
                                shape(self, asked, adt, 0)
                            }
                            _ => None,
                        },
                    }
                } else if let Some(v) = self.reflected_variant(receiver.syntax()) {
                    let adt = self.template_enum()?;
                    match self.predicate(node, receiver, &method, Subject::Variant)? {
                        Predicate::IsDefault => Some(self.items.variant(adt, v).default),
                        Predicate::HasAttr => {
                            let attrs = self.items.variant(adt, v).attrs.clone();
                            return has(self, &attrs);
                        }
                        asked => shape(self, asked, adt, v),
                    }
                } else if let Some(ty) = self.named_type(receiver.syntax()) {
                    // A type a block named, `const W: type = …;` (`comptime.type.2`): what
                    // is asked of a field's type is asked of it.
                    match self.predicate(node, receiver, &method, Subject::Named)? {
                        Predicate::IsRefined => Some(matches!(ty, Ty::Refined(..))),
                        Predicate::IsOption => Some(
                            matches!(ty, Ty::Adt(a, ..) if Some(a) == self.items.lang(LangType::Option)),
                        ),
                        Predicate::Implements => self.implements(node, &ty, false),
                        Predicate::Inherits => self.implements(node, &ty, true),
                        _ => None,
                    }
                } else {
                    let k = self.reflected(receiver.syntax())?;
                    let (_, ty) = self.field_of(k);
                    match self.predicate(node, receiver, &method, Subject::Field)? {
                        Predicate::IsRefined => Some(matches!(ty, Ty::Refined(..))),
                        Predicate::IsPub => Some(self.field_is_pub(k)),
                        Predicate::IsOption => Some(
                            matches!(ty, Ty::Adt(a, ..) if Some(a) == self.items.lang(LangType::Option)),
                        ),
                        Predicate::IsDefault => Some(self.field_def(k).is_some_and(|f| f.default)),
                        Predicate::HasDefault => Some(self.field_default(k).is_some()),
                        Predicate::HasAttr => {
                            let attrs = (self.field_def(k))
                                .map(|f| f.attrs.clone())
                                .unwrap_or_default();
                            return has(self, &attrs);
                        }
                        // A type parameter does where every type does.
                        Predicate::Implements => self.implements(node, &ty, false),
                        Predicate::Inherits => self.implements(node, &ty, true),
                        Predicate::IsEnum | Predicate::IsUnit | Predicate::IsPositional => None,
                    }
                }
            }
            _ => None,
        };
        if value.is_none() {
            self.report(
                Code::E1007,
                node.text_range(),
                format!(
                    "`if const` decides by reflection: of the type, {}; of a variant, {}; of a \
                     field, {}; of a type a block named, {}; `t.variant_count()` or `field_count()` of `t` or `v` compared \
                     with an integer; a name compared (`f.name == \"…\"`, `f.type_name == \
                     \"…\"`), or an attribute's text (`t.attr(\"k\") == \"…\"`); `true` and \
                     `false`; with `!`, `&&` and `||`",
                    Predicate::listed("t", Subject::Type),
                    Predicate::listed("v", Subject::Variant),
                    Predicate::listed("f", Subject::Field),
                    Predicate::listed("W", Subject::Named),
                ),
            );
        }
        value
    }

    /// The predicate `method` that the call `node` asks of `receiver`, `of` its kind; `None`,
    /// reported with those there are, if it has none of that name.
    fn predicate(
        &mut self,
        node: &SyntaxNode,
        receiver: &ast::Expr,
        method: &str,
        of: Subject,
    ) -> Option<Predicate> {
        let found = Predicate::named(method, of);
        if found.is_none() {
            let var = receiver.syntax().text().trim().to_string();
            let what = match of {
                Subject::Type => "the template's type",
                Subject::Variant => "a variant",
                Subject::Field => "a field",
                Subject::Named => "a type a block named",
            };
            self.report(
                Code::E1007,
                node.text_range(),
                format!(
                    "`if const` asks {what} for no `{method}`: it asks {}",
                    Predicate::listed(&var, of)
                ),
            );
        }
        found
    }

    /// `f.implements(Trait)`, the method call `node`: whether `ty`, the field's type, implements
    /// the trait; `None` if the call names no trait. With `inherited`, `f.inherits(Trait)`:
    /// whether it does as a refinement does from its base, by no impl of its own.
    fn implements(&mut self, node: &SyntaxNode, ty: &Ty, inherited: bool) -> Option<bool> {
        let path = node
            .child(K::ARG_LIST)?
            .descendants_of(|k| k == K::PATH)
            .into_iter()
            .next()?;
        let mut ds = Vec::new();
        let found = crate::resolve::trait_path(&path, &self.types, &mut ds);
        self.out.diagnostics.extend(ds);
        let (tr, _) = found?;
        let mut solver = crate::traits::Solver::new(self.items, &[]);
        let has = matches!(solver.implements(ty, &tr), crate::traits::Answer::Yes(_));
        Some(has && (!inherited || solver.inherits(ty, &tr)))
    }

    /// `f.name == "x"` or `f.type_name == "int"` (or `!=`, either way round): whether the names
    /// are equal (or not).
    fn compare_names(&mut self, node: &SyntaxNode, subs: &[ast::Expr], eq: bool) -> Option<bool> {
        let _ = node;
        let [a, b] = subs else {
            return None;
        };
        // `v == w`: whether two reflected variants are the same one.
        if let (Some(v), Some(w)) = (
            self.reflected_variant(a.syntax()),
            self.reflected_variant(b.syntax()),
        ) {
            return Some((v == w) == eq);
        }
        let text = |x: &ast::Expr| -> Option<String> {
            let t = x.syntax().text();
            let t = t.trim();
            t.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .map(str::to_string)
        };
        let (l, r) = match (self.comptime_text(a), self.comptime_text(b)) {
            (Some(l), _) => (l, text(b)?),
            (_, Some(r)) => (text(a)?, r),
            _ => return None,
        };
        Some((l == r) == eq)
    }

    /// The text `x` is, for `if const` to compare with a string literal: `f.name`,
    /// `f.type_name`, or the text an attribute's key gives, `x.attr("k")` or
    /// `x.attr_or("k", "…")` of the type, a field or a variant (`comptime.template.if.1`).
    fn comptime_text(&mut self, x: &ast::Expr) -> Option<String> {
        match x {
            ast::Expr::Field(_) => {
                let base = x.sub_exprs().into_iter().next()?;
                let k = self.reflected(base.syntax())?;
                let m = ast::member_name(x.syntax())?;
                match m.text() {
                    "name" => Some(self.field_of(k).0),
                    "type_name" => Some(self.field_of(k).1.to_string()),
                    _ => None,
                }
            }
            ast::Expr::MethodCall(_) => {
                let method = ast::member_name(x.syntax())?.text().to_string();
                if method != "attr" && method != "attr_or" {
                    return None;
                }
                let receiver = x.sub_exprs().into_iter().next()?;
                let attrs = if self.names_template(receiver.syntax()) {
                    self.type_attrs()
                } else if let Some(v) = self.reflected_variant(receiver.syntax()) {
                    let adt = self.template_enum()?;
                    self.items.variant(adt, v).attrs.clone()
                } else {
                    let k = self.reflected(receiver.syntax())?;
                    self.field_def(k)
                        .map(|f| f.attrs.clone())
                        .unwrap_or_default()
                };
                let args: Vec<ast::Expr> = x
                    .syntax()
                    .child(K::ARG_LIST)
                    .and_then(ast::ArgList::cast)
                    .map(|l| l.args().filter_map(|a| a.expr()).collect())
                    .unwrap_or_default();
                let key = self.attr_key(args.first()?)?;
                match (self.attr_value(&attrs, &key), args.get(1)) {
                    (Some(Some(crate::items::AttrValue::Str(s))), _) => Some(s),
                    (None, Some(or)) if method == "attr_or" => or
                        .syntax()
                        .child_tokens()
                        .find(|t| t.kind() == K::STRING)
                        .and_then(|t| crate::lower::text::string_value(t.text()).ok()),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `if const c { … } else { … }`: in a template, the branch `c` chooses by reflection;
    /// elsewhere, an `if` on the target (`comptime.target.1`), both branches lowered and
    /// checked, and the one for the target compiled.
    pub(super) fn if_const(&mut self, node: &SyntaxNode, e: &ast::Expr) -> ExprId {
        let range = node.text_range();
        if self.template.is_none() {
            let subs = e.sub_exprs();
            // The mod's configuration is put in (`comptime.config.2`), which leaves the target.
            let module = &self.items.modules[self.types.module];
            let config = self
                .items
                .mods
                .get(module.mod_)
                .map_or(&[][..], |m| &m.config[..]);
            let pred = subs.first().map(|c| {
                let p = moddil_syntax::target::Pred::from_expr(c)?;
                p.configured(config)
                    .map_err(|why| (c.syntax().text_range(), why))
            });
            let cond = match pred {
                Some(Ok(p)) => self.alloc(ExprKind::TargetIs(p), subs[0].syntax().text_range()),
                Some(Err((at, why))) => {
                    self.report(Code::E1007, at, why);
                    self.missing(at)
                }
                None => self.missing(range),
            };
            let then = self.expr_or_missing(subs.get(1).cloned(), range);
            let else_ = subs.get(2).map(|x| self.expr(x));
            return self.alloc(ExprKind::If { cond, then, else_ }, range);
        }
        let subs = e.sub_exprs();
        let Some(chosen) = subs.first().and_then(|c| self.comptime_bool(c)) else {
            return self.missing(range);
        };
        match (chosen, subs.get(1), subs.get(2)) {
            (true, Some(then), _) => self.expr(then),
            (false, _, Some(other)) => self.expr(other),
            (false, _, None) => self.alloc(ExprKind::Unit, range),
            _ => self.missing(range),
        }
    }
}

/// The first argument of the call `node`.
fn first_arg(node: &SyntaxNode) -> Option<ast::Expr> {
    node.child(K::ARG_LIST)?
        .children()
        .find(|a| a.kind() == K::ARG)?
        .children()
        .find_map(ast::Expr::cast)
}
