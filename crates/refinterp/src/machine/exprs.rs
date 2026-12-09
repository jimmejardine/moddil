//! Expressions: literals, struct literals, `if`, `match`, loops and operators.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode};

use super::text::string;
use crate::program::VariantInfo;
use crate::value::{Head, Value};
use crate::{Eval, Flow, TrapClass, trap};

use super::patterns::Bind;
use super::{Machine, literal, member_name, segments};

use super::ops::{arith, compare, compound};
use super::text;

impl Machine<'_> {
    pub(super) fn eval(&mut self, e: &ast::Expr) -> Eval {
        let node = e.syntax();
        let range = node.text_range();
        // A number literal of a type its context names, made by the type's `FromDecimalLiteral`
        // (`num.lit.3`).
        if let Some((units, scale)) = crate::num::decimal_parts(e)
            && let Some(head) = self.decimal_target(node)
        {
            let m = self
                .program
                .trait_method("FromDecimalLiteral", &head, "from_decimal")
                .expect("a checked literal");
            let v = self.run_method(m, &head, vec![Value::Int(units), Value::Int(scale)], range)?;
            return match v {
                Value::Adt {
                    variant, fields, ..
                } if variant == "Some" => Ok(fields[0].clone()),
                _ => unreachable!("compiling checked the literal is one"),
            };
        }
        // A unit literal of such a type in its unit (`unit.lit.2`).
        if let Some(((units, scale), unit)) = crate::num::unit_decimal_parts(e)
            && let Some(head) = self.decimal_target(node)
        {
            let m = self
                .program
                .trait_method("FromDecimalLiteral", &head, "from_decimal")
                .expect("a checked literal");
            let v = self.run_method(m, &head, vec![Value::Int(units), Value::Int(scale)], range)?;
            let unit = self.unit_of(&unit);
            return match v {
                Value::Adt {
                    variant, fields, ..
                } if variant == "Some" => Ok(crate::units::quantity(fields[0].clone(), unit)),
                _ => unreachable!("compiling checked the literal is one"),
            };
        }
        match e {
            // `100[cm]` (`unit.lit.1`).
            ast::Expr::Literal(_) if node.child(K::UNIT_SUFFIX).is_some() => {
                let unit = self.unit_of(&node.child(K::UNIT_SUFFIX).expect("a unit"));
                Ok(crate::units::quantity(literal(node, false), unit))
            }
            ast::Expr::Literal(_) => {
                match node.child_tokens().find(|t| t.kind() == K::TAGGED_STRING) {
                    Some(tok) if tok.text().starts_with("fmt") => self.fmt(&tok),
                    // `tag"…"` (`comptime.tag.1`): the `#[tag]` function called with the text.
                    Some(tok) => {
                        let text = tok.text();
                        let t = moddil_syntax::Tagged::of(text);
                        let (tag, lit) = (t.tag, t.lit);
                        let value = string(&format!("r{lit}"));
                        let Some((crate::program::Def::Item(k), 1)) =
                            self.resolve(&[tag.to_string()])
                        else {
                            unreachable!("a checked tag")
                        };
                        let f = self.program.fns[&k].clone();
                        // A tag taking `&[&str]` has holes (`comptime.tag.2`).
                        let parts = f
                            .node
                            .params()
                            .and_then(|l| l.params().next())
                            .and_then(|p| p.ty())
                            .is_some_and(|t| {
                                t.syntax().text().to_string().replace(' ', "") == "&[&str]"
                            });
                        if parts {
                            return self.parts_tag(&f, &tok, range);
                        }
                        let v = self.invoke(
                            &f,
                            vec![Value::Str(value.into())],
                            std::collections::HashMap::new(),
                            range,
                        )?;
                        // With fields, if its value has them (`comptime.tag.fields.1`).
                        self.with_fields(v, range)
                    }
                    None => Ok(literal(node, false)),
                }
            }
            ast::Expr::Path(_) => {
                if let Some((p, indirect)) = self.place_of(e)? {
                    return Ok(self.take(&p, indirect));
                }
                // A const parameter's value (`generic.const.1`).
                if let [n] = segments(node).as_slice() {
                    match self.memory.type_of(n) {
                        Some(Head::Len(v)) => return Ok(Value::Int(v)),
                        Some(Head::Value(c)) => return Ok(c.value()),
                        _ => {}
                    }
                }
                // A const item's value (`comptime.const.1`).
                if let Some(p) = self.const_place(node)? {
                    return Ok(self.memory.load(&p));
                }
                let segments = segments(node);
                // A type's associated const (`item.const.assoc.1`).
                if let [ty @ .., name] = segments.as_slice()
                    && !ty.is_empty()
                    && let Some(v) = self.assoc_const(
                        ty,
                        name,
                        node.descendants()
                            .into_iter()
                            .find(|n| n.kind() == K::GENERIC_ARGS),
                    )?
                {
                    return Ok(v);
                }
                // A function used as a value (`expr.fn-value.1`): a closure calling it.
                if self.fn_path(&segments) {
                    return Ok(self.closure_value(node));
                }
                let (ty, info) = self.ctor(&segments).expect("a checked path");
                Ok(Value::Adt {
                    ty,
                    variant: info.name.clone(),
                    fields: Vec::new(),
                })
            }
            ast::Expr::Paren(_) => self.eval(&e.sub_exprs()[0]),
            ast::Expr::Tuple(_) => {
                let xs = self.eval_all(&e.sub_exprs())?;
                Ok(if xs.is_empty() {
                    Value::Unit
                } else {
                    Value::Tuple(xs)
                })
            }
            ast::Expr::StructLit(_) => self.struct_lit(node),
            // A literal of a type its context names (`expr.array.from.1`).
            ast::Expr::Array(_) if self.literal_target(node).is_some() => {
                let head = self.literal_target(node).expect("a target");
                let parts = e.sub_exprs();
                let (name, args) = if node.token(K::SEMI).is_some() {
                    ("from_repeat", self.eval_all(&parts)?)
                } else {
                    ("from_array", vec![Value::Array(self.eval_all(&parts)?)])
                };
                let m = self
                    .program
                    .trait_method("FromArrayLiteral", &head, name)
                    .expect("a checked literal");
                self.run_method(m, &head, args, range)
            }
            // `[a, b]` and `[x; n]` (`expr.array.1`, `expr.array.repeat.1`).
            ast::Expr::Array(_) if node.token(K::SEMI).is_some() => {
                let parts = e.sub_exprs();
                let x = self.eval(&parts[0])?;
                let Value::Int(n) = self.eval(&parts[1])? else {
                    unreachable!("a checked length")
                };
                let n = usize::try_from(n).unwrap_or(0);
                // A value that is not `Copy` is cloned for each element but the last, which is
                // the value itself.
                let head = x.head();
                let copy = !matches!(head, Head::Adt(_)) || self.program.implements(&head, "Copy");
                if copy {
                    return Ok(Value::Array(vec![x; n]));
                }
                if n == 0 {
                    self.drop_value(x, true, range)?;
                    return Ok(Value::Array(Vec::new()));
                }
                let at = self.memory.temp(x);
                let mut xs = Vec::new();
                for _ in 1..n {
                    match self.call_trait(
                        "Clone",
                        "clone",
                        vec![Value::Ref(at.clone(), false)],
                        range,
                    ) {
                        Ok(v) => xs.push(v),
                        Err(f) => {
                            for v in xs {
                                self.drop_value(v, true, range)?;
                            }
                            return Err(f);
                        }
                    }
                }
                xs.push(self.take(&at, false));
                Ok(Value::Array(xs))
            }
            ast::Expr::Array(_) => Ok(Value::Array(self.eval_all(&e.sub_exprs())?)),
            ast::Expr::Index(_) => {
                let (p, indirect) = self.place_of(e)?.expect("an element is a place");
                Ok(self.take(&p, indirect))
            }
            // `v.name` and `v.index`: a reflected variant's name and place in its enum
            // (`comptime.template.variant.1`).
            ast::Expr::Field(_) if self.reflected_variant(e.sub_exprs()[0].syntax()).is_some() => {
                let (key, i) = self
                    .reflected_variant(e.sub_exprs()[0].syntax())
                    .expect("a reflected variant");
                if member_name(e.syntax()) == "index" {
                    return Ok(Value::Int(i as i64));
                }
                Ok(Value::Str(
                    self.program.adts[&key].variants[i].name.clone().into(),
                ))
            }
            // `t.name`: the name of the type a template is instantiated for.
            ast::Expr::Field(_)
                if member_name(e.syntax()) == "name"
                    && self.template_type(&e.sub_exprs()[0]).is_some() =>
            {
                let head = self
                    .template_type(&e.sub_exprs()[0])
                    .expect("a template's type");
                let name = match &head {
                    Head::Adt(k) => self.program.adts[k].name.clone(),
                    other => format!("{other:?}"),
                };
                Ok(Value::Str(name.into()))
            }
            // `f.name`: a reflected field's name (`comptime.template.field.1`); `f.type_name`, its
            // type as written (`comptime.template.field.2`).
            ast::Expr::Field(_) if self.reflected(e.sub_exprs()[0].syntax()).is_some() => {
                let (key, v, i) = self
                    .reflected_of(e.sub_exprs()[0].syntax())
                    .expect("a reflected field");
                if member_name(e.syntax()) == "type_name" {
                    return Ok(Value::Str(self.field_type_text(&key, v, i).into()));
                }
                if key.is_empty() {
                    return Ok(Value::Str(i.to_string().into()));
                }
                Ok(Value::Str(
                    self.program.adts[&key].variants[v].fields[i].clone().into(),
                ))
            }
            ast::Expr::InlineFor(_) => self.inline_for(node),
            ast::Expr::ReflectedField(_) => {
                let (p, indirect) = self.place_of(e)?.expect("a field is a place");
                Ok(self.take(&p, indirect))
            }
            ast::Expr::Field(_) => {
                // Field access looks through a borrow (`expr.field.1`).
                let (p, indirect) = self.place_of(e)?.expect("a field is a place");
                Ok(self.take(&p, indirect))
            }
            ast::Expr::Ref(_) => {
                let mutable = node.token(K::MUT_KW).is_some();
                let inner = &e.sub_exprs()[0];
                // A borrow of a const is of its static value (`borrow.static.1`).
                if !mutable
                    && let ast::Expr::Path(_) = inner
                    && let Some(p) = self.const_place(inner.syntax())?
                {
                    return Ok(Value::Ref(p, false));
                }
                // `&s[a..b]` of text: its `between` (`text.pos.1`).
                if let ast::Expr::Index(_) = inner
                    && let [base, r @ ast::Expr::Range(_)] = inner.sub_exprs().as_slice()
                    && let Some(t) = self.text_part(base, r, node.text_range())?
                {
                    return Ok(t);
                }
                let p = self.place(inner)?;
                if mutable {
                    let depth = self.memory.depth();
                    self.lent.insert((p.clone(), depth), fields_of(inner));
                }
                Ok(Value::Ref(p, mutable))
            }
            // `const { e }` (`comptime.block.1`): evaluated where it is; and `unsafe("why") { … }`
            // (`expr.unsafe.1`), its block run as any other.
            ast::Expr::ConstBlock(_) | ast::Expr::Unsafe(_) => {
                let b = node.children().find_map(ast::Block::cast).expect("a block");
                self.block(&b)
            }
            ast::Expr::Block(_) => self.block(&ast::Block::cast(node.clone()).expect("a block")),
            ast::Expr::If(_) => self.if_expr(e),
            ast::Expr::LetCond(_) => {
                let init = node.children().find_map(ast::Expr::cast).expect("a value");
                let src = self.scrutinee(&init)?;
                let pat = node.children().find_map(ast::Pat::cast).expect("a pattern");
                let mut binds = Vec::new();
                let matched = self.matches(&pat, &src, &mut binds);
                self.matched(range)?;
                if matched {
                    // In scope for the rest of the condition and the block it guards.
                    self.bind(binds);
                }
                Ok(Value::Bool(matched))
            }
            ast::Expr::Match(_) => self.match_expr(node),
            ast::Expr::Loop(_) | ast::Expr::While(_) => self.loop_expr(node, None),
            ast::Expr::For(_) => self.for_expr(node, None),
            ast::Expr::Range(_) => self.range_value(node, e),
            ast::Expr::Labelled(_) => {
                let label = node.token(K::LABEL).map(|t| t.text().to_string());
                let inner = node.children().find_map(ast::Expr::cast).expect("a loop");
                if inner.syntax().kind() == K::FOR_EXPR {
                    return self.for_expr(inner.syntax(), label.as_deref());
                }
                self.loop_expr(inner.syntax(), label.as_deref())
            }
            ast::Expr::Break(_) => {
                let label = node.token(K::LABEL).map(|t| t.text().to_string());
                let v = match e.sub_exprs().first() {
                    Some(x) => self.eval(x)?,
                    None => Value::Unit,
                };
                Err(Flow::Break(label, v))
            }
            ast::Expr::Continue(_) => {
                let label = node.token(K::LABEL).map(|t| t.text().to_string());
                Err(Flow::Continue(label))
            }
            // `escape v` (`expr.escape.1`): in a closure, to the call of the function it is
            // written in; in that function's own body, `return v`.
            ast::Expr::Escape(_) => {
                let v = match e.sub_exprs().first() {
                    Some(x) => self.eval(x)?,
                    None => Value::Unit,
                };
                match self.home {
                    Some(to) if self.closure_body => Err(Flow::Escape(to, v)),
                    _ => Err(Flow::Return(v)),
                }
            }
            ast::Expr::Return(_) => {
                let v = match e.sub_exprs().first() {
                    Some(x) => self.eval(x)?,
                    None => Value::Unit,
                };
                Err(Flow::Return(v))
            }
            ast::Expr::Prefix(_) => self.prefix(node, e),
            ast::Expr::Bin(_) => self.binary(node, e),
            ast::Expr::CompareChain(_) => self.chain(node, e),
            ast::Expr::Assign(_) => self.assign(node, e),
            ast::Expr::Call(_) => self.call(node, e, range),
            ast::Expr::MethodCall(_) => self.method_call(node, e, range),
            ast::Expr::Propagate(_) => self.question(node, e, false),
            ast::Expr::Unwrap(_) => self.question(node, e, true),
            ast::Expr::Fail(_) => self.fail(node, e),
            ast::Expr::Try(_) => self.try_expr(node),
            ast::Expr::Select(_) => self.select_expr(node),
            ast::Expr::With(_) => self.with_expr(node),
            ast::Expr::Closure(_) => Ok(self.closure_value(node)),
            ast::Expr::Impl(_) => Ok(self.anon_value(node)),
            _ => unreachable!("a checked program of slices S0 to S7a"),
        }
    }

    pub(super) fn eval_all(&mut self, xs: &[ast::Expr]) -> Eval<Vec<Value>> {
        xs.iter().map(|x| self.eval(x)).collect()
    }

    /// The struct or variant a path names, with `Self` for the impl's type.
    pub(super) fn ctor(&self, segments: &[String]) -> Option<(String, &VariantInfo)> {
        let self_ty = match self.memory.type_of("Self") {
            Some(Head::Adt(t)) => Some(t.clone()),
            _ => None,
        };
        let resolved: Vec<String> = segments
            .iter()
            .map(|s| match (s.as_str(), &self_ty) {
                ("Self", Some(t)) => t.clone(),
                // A template's parameter names its struct (`comptime.template.1`).
                (n, _) if segments.len() == 1 => match self.memory.type_of(n) {
                    Some(Head::Adt(t)) => t,
                    _ => s.clone(),
                },
                _ => s.clone(),
            })
            .collect();
        self.program.ctor(self.memory.module(), &resolved)
    }

    /// `Point { x: 1, y }`: fields evaluated in the order written (`expr.struct.order.1`).
    /// `&base[r]` if `base` is text, a `str` or a `String` (through borrows): the prelude's
    /// `between`, with `start` or `end` for an end not written (`text.pos.1`).
    fn text_part(
        &mut self,
        base: &ast::Expr,
        r: &ast::Expr,
        range: moddil_syntax::TextRange,
    ) -> Eval<Option<Value>> {
        let p = self.place(base)?;
        let mut v = self.memory.load(&p);
        while let Value::Ref(q, _) = v {
            v = self.memory.load(&q);
        }
        let text = match v {
            Value::Str(s) => Value::Str(s),
            v @ Value::Adt { .. } if crate::value::string_text(&v).is_some() => {
                // As its `as_str` gives it, so its positions' text is the same text.
                match self.string_str(Value::Ref(p, false)) {
                    Some(s) => s,
                    None => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        let call = |m: &mut Self, name: &str, args: Vec<Value>| -> Eval {
            let method = m
                .program
                .methods(&Head::Str, name)
                .into_iter()
                .next()
                .expect("the prelude's text positions");
            m.run_method(method, &Head::Str, args, range)
        };
        let node = r.syntax();
        let op = node
            .child_tokens()
            .find(|t| matches!(t.kind(), K::DOT_DOT | K::DOT_DOT_EQ))
            .map_or(node.text_range().start, |t| t.text_range().start);
        let mut ends = [None, None];
        for part in r.sub_exprs() {
            let x = self.eval(&part)?;
            ends[usize::from(part.syntax().text_range().start >= op)] = Some(x);
        }
        let a = match ends[0].take() {
            Some(a) => a,
            None => call(self, "start", vec![text.clone()])?,
        };
        let b = match ends[1].take() {
            Some(b) => b,
            None => call(self, "end", vec![text.clone()])?,
        };
        Ok(Some(call(self, "between", vec![text, a, b])?))
    }

    pub(super) fn struct_lit(&mut self, node: &SyntaxNode) -> Eval {
        let segments = segments(node);
        // A template's tuple, `t { [f]: e, … }` (`comptime.derive.for.1`): its elements in
        // order.
        if let [one] = segments.as_slice()
            && let Some(Head::Tuple(n)) = self.memory.type_of(one)
        {
            let info = VariantInfo {
                name: String::new(),
                shape: crate::program::Shape::Tuple,
                fields: (0..n).map(|i| i.to_string()).collect(),
                types: vec![None; n],
                default: false,
            };
            let mut fields = vec![Value::Unit; n];
            self.struct_fields(node, &info, &mut fields)?;
            return Ok(Value::Tuple(fields));
        }
        // `v { [f]: e, … }` for a reflected variant `v` (`comptime.template.variant.1`).
        if let [one] = segments.as_slice()
            && let Some((_, key, v, None)) = self.reflected.iter().rev().find(|(n, ..)| n == one)
        {
            let (key, info) = (key.clone(), self.program.adts[key].variants[*v].clone());
            let mut fields = vec![Value::Unit; info.fields.len()];
            self.struct_fields(node, &info, &mut fields)?;
            return Ok(Value::Adt {
                ty: key,
                variant: info.name,
                fields,
            });
        }
        let (ty, info) = self.ctor(&segments).expect("a checked struct");
        let info = info.clone();
        let mut fields = vec![Value::Unit; info.fields.len()];
        self.struct_fields(node, &info, &mut fields)?;
        let v = Value::Adt {
            ty,
            variant: info.name,
            fields,
        };
        // A struct with invariants holds them once made (`contract.invariant.1`).
        let Value::Adt { ty, .. } = &v else {
            return Ok(v);
        };
        if self
            .program
            .adts
            .get(ty)
            .is_none_or(|a| a.invariants.is_empty())
        {
            return Ok(v);
        }
        let mark = self.memory.mark();
        let at = self.memory.temp(v);
        let held = self.invariant(&at, node.text_range());
        let v = self.memory.load(&at);
        self.memory.truncate(mark);
        held.map(|()| v)
    }

    /// Traps unless the struct at `at`, if it has invariants, holds them
    /// (`contract.invariant.1`): each evaluated in its module, its fields named, borrowed.
    pub(super) fn invariant(
        &mut self,
        at: &crate::value::Pointer,
        range: moddil_syntax::TextRange,
    ) -> Eval<()> {
        // Its type and variant, read in place: copying the value would cost its size at each
        // call of its methods.
        let Some((ty, variant)) = self.memory.with(at, |v| match v {
            Value::Adt { ty, variant, .. } => Some((ty.clone(), variant.clone())),
            _ => None,
        }) else {
            return Ok(());
        };
        let Some(info) = self.program.adts.get(&ty) else {
            return Ok(());
        };
        if info.invariants.is_empty() {
            return Ok(());
        }
        let (conds, file, module) = (info.invariants.clone(), info.file, info.module);
        let names = self.program.variant(&ty, &variant).fields.clone();
        self.memory
            .push_frame(std::collections::HashMap::new(), file, module, false);
        for (i, n) in names.iter().enumerate() {
            let mut p = at.clone();
            p.path.push(i);
            self.memory.push(n.clone(), Value::Ref(p, false));
        }
        let mut broken = Ok(());
        for c in &conds {
            match self.eval(c) {
                Ok(Value::Bool(true)) => {}
                Ok(_) => {
                    broken = Err(trap(TrapClass::Invariant, range));
                    break;
                }
                Err(flow) => {
                    broken = Err(flow);
                    break;
                }
            }
        }
        self.memory.truncate(0);
        self.memory.pop_frame();
        broken
    }

    /// `e`, where number type `ty` is written for it (`num.lit.1`): arithmetic on literals that
    /// does not fold exactly (past `i128`) is left to the type, so its literals take the type
    /// first and the arithmetic is the type's (`i128::MAX + 1` as an `i128` overflows,
    /// `u128::MAX - 1` as a `u128` does not). Anything else is evaluated as it is.
    pub(super) fn eval_as(&mut self, e: &ast::Expr, ty: Option<&ast::Type>) -> Eval {
        let kind = ty.and_then(|t| crate::num::Kind::named(t.syntax().text().to_string().trim()));
        match kind {
            Some(k) if literal_tree(e) && crate::num::folded(e).is_none() => self.at_kind(e, k),
            _ => self.eval(e),
        }
    }

    /// Literal arithmetic `e` (a [`literal_tree`]) in number kind `k`: each part that folds,
    /// folded first, as the checker folds them.
    fn at_kind(&mut self, e: &ast::Expr, k: crate::num::Kind) -> Eval {
        let node = e.syntax();
        let range = node.text_range();
        if let Some(v) = crate::num::folded(e) {
            return Ok(crate::num::as_kind(v, k));
        }
        match e {
            ast::Expr::Literal(_) => Ok(crate::num::as_kind(literal(node, false), k)),
            ast::Expr::Paren(_) => self.at_kind(&e.sub_exprs()[0], k),
            ast::Expr::Prefix(_) => {
                let operand = &e.sub_exprs()[0];
                if let ast::Expr::Literal(_) = operand {
                    // `-170141183460469231731687303715884105728` is one literal.
                    return Ok(crate::num::as_kind(literal(operand.syntax(), true), k));
                }
                let neg = node.child_tokens().any(|t| t.kind() == K::MINUS);
                let v = self.at_kind(operand, k)?;
                crate::num::unary(neg, v, range)
            }
            _ => {
                let (l, r) = e.operands();
                let (l, r) = (l.expect("operands"), r.expect("operands"));
                let op = node
                    .child_tokens()
                    .find(|t| !t.kind().is_trivia())
                    .expect("an operator");
                let a = self.at_kind(&l, k)?;
                let b = self.at_kind(&r, k)?;
                crate::num::arith(op.text(), a, b, range)
            }
        }
    }

    /// A struct literal's fields, into `fields`: `name: e` and `name`, and in a template
    /// `[f]: e` and `inline for f in fields(t) { … }` (`comptime.template.inline.1`).
    fn struct_fields(
        &mut self,
        node: &SyntaxNode,
        info: &VariantInfo,
        fields: &mut [Value],
    ) -> Eval<()> {
        for init in node.children() {
            match init.kind() {
                K::FIELD_INIT => {
                    let name = member_name(&init);
                    let i = info
                        .fields
                        .iter()
                        .position(|f| *f == name)
                        .expect("a checked field");
                    let v = match init.children().find_map(ast::Expr::cast) {
                        Some(x) => {
                            let v = self.eval_as(&x, info.types.get(i).and_then(Option::as_ref))?;
                            self.deref_coerced(
                                v,
                                info.types.get(i).and_then(Option::as_ref),
                                x.syntax().text_range(),
                            )?
                        }
                        None => {
                            let s = self.memory.slot(&name).expect("a checked shorthand");
                            let p = self.memory.here(s);
                            self.take(&p, false)
                        }
                    };
                    fields[i] = self.typed(v, info.types.get(i).and_then(Option::as_ref));
                }
                K::REFLECTED_FIELD_INIT => {
                    let exprs: Vec<ast::Expr> =
                        init.children().filter_map(ast::Expr::cast).collect();
                    let (_, i) = self
                        .reflected(exprs[0].syntax())
                        .expect("a checked reflected field");
                    let v = self.eval(&exprs[1])?;
                    fields[i] = self.typed(v, info.types.get(i).and_then(Option::as_ref));
                }
                K::INLINE_FOR_FIELDS => {
                    let (name, key, n, of) = self.inline_head(&init);
                    for i in 0..n {
                        self.reflected.push((name.clone(), key.clone(), i, of));
                        let r = self.struct_fields(&init, info, fields);
                        self.reflected.pop();
                        r?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// `inline for f in fields(t)`'s head: the name it binds, the struct `t` names (by key),
    /// how many fields it has, and `Some(0)`; for `inline for v in variants(t)`, the enum's
    /// variants, and `None`; for `inline for f in fields(v)`, variant `v`'s fields, and
    /// `Some(v)` (`comptime.template.variant.1`).
    fn inline_head(&self, node: &SyntaxNode) -> (String, String, usize, Option<usize>) {
        let name = node
            .children()
            .find_map(ast::Pat::cast)
            .map(|p| p.syntax().text().trim().to_string())
            .expect("a checked `inline for`");
        let call = node
            .children()
            .find_map(ast::Expr::cast)
            .expect("a checked `inline for`");
        let arg = call.syntax().text();
        let arg = arg.trim();
        let variants = arg.starts_with("variants(");
        let var = arg
            .trim_start_matches("fields(")
            .trim_start_matches("variants(")
            .trim_end_matches(')')
            .trim()
            .to_string();
        if variants {
            let Some(Head::Adt(key)) = self.memory.type_of(&var) else {
                unreachable!("a checked template")
            };
            let n = self.program.adts[&key].variants.len();
            return (name, key, n, None);
        }
        if let Some((_, key, v, None)) = self.reflected.iter().rev().find(|(n, ..)| *n == var) {
            let n = self.program.adts[key].variants[*v].fields.len();
            return (name, key.clone(), n, Some(*v));
        }
        // A tuple's elements, from `#[derive_for]` (`comptime.derive.for.1`): the key is
        // empty, and element `i` is named `i`.
        match self.memory.type_of(&var) {
            Some(Head::Adt(key)) => {
                let n = self.program.adts[&key].variants[0].fields.len();
                (name, key, n, Some(0))
            }
            Some(Head::Tuple(n)) => (name, String::new(), n, Some(0)),
            _ => unreachable!("a checked template"),
        }
    }

    /// `inline for f in fields(t) { … }`: its block once for each of the struct's fields.
    fn inline_for(&mut self, node: &SyntaxNode) -> Eval {
        let (name, key, n, of) = self.inline_head(node);
        let block = node
            .child(K::BLOCK)
            .and_then(ast::Block::cast)
            .expect("a block");
        for i in 0..n {
            self.reflected.push((name.clone(), key.clone(), i, of));
            let r = self.block(&block);
            self.reflected.pop();
            r?;
        }
        Ok(Value::Unit)
    }

    pub(super) fn if_expr(&mut self, e: &ast::Expr) -> Eval {
        let range = e.syntax().text_range();
        let subs = e.sub_exprs();
        let mark = self.memory.mark();
        // `if const` on the target (`comptime.target.1`): decided for the machine this runs on;
        // in a template, its condition is reflection, evaluated as any other.
        let on_target = e
            .syntax()
            .token(moddil_syntax::SyntaxKind::CONST_KW)
            .and_then(|_| moddil_syntax::target::Pred::from_expr(&subs[0]).ok());
        let taken = match on_target {
            Some(p) => p.eval(&moddil_syntax::target::Target::host()),
            None => match self.eval(&subs[0]) {
                Ok(Value::Bool(b)) => b,
                Ok(_) => unreachable!("a checked condition"),
                Err(f) => return self.exit(mark, Err(f), range),
            },
        };
        if taken {
            let result = self.eval(&subs[1]);
            self.exit(mark, result, range)
        } else {
            self.exit(mark, Ok(()), range)?;
            match subs.get(2) {
                Some(x) => self.eval(x),
                None => Ok(Value::Unit),
            }
        }
    }

    /// The arms are tried in order; the first whose pattern matches and whose guard holds runs
    /// (`expr.match.1`). Its names move or borrow parts of the value only once it is chosen.
    pub(super) fn match_expr(&mut self, node: &SyntaxNode) -> Eval {
        let range = node.text_range();
        let scrutinee = node.children().find_map(ast::Expr::cast).expect("a value");
        let src = self.scrutinee(&scrutinee)?;
        let list = node.child(K::MATCH_ARM_LIST).expect("arms");
        for arm in list.children().filter(|c| c.kind() == K::MATCH_ARM) {
            let pat = arm.children().find_map(ast::Pat::cast).expect("a pattern");
            let mut binds = Vec::new();
            let matched = self.matches(&pat, &src, &mut binds);
            self.matched(pat.syntax().text_range())?;
            if !matched {
                continue;
            }
            let mark = self.memory.mark();
            let guard = arm
                .child(K::MATCH_GUARD)
                .and_then(|g| g.children().find_map(ast::Expr::cast));
            if let Some(g) = guard {
                // While the guard runs, the names hold copies of what they would bind.
                let copies: Vec<Bind> = binds
                    .iter()
                    .map(|(n, v, _)| (n.clone(), v.clone(), None))
                    .collect();
                self.bind(copies);
                let go = match self.eval(&g) {
                    Ok(Value::Bool(b)) => b,
                    Ok(_) => unreachable!("a checked guard"),
                    Err(f) => {
                        self.memory.truncate(mark);
                        return Err(f);
                    }
                };
                self.memory.truncate(mark);
                if !go {
                    continue;
                }
            }
            self.bind(binds);
            let body = arm.children().filter_map(ast::Expr::cast).last();
            let result = self.eval(&body.expect("an arm's value"));
            return self.exit(mark, result, range);
        }
        unreachable!("a checked `match` is exhaustive")
    }

    /// `loop` and `while`, maybe labelled (`expr.loop.1`, `expr.while.1`).
    pub(super) fn loop_expr(&mut self, node: &SyntaxNode, label: Option<&str>) -> Eval {
        let range = node.text_range();
        let exprs: Vec<ast::Expr> = node.children().filter_map(ast::Expr::cast).collect();
        let is_while = node.kind() == K::WHILE_EXPR;
        let body =
            ast::Block::cast(exprs.last().expect("a body").syntax().clone()).expect("a block");
        let ours = |l: &Option<String>| l.is_none() || l.as_deref() == label;
        loop {
            let mark = self.memory.mark();
            if is_while {
                match self.eval(&exprs[0]) {
                    Ok(Value::Bool(true)) => {}
                    Ok(_) => return self.exit(mark, Ok(Value::Unit), range),
                    Err(f) => return self.exit(mark, Err(f), range),
                }
            }
            let result = self.block(&body);
            let result = self.exit(mark, result, range);
            match result {
                Ok(_) => {}
                Err(Flow::Break(l, v)) if ours(&l) => {
                    return Ok(if is_while { Value::Unit } else { v });
                }
                Err(Flow::Continue(l)) if ours(&l) => {}
                Err(f) => return Err(f),
            }
        }
    }

    /// `for p in e { body }` (`expr.for.1`): `e` itself if it is an iterator, or else what its
    /// `IntoIterator::into_iter` gives; then the body for each item `next` gives, until `None`.
    pub(super) fn for_expr(&mut self, node: &SyntaxNode, label: Option<&str>) -> Eval {
        let range = node.text_range();
        let exprs: Vec<ast::Expr> = node.children().filter_map(ast::Expr::cast).collect();
        let pat = node.children().find_map(ast::Pat::cast).expect("a pattern");
        let body = ast::Block::cast(
            node.children()
                .filter(|n| n.kind() == K::BLOCK)
                .last()
                .expect("a body"),
        )
        .expect("a block");
        // `for x in it? { … }` (`expr.for.3`): the `?` marks each call of `next`, whose errors
        // leave the loop as below.
        let iterable = match &exprs[0] {
            q @ ast::Expr::Propagate(_) => q.sub_exprs().into_iter().next().expect("checked"),
            e => e.clone(),
        };
        // An error a `next` gives passes on there, with the note after the `?` (`err.trace.1`).
        let marked = match &exprs[0] {
            ast::Expr::Propagate(_) => Some((range, exprs[0].syntax().child(K::ERROR_CONTEXT))),
            _ => None,
        };
        let v = self.eval(&iterable)?;
        let head = v.head();
        let it = if self.program.implements(&head, "Iterator") {
            v
        } else {
            // A borrow's impl is the one for a borrow of what it points to.
            let by_target = match &v {
                Value::Ref(..) => {
                    let target = self.target_shallow(&v).head();
                    self.program
                        .ref_trait_method("IntoIterator", &target, "into_iter")
                }
                _ => None,
            };
            let m = by_target
                .or_else(|| {
                    self.program
                        .trait_method("IntoIterator", &head, "into_iter")
                })
                .expect("a checked `for`");
            self.run_method(m, &head, vec![v], range)?
        };
        let outer = self.memory.mark();
        self.memory.push("{iterator}".to_string(), it);
        let slot = self.memory.slot("{iterator}").expect("the iterator");
        let place = self.memory.here(slot);
        let ours = |l: &Option<String>| l.is_none() || l.as_deref() == label;
        loop {
            let it_head = self.memory.load(&place).head();
            let m = self
                .program
                .trait_method("Iterator", &it_head, "next")
                .expect("a checked iterator");
            let next =
                match self.run_method(m, &it_head, vec![Value::Ref(place.clone(), true)], range) {
                    Ok(v) => v,
                    Err(f) => {
                        if let (Flow::Fail(..), Some((at, note))) = (&f, &marked) {
                            let note = self.note_text(note.as_ref());
                            self.trace_step(false, *at, note);
                        }
                        return self.exit(outer, Err(f), range);
                    }
                };
            let Value::Adt {
                variant, fields, ..
            } = next
            else {
                unreachable!("an `Option`")
            };
            if variant == "None" {
                return self.exit(outer, Ok(Value::Unit), range);
            }
            let mark = self.memory.mark();
            let mut binds = Vec::new();
            let item = fields.into_iter().next().expect("the item");
            let matched = self.matches(&pat, &super::patterns::Src::Val(item), &mut binds);
            debug_assert!(matched, "a `for` pattern is irrefutable");
            self.bind(binds);
            let result = self.block(&body);
            let result = self.exit(mark, result, range);
            match result {
                Ok(_) => {}
                Err(Flow::Break(l, _)) if ours(&l) => {
                    return self.exit(outer, Ok(Value::Unit), range);
                }
                Err(Flow::Continue(l)) if ours(&l) => {}
                Err(f) => return self.exit(outer, Err(f), range),
            }
        }
    }

    /// The kind of value an array literal's context makes of it, if that is not an array: the
    /// type written where it is used (a `let`'s type, a function's parameter, or the result of the
    /// function it is the value of), if it implements `FromArrayLiteral`.
    pub(super) fn literal_target(&self, node: &SyntaxNode) -> Option<Head> {
        let head = self.context_head(node)?;
        (matches!(head, Head::Adt(_)) && self.program.implements(&head, "FromArrayLiteral"))
            .then_some(head)
    }

    /// The type a number literal's context makes of it, if it implements `FromDecimalLiteral`
    /// (`num.lit.3`).
    fn decimal_target(&self, node: &SyntaxNode) -> Option<Head> {
        let head = self.context_head(node)?;
        (matches!(head, Head::Adt(_)) && self.program.implements(&head, "FromDecimalLiteral"))
            .then_some(head)
    }

    /// The kind of value the type written where `node` is used names, if one is: a `let`'s
    /// type, a struct field's, a called function's parameter, or the result of the function it
    /// is the value of.
    pub(super) fn context_head(&self, node: &SyntaxNode) -> Option<Head> {
        let (ty, module) = self.context_type(node)?;
        // A type parameter: the type its frame binds it to.
        if let [n] = segments(ty.syntax()).as_slice()
            && let Some(h) = self.memory.type_of(n)
        {
            return Some(h);
        }
        Some(self.program.head_in(module, &ty))
    }

    /// The type written where `node` is used, as [`Machine::context_head`] finds it, and the
    /// module whose names it uses.
    pub(super) fn context_type(&self, node: &SyntaxNode) -> Option<(ast::Type, usize)> {
        let parent = node.parent()?;
        // `?` and `?!` give the call's value, and parentheses theirs: the context of what they
        // are part of.
        if matches!(
            parent.kind(),
            K::PROPAGATE_EXPR | K::UNWRAP_EXPR | K::PAREN_EXPR
        ) {
            return self.context_type(&parent);
        }
        // A `const { }` block's value, its tail: the block's context (`comptime.block.2`).
        if parent.kind() == K::BLOCK
            && let Some(c) = parent.parent().filter(|c| c.kind() == K::CONST_BLOCK)
            && parent
                .children()
                .filter_map(ast::Expr::cast)
                .last()?
                .syntax()
                == node
        {
            return self.context_type(&c);
        }
        // A block's value, its tail, outside a function's body: the context of the block, or of
        // the `if` it is a branch of.
        if parent.kind() == K::BLOCK
            && let Some(outer) = parent.parent()
            && outer.kind() != K::FN_ITEM
            && parent
                .children()
                .filter_map(ast::Expr::cast)
                .last()
                .is_some_and(|x| *x.syntax() == *node)
            && !parent
                .child_tokens()
                .any(|t| t.kind() == K::SEMI && t.text_range().start > node.text_range().end)
        {
            let mut at = if outer.kind() == K::IF_EXPR {
                outer
            } else {
                parent
            };
            // An `else if`'s value is the outer `if`'s.
            while let Some(p) = at.parent().filter(|p| p.kind() == K::IF_EXPR) {
                at = p;
            }
            return self.context_type(&at);
        }
        // A template's `[f]: e` (`comptime.template.inline.1`): field `f`'s type, as its struct
        // declares it.
        if parent.kind() == K::REFLECTED_FIELD_INIT {
            let name = parent.children().find_map(ast::Expr::cast)?;
            let (key, v, i) = self.reflected_of(name.syntax())?;
            let adt = self.program.adts.get(&key)?;
            let ty = adt.variants.get(v)?.types.get(i)?.clone()?;
            return Some((ty, adt.module));
        }
        let (ty, module) = match parent.kind() {
            K::LET_STMT => (
                parent.children().find_map(ast::Type::cast)?,
                self.memory.module(),
            ),
            // A struct literal's field: its type as the struct declares it, in its module.
            K::FIELD_INIT => {
                let name = member_name(&parent);
                let lit = parent
                    .ancestors()
                    .skip(1)
                    .find(|a| ast::Expr::cast(a.clone()).is_some())?;
                let (adt, info) = self.ctor(&segments(&lit))?;
                let i = info.fields.iter().position(|f| *f == name)?;
                let ty = info.types.get(i)?.clone()?;
                (ty, self.program.adts.get(&adt)?.module)
            }
            K::ARG => {
                let list = parent.parent()?;
                let call = list.parent()?;
                if call.kind() != K::CALL_EXPR {
                    return None;
                }
                let at = list
                    .children()
                    .filter(|c| c.kind() == K::ARG)
                    .position(|c| c == parent)?;
                let callee = call.children().find_map(ast::Expr::cast)?;
                let segs = segments(callee.syntax());
                let Some((crate::program::Def::Item(k), _)) = self.resolve(&segs) else {
                    return None;
                };
                match self.program.fns.get(&k) {
                    Some(f) => {
                        let p = f.node.params()?.params().nth(at)?;
                        (p.ty()?, f.module as usize)
                    }
                    // A tuple struct's or variant's constructor: its field's type.
                    None => {
                        let (adt, info) = self.ctor(&segs)?;
                        let ty = info.types.get(at)?.clone()?;
                        (ty, self.program.adts.get(&adt)?.module)
                    }
                }
            }
            _ => {
                // The value of a function's body, or what it returns.
                let fn_node = if parent.kind() == K::RETURN_EXPR {
                    parent.ancestors().find(|a| a.kind() == K::FN_ITEM)?
                } else if parent.kind() == K::BLOCK
                    && parent.parent()?.kind() == K::FN_ITEM
                    && parent
                        .children()
                        .filter_map(ast::Expr::cast)
                        .last()?
                        .syntax()
                        == node
                    && !parent.child_tokens().any(|t| {
                        t.kind() == K::SEMI && t.text_range().start > node.text_range().end
                    })
                {
                    parent.parent()?
                } else {
                    return None;
                };
                let f = ast::FnItem::cast(fn_node)?;
                (f.ret_type()?.ty()?, self.memory.module())
            }
        };
        Some((ty, module))
    }

    /// Where the value of the const item a path names is, computing it the first time: its
    /// initialiser, run in a call of its own in the const's module.
    pub(super) fn const_place(&mut self, node: &SyntaxNode) -> Eval<Option<crate::value::Pointer>> {
        let segs = segments(node);
        if let [n] = segs.as_slice()
            && self.memory.slot(n).is_some()
        {
            return Ok(None);
        }
        let Some((crate::program::Def::Item(k), used)) = self.resolve(&segs) else {
            return Ok(None);
        };
        if used != segs.len() {
            return Ok(None);
        }
        let Some((init, module)) = self.program.consts.get(&k).cloned() else {
            return Ok(None);
        };
        if let Some(p) = self.memory.static_of(&k) {
            return Ok(Some(p));
        }
        let file = self.memory.file();
        self.memory
            .push_frame(std::collections::HashMap::new(), file, module, false);
        let v = self.eval(&init);
        // What it borrows of its own frame (`&[4, 5]`) is static data too
        // (`comptime.static.3`): moved to the heap before the frame goes.
        let frame = self.memory.current_frame();
        let v = v.map(|v| self.promoted(v, frame));
        self.memory.pop_frame();
        Ok(Some(self.memory.add_static(k, v?)))
    }

    /// `v` with each borrow of a place in `frame` (a task and its frame) pointing to a copy of
    /// that place's value on the heap.
    pub(super) fn promoted(&mut self, v: Value, frame: (usize, usize)) -> Value {
        match v {
            Value::Ref(p, m) if (p.task, p.frame) == frame => {
                let mut whole = p.clone();
                whole.path.clear();
                whole.span = None;
                let target = self.memory.load(&whole);
                let target = self.promoted(target, frame);
                let mut q = self.memory.alloc(target);
                q.path = p.path;
                q.span = p.span;
                Value::Ref(q, m)
            }
            Value::Tuple(xs) => {
                Value::Tuple(xs.into_iter().map(|x| self.promoted(x, frame)).collect())
            }
            Value::Adt {
                ty,
                variant,
                fields,
            } => Value::Adt {
                ty,
                variant,
                fields: fields
                    .into_iter()
                    .map(|x| self.promoted(x, frame))
                    .collect(),
            },
            v => v,
        }
    }

    /// `a..b`, `a..=b` and `a..` (`expr.range.1`): values of the prelude's range structs.
    pub(super) fn range_value(&mut self, node: &SyntaxNode, e: &ast::Expr) -> Eval {
        let parts = e.sub_exprs();
        let mut fields = self.eval_all(&parts)?;
        let name = if node.token(K::DOT_DOT_EQ).is_some() {
            fields.push(Value::Bool(false));
            "RangeInclusive"
        } else if parts.len() == 2 {
            "Range"
        } else {
            "RangeFrom"
        };
        Ok(Value::Adt {
            ty: name.to_string(),
            variant: name.to_string(),
            fields,
        })
    }

    pub(super) fn prefix(&mut self, node: &SyntaxNode, e: &ast::Expr) -> Eval {
        let range = node.text_range();
        let op = node
            .child_tokens()
            .find(|t| !t.kind().is_trivia())
            .expect("an operator");
        let operand = &e.sub_exprs()[0];
        if op.kind() == K::MINUS
            && let ast::Expr::Literal(lit) = operand
            && (lit.token(K::INTEGER).is_some() || lit.token(K::FLOAT).is_some())
        {
            // `-9223372036854775808` is one literal (`expr.lit.int.1`).
            let v = literal(lit, true);
            return Ok(match lit.child(K::UNIT_SUFFIX) {
                Some(s) => crate::units::quantity(v, self.unit_of(&s)),
                None => v,
            });
        }
        if op.kind() == K::STAR {
            // What a borrow points to (`expr.deref.1`), or a box's value (`type.box.1`).
            let (p, _) = self.place_of(e)?.expect("a dereference is a place");
            return Ok(self.memory.load(&p));
        }
        let v = self.eval(operand)?;
        // A quantity's negation, of its unit (`unit.op.3`).
        if let Value::Quantity(x, u) = self.read_through(v.clone()) {
            let x = crate::num::unary(true, crate::units::settled(*x), range)
                .or_else(|_| self.call_trait("Neg", "neg", vec![Value::Unit], range));
            return Ok(Value::Quantity(Box::new(x?), u));
        }
        match (op.kind(), self.read_through(v)) {
            (
                k,
                v @ (Value::Num(..) | Value::FloatLit(_) | Value::BigLit(_) | Value::HugeLit(_)),
            ) => crate::num::unary(k == K::MINUS, v, range),
            (K::MINUS, Value::Int(v)) => v
                .checked_neg()
                .map(Value::Int)
                .ok_or_else(|| trap(TrapClass::Overflow, range)),
            (K::BANG, Value::Int(v)) => Ok(Value::Int(!v)),
            (K::BANG, Value::Bool(v)) => Ok(Value::Bool(!v)),
            // Other types, through the operator's trait (`expr.op.trait.1`).
            (K::MINUS, v) => self.call_trait("Neg", "neg", vec![v], range),
            (K::BANG, v) => self.call_trait("Not", "not", vec![v], range),
            _ => unreachable!("a checked prefix operator"),
        }
    }

    pub(super) fn binary(&mut self, node: &SyntaxNode, e: &ast::Expr) -> Eval {
        let range = node.text_range();
        let op = node
            .child_tokens()
            .find(|t| !t.kind().is_trivia())
            .expect("an operator");
        // Arithmetic on literals is exact (`num.lit.1`): folded before it meets a type.
        if let Some(v) = crate::num::folded(e) {
            return Ok(v);
        }
        // Past `i128` it is left to the type: the one written where it is used (a parameter,
        // a function's result), so its literals take that type first.
        if literal_tree(e)
            && let Some(Head::Num(k)) = self.context_head(node)
        {
            return self.at_kind(e, k);
        }
        let (l, r) = e.operands();
        let (l, r) = (l.expect("operands"), r.expect("operands"));
        match op.kind() {
            K::AMP_AMP | K::PIPE_PIPE => {
                let short = op.kind() == K::PIPE_PIPE;
                if self.eval(&l)? == Value::Bool(short) {
                    return Ok(Value::Bool(short));
                }
                self.eval(&r)
            }
            k if compare(k).is_some() => {
                let pairs = [(k, r)];
                self.compare_all(&l, &pairs)
            }
            k => {
                let a = self.eval(&l)?;
                let b = self.eval(&r)?;
                // A refined value's operators are its base's (`refine.base.1`).
                let (a, b) = (self.read_through(a).plain(), self.read_through(b).plain());
                // Quantities (`unit.op.*`), in the unit a type gives a sum, if it does: a
                // `let`'s, or wherever the sum is used, a parameter's, a field's or a result's
                // (`unit.op.add.1`).
                if matches!(a, Value::Quantity(..)) || matches!(b, Value::Quantity(..)) {
                    let target = match self.sum_unit.take() {
                        Some((at, u)) if at == range => Some((u, false)),
                        other => {
                            self.sum_unit = other;
                            None
                        }
                    };
                    let target = target.or_else(|| {
                        matches!(k, K::PLUS | K::MINUS)
                            .then(|| self.context_type(node))
                            .flatten()
                            .and_then(|(t, _)| self.type_unit(&t))
                            .map(|(_, u)| (u, false))
                    });
                    return self.quantity_arith(k, op.text(), a, b, target, range);
                }
                // Numbers of a sized type, and the literals that meet them (`num.ops.1`).
                if crate::num::is_num(&a, &b) {
                    return crate::num::arith(op.text(), a, b, range);
                }
                if let (Value::Int(_) | Value::Bool(_), _) = (&a, &b) {
                    return arith(k, a, b, range);
                }
                let (tr, method) = match k {
                    K::PLUS => ("Add", "add"),
                    K::MINUS => ("Sub", "sub"),
                    K::STAR => ("Mul", "mul"),
                    K::SLASH => ("Div", "div"),
                    K::PERCENT => ("Rem", "rem"),
                    _ => unreachable!("a checked operator"),
                };
                self.call_trait(tr, method, vec![a, b], range)
            }
        }
    }

    /// An operand of an arithmetic operator, read through its borrows (`borrow.deref.2`): what
    /// they point to.
    fn read_through(&self, mut v: Value) -> Value {
        while let Value::Ref(q, _) = &v {
            v = self.memory.load(q);
        }
        v
    }

    /// The place of an operand of a comparison, read through its borrows (`borrow.deref.2`)
    /// but for a slice's, which is compared as it is.
    fn compared(&mut self, e: &ast::Expr) -> Eval<crate::value::Pointer> {
        let mut p = self.place(e)?;
        while let Value::Ref(q, _) = self.memory.load(&p) {
            if matches!(self.memory.load(&q), Value::Array(_) | Value::Buf(..)) {
                break;
            }
            p = q;
        }
        Ok(p)
    }

    /// `a < b <= c`: each operand once, left to right, stopping at the first comparison that is
    /// false (`expr.cmp.chain.1`).
    pub(super) fn chain(&mut self, node: &SyntaxNode, e: &ast::Expr) -> Eval {
        let ops: Vec<K> = node
            .child_tokens()
            .map(|t| t.kind())
            .filter(|&k| compare(k).is_some())
            .collect();
        let operands = e.sub_exprs();
        let pairs: Vec<(K, ast::Expr)> =
            ops.into_iter().zip(operands[1..].iter().cloned()).collect();
        self.compare_all(&operands[0], &pairs)
    }

    /// Comparisons: on `int`, `bool` and `()` directly; on other types through `PartialEq` and
    /// `PartialOrd`, with borrows of the operands (`expr.cmp.trait.1`).
    pub(super) fn compare_all(&mut self, first: &ast::Expr, rest: &[(K, ast::Expr)]) -> Eval {
        let range = first
            .syntax()
            .parent()
            .map_or_else(|| first.syntax().text_range(), |p| p.text_range());
        // `v == w` of two reflected variants, in `if const` (`comptime.template.if.1`).
        if let [(op @ (K::EQ_EQ | K::BANG_EQ), x)] = rest
            && let (Some((_, a)), Some((_, b))) = (
                self.reflected_variant(first.syntax()),
                self.reflected_variant(x.syntax()),
            )
        {
            return Ok(Value::Bool((a == b) == (*op == K::EQ_EQ)));
        }
        let mut prev = self.compared(first)?;
        for (op, x) in rest {
            let cur = self.compared(x)?;
            let (a, b) = (
                self.memory.load(&prev).plain(),
                self.memory.load(&cur).plain(),
            );
            // Quantities compare in one unit (`unit.op.add.1`).
            let (a, b) = self.compared_numbers(a, b, range)?;
            let texts = (text::text_of(self, &a), text::text_of(self, &b));
            let holds = match (&a, &b) {
                // Numbers by their type's order; a float is unordered with NaN.
                _ if crate::num::is_num(&a, &b) => {
                    use std::cmp::Ordering::{Equal, Greater, Less};
                    let c = crate::num::compare(&a, &b);
                    match *op {
                        K::EQ_EQ => c == Some(Equal),
                        K::BANG_EQ => c != Some(Equal),
                        K::LT => c == Some(Less),
                        K::LT_EQ => matches!(c, Some(Less | Equal)),
                        K::GT => c == Some(Greater),
                        _ => matches!(c, Some(Greater | Equal)),
                    }
                }
                (Value::Int(_) | Value::Bool(_) | Value::Unit, _) => {
                    compare(*op).expect("a comparison")(&a, &b)
                }
                (Value::Char(x), Value::Char(y)) => text::ordered(*op, x, y),
                // `&str`s compare their text (`text.cmp.1`).
                _ if matches!(texts, (Some(_), Some(_))) => {
                    let (Some(x), Some(y)) = texts else {
                        unreachable!()
                    };
                    text::ordered(*op, &x, &y)
                }
                _ => {
                    let (tr, method) = match *op {
                        K::EQ_EQ => ("PartialEq", "eq"),
                        K::BANG_EQ => ("PartialEq", "ne"),
                        K::LT => ("PartialOrd", "lt"),
                        K::LT_EQ => ("PartialOrd", "le"),
                        K::GT => ("PartialOrd", "gt"),
                        _ => ("PartialOrd", "ge"),
                    };
                    // A slice borrow is passed as it is; other operands are borrowed.
                    let arg = |m: &Self, v: &Value, p: &crate::value::Pointer| match v {
                        Value::Ref(q, _)
                            if matches!(m.memory.load(q), Value::Array(_) | Value::Buf(..)) =>
                        {
                            v.clone()
                        }
                        _ => Value::Ref(p.clone(), false),
                    };
                    let args = vec![arg(self, &a, &prev), arg(self, &b, &cur)];
                    self.call_trait(tr, method, args, range)? == Value::Bool(true)
                }
            };
            if !holds {
                return Ok(Value::Bool(false));
            }
            prev = cur;
        }
        Ok(Value::Bool(true))
    }

    /// `place = e` and `place op= e`: the place is a variable or fields of one
    /// (`expr.assign.1`, `expr.field.assign.1`). The old value is dropped first (`own.drop.1`).
    pub(super) fn assign(&mut self, node: &SyntaxNode, e: &ast::Expr) -> Eval {
        let range = node.text_range();
        let op = node
            .child_tokens()
            .find(|t| !t.kind().is_trivia())
            .expect("an operator");
        let (target, value) = e.operands();
        let (target, value) = (target.expect("a place"), value.expect("a value"));
        // `x = e` evaluates `e` first; `x op= e` reads `x` first (`expr.assign.1`).
        if op.kind() == K::EQ {
            let v = self.eval(&value)?;
            let p = self.place(&target)?;
            let old = self.memory.load(&p);
            // A literal stored where a number of a sized type was takes its type; a quantity
            // stored where one was, its unit (`unit.conv.1`).
            let v = match (&old, v) {
                (Value::Num(k, _), v) => crate::num::as_kind(v, *k),
                (Value::Quantity(_, u), Value::Quantity(x, w)) if u != &w => {
                    let point = crate::units::affine(self.program, u)
                        || crate::units::affine(self.program, &w);
                    let x = crate::units::convert(self.program, *x, &w, u, point, range)?;
                    Value::Quantity(Box::new(x), u.clone())
                }
                (_, v) => v,
            };
            self.memory.store(&p, Value::Moved);
            self.drop_value(old, true, range)?;
            self.memory.store(&p, v);
            self.changed_in_place(&p, fields_of(&target), range)?;
        } else {
            let p = self.place(&target)?;
            let old = self.memory.load(&p);
            let v = self.eval(&value)?;
            let v = self.read_through(v);
            let new = if let Value::Quantity(_, u) = &old {
                // A quantity keeps its unit: what is added, converted to it (`unit.op.add.1`).
                let u = (**u).clone();
                let k = compound(op.kind());
                let sym = op.text().to_string();
                let r = self.quantity_arith(
                    k,
                    &sym[..sym.len() - 1],
                    old,
                    v,
                    Some((u.clone(), true)),
                    range,
                )?;
                match r {
                    Value::Quantity(x, w)
                        if *w != u && crate::units::same_dim(self.program, &w, &u) =>
                    {
                        let x = crate::units::convert(self.program, *x, &w, &u, false, range)?;
                        Value::Quantity(Box::new(x), std::sync::Arc::new(u))
                    }
                    r => r,
                }
            } else if crate::num::is_num(&old, &v) {
                let sym = op.text();
                crate::num::arith(&sym[..sym.len() - 1], old, v, range)?
            } else if let Value::Adt { .. } = old {
                // Through its operator trait (`expr.assign.compound.2`): `x = x + y`.
                let (tr, method) = match compound(op.kind()) {
                    K::PLUS => ("Add", "add"),
                    K::MINUS => ("Sub", "sub"),
                    K::STAR => ("Mul", "mul"),
                    K::SLASH => ("Div", "div"),
                    K::PERCENT => ("Rem", "rem"),
                    _ => unreachable!("a checked operator"),
                };
                self.call_trait(tr, method, vec![old, v], range)?
            } else {
                arith(compound(op.kind()), old, v, range)?
            };
            self.memory.store(&p, new);
            self.changed_in_place(&p, fields_of(&target), range)?;
        }
        Ok(Value::Unit)
    }

    /// The place at `p`, reached through `fields` field accesses (`r.span.lo`: 2), has been
    /// changed in place: each struct it is a field of through them (innermost first) that has
    /// invariants checks them, unless the function running is a method of that struct's own
    /// impls, which may break them for a while (`contract.invariant.1`).
    pub(super) fn changed_in_place(
        &mut self,
        p: &crate::value::Pointer,
        fields: usize,
        range: moddil_syntax::TextRange,
    ) -> Eval<()> {
        let n = p.path.len();
        for k in (n.saturating_sub(fields)..n).rev() {
            let mut parent = p.clone();
            parent.path.truncate(k);
            parent.span = None;
            // Its type, read in place: copying the value would cost its size at each change.
            let Some(ty) = self.memory.with(&parent, |v| match v {
                Value::Refined(_, v) => match &**v {
                    Value::Adt { ty, .. } => Some(ty.clone()),
                    _ => None,
                },
                Value::Adt { ty, .. } => Some(ty.clone()),
                _ => None,
            }) else {
                continue;
            };
            let Some(info) = self.program.adts.get(&ty) else {
                continue;
            };
            if info.invariants.is_empty() || self.own_method_of(&ty) {
                continue;
            }
            self.invariant(&parent, range)?;
        }
        Ok(())
    }

    /// Whether the function running is a method of an impl of struct `ty`.
    fn own_method_of(&self, ty: &str) -> bool {
        let Some(running) = &self.running else {
            return false;
        };
        self.program.impls.iter().any(|i| {
            i.head == Head::Adt(ty.to_string())
                && i.methods.values().any(|f| f.node.syntax() == running)
        })
    }
}

/// How many field accesses place expression `e` ends in: `r.span.lo` 2, `*x` 0.
pub(super) fn fields_of(e: &ast::Expr) -> usize {
    match e {
        ast::Expr::Field(_) => {
            1 + e
                .syntax()
                .children()
                .find_map(ast::Expr::cast)
                .map_or(0, |b| fields_of(&b))
        }
        ast::Expr::Paren(_) => e
            .syntax()
            .children()
            .find_map(ast::Expr::cast)
            .map_or(0, |b| fields_of(&b)),
        _ => 0,
    }
}

/// Whether `e` is arithmetic on integer literals only: literals, parentheses, `-` and `!`, and
/// the arithmetic, bitwise and shift operators (`num.lit.1`).
fn literal_tree(e: &ast::Expr) -> bool {
    let node = e.syntax();
    match e {
        ast::Expr::Literal(_) if node.child(K::UNIT_SUFFIX).is_some() => false,
        ast::Expr::Literal(_) => node.child_tokens().any(|t| t.kind() == K::INTEGER),
        ast::Expr::Paren(_) | ast::Expr::Prefix(_) => {
            let op_ok = node
                .child_tokens()
                .filter(|t| !t.kind().is_trivia())
                .all(|t| matches!(t.kind(), K::MINUS | K::BANG | K::L_PAREN | K::R_PAREN));
            op_ok && e.sub_exprs().iter().all(literal_tree)
        }
        ast::Expr::Bin(_) => {
            let arithmetic = node
                .child_tokens()
                .filter(|t| !t.kind().is_trivia())
                .all(|t| {
                    matches!(
                        t.kind(),
                        K::PLUS
                            | K::MINUS
                            | K::STAR
                            | K::SLASH
                            | K::PERCENT
                            | K::AMP
                            | K::PIPE
                            | K::CARET
                            | K::LT_LT
                            | K::GT_GT
                    )
                });
            arithmetic && e.sub_exprs().iter().all(literal_tree)
        }
        _ => false,
    }
}
