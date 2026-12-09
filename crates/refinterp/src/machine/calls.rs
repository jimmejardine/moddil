//! Calls: functions, methods and trait methods, the kinds of their type parameters, and
//! the built-in methods of derived traits.

use std::collections::HashMap;

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::program::{Def, FnDef, Method, SelfKind, first_name};
use crate::value::{ConstVal, Head, Pointer, Value};
use crate::{Eval, Flow, MAX_DEPTH, TrapClass, trap};

use super::patterns::Src;
use super::{Machine, segments};

impl Machine<'_> {
    /// The kind a type written in this function stands for.
    pub(super) fn head_of(&self, t: &ast::Type) -> Head {
        let name = first_name(t.syntax());
        if let Some(h) = self.memory.type_of(&name)
            && matches!(t, ast::Type::Path(_))
        {
            return h.clone();
        }
        self.program.head_in(self.memory.module(), t)
    }

    /// The type parameters among `names` that function `f`'s result type names, bound to what
    /// the type written where call `node` is used gives them (`generic.infer.1`): `T` of `fn
    /// new() -> Bag<T>` is `u8` in `let b: Bag<u8> = Bag::new()`. Those bound already stay.
    pub(super) fn bind_by_context(
        &self,
        node: &SyntaxNode,
        f: &FnDef,
        names: &[String],
        out: &mut HashMap<String, Head>,
    ) {
        if names.iter().all(|n| out.contains_key(n)) {
            return;
        }
        let Some(ret) = f.node.ret_type().and_then(|r| r.ty()) else {
            return;
        };
        if let Some((ctx, module)) = self.context_type(node) {
            self.match_types(&ret, &ctx, module, names, out);
        }
    }

    /// Binds the type parameters among `names` that `pattern` names, by where they are in
    /// `actual`, a type written in module `module`.
    fn match_types(
        &self,
        pattern: &ast::Type,
        actual: &ast::Type,
        module: usize,
        names: &[String],
        out: &mut HashMap<String, Head>,
    ) {
        if matches!(actual, ast::Type::Infer(_)) {
            return;
        }
        if let ast::Type::Path(_) = pattern {
            let segs = segments(pattern.syntax());
            if let [n] = segs.as_slice()
                && names.contains(n)
            {
                if !out.contains_key(n) {
                    let head = match segments(actual.syntax()).as_slice() {
                        [a] if matches!(actual, ast::Type::Path(_)) => self
                            .memory
                            .type_of(a)
                            .unwrap_or_else(|| self.program.head_in(module, actual)),
                        _ => self.program.head_in(module, actual),
                    };
                    out.insert(n.clone(), head);
                    self.bind_args(n, actual, module, out);
                }
                return;
            }
            // The same type: its arguments, in order.
            if let ast::Type::Path(_) = actual
                && segs.last() == segments(actual.syntax()).last()
            {
                let args = |t: &ast::Type| -> Vec<ast::Type> {
                    t.syntax()
                        .descendants()
                        .into_iter()
                        .find(|c| c.kind() == K::GENERIC_ARGS)
                        .into_iter()
                        .flat_map(|g| g.children().collect::<Vec<_>>())
                        .filter(|c| c.kind() == K::TYPE_ARG)
                        .filter_map(|c| c.children().find_map(ast::Type::cast))
                        .collect()
                };
                for (p, a) in args(pattern).iter().zip(args(actual).iter()) {
                    self.match_types(p, a, module, names, out);
                }
            }
            return;
        }
        // A borrow, a tuple, an array or a slice: their parts, in order.
        if std::mem::discriminant(pattern) == std::mem::discriminant(actual) {
            let parts = |t: &ast::Type| -> Vec<ast::Type> {
                t.syntax().children().filter_map(ast::Type::cast).collect()
            };
            for (p, a) in parts(pattern).iter().zip(parts(actual).iter()) {
                self.match_types(p, a, module, names, out);
            }
        }
    }

    /// Binds the kinds of type `t`'s type arguments (written in `module`) for type parameter
    /// `name`, each under its [`arg_key`], and theirs in turn: what binds an impl's parameters
    /// when a function with no `self` is called through `name` ([`Machine::bind_impl_params`]).
    /// A `t` that is a type parameter of the running code gives its own.
    fn bind_args(&self, name: &str, t: &ast::Type, module: usize, out: &mut HashMap<String, Head>) {
        let args = type_args(t);
        if args.is_empty() {
            if let ast::Type::Path(_) = t
                && let [p] = segments(t.syntax()).as_slice()
                && self.memory.type_of(p).is_some()
            {
                self.copy_args(p, name, out);
            }
            return;
        }
        for (i, a) in args.iter().enumerate() {
            let k = arg_key(name, i);
            let head = match segments(a.syntax()).as_slice() {
                [p] if matches!(a, ast::Type::Path(_)) => self
                    .memory
                    .type_of(p)
                    .unwrap_or_else(|| self.program.head_in(module, a)),
                _ => self.program.head_in(module, a),
            };
            out.insert(k.clone(), head);
            self.bind_args(&k, a, module, out);
        }
    }

    /// Copies the kinds of the type arguments the running code knows for `from` to `to`'s keys.
    pub(super) fn copy_args(&self, from: &str, to: &str, out: &mut HashMap<String, Head>) {
        let mut i = 0;
        while let Some(h) = self.memory.type_of(&arg_key(from, i)) {
            out.insert(arg_key(to, i), h);
            self.copy_args(&arg_key(from, i), &arg_key(to, i), out);
            i += 1;
        }
    }

    /// Binds the impl's parameters `params` its type `self_ty` names, from the kinds of the type
    /// arguments the running code knows for `from`, by where they are: `T` of
    /// `impl<T> … for Untrusted<T>` is `from`'s first argument.
    pub(super) fn bind_impl_params(
        &self,
        self_ty: &ast::Type,
        params: &[String],
        from: &str,
        out: &mut HashMap<String, Head>,
    ) {
        for (i, a) in type_args(self_ty).iter().enumerate() {
            let k = arg_key(from, i);
            let Some(h) = self.memory.type_of(&k) else {
                continue;
            };
            match segments(a.syntax()).as_slice() {
                [p] if params.contains(p) && matches!(a, ast::Type::Path(_)) => {
                    out.entry(p.clone()).or_insert(h);
                    self.copy_args(&k, p, out);
                }
                _ => self.bind_impl_params(a, params, &k, out),
            }
        }
    }

    /// The width in bits of a packed struct's field of type `ty`, written in `module`
    /// (`num.packed.1`): an integer's, a `bool`'s 1, a packed struct's fields' together.
    fn packed_field_width(&self, module: usize, ty: &ast::Type) -> u32 {
        match self.program.head_in(module, ty) {
            Head::Int => 64,
            Head::Bool => 1,
            Head::Num(k) => k.width(),
            Head::Adt(k) => self.packed_width(&k),
            _ => 0,
        }
    }

    /// The width of packed struct `key`'s fields together.
    fn packed_width(&self, key: &str) -> u32 {
        let adt = &self.program.adts[key];
        adt.variants[0]
            .types
            .iter()
            .flatten()
            .map(|t| self.packed_field_width(adt.module, t))
            .sum()
    }

    /// The bits of packed struct `v` of struct `key`: its fields', from the lowest in order.
    fn pack(&self, key: &str, v: &Value) -> u128 {
        let Value::Adt { fields, .. } = v else {
            unreachable!("a packed struct")
        };
        let adt = &self.program.adts[key];
        let mut out = 0u128;
        let mut at = 0;
        for (f, t) in fields.iter().zip(&adt.variants[0].types) {
            let t = t.as_ref().expect("a field's type");
            let w = self.packed_field_width(adt.module, t);
            let mut f = f.clone();
            while let Value::Ref(q, _) = &f {
                f = self.memory.load(q);
            }
            let bits = match &f {
                Value::Num(_, b) => *b,
                Value::Int(i) => u128::from(*i as u64),
                Value::Bool(b) => u128::from(*b),
                Value::Adt { ty, .. } => self.pack(ty, &f),
                v => unreachable!("a packed struct's field: {v:?}"),
            };
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            out |= (bits & mask) << at;
            at += w;
        }
        out
    }

    /// The packed struct `key` whose bits are `bits`.
    fn unpack(&self, key: &str, bits: u128) -> Value {
        let adt = &self.program.adts[key];
        let mut at = 0;
        let mut fields = Vec::new();
        for t in &adt.variants[0].types {
            let t = t.as_ref().expect("a field's type");
            let w = self.packed_field_width(adt.module, t);
            let mask = if w >= 128 {
                u128::MAX
            } else {
                (1u128 << w) - 1
            };
            let b = (bits >> at) & mask;
            at += w;
            fields.push(match self.program.head_in(adt.module, t) {
                Head::Int => Value::Int(b as u64 as i64),
                Head::Bool => Value::Bool(b != 0),
                Head::Num(k) => Value::Num(k, b),
                Head::Adt(k) => self.unpack(&k, b),
                h => unreachable!("a packed struct's field of kind {h:?}"),
            });
        }
        Value::Adt {
            ty: key.to_string(),
            variant: adt.variants[0].name.clone(),
            fields,
        }
    }

    /// What `path` names in the running code's module.
    pub(super) fn resolve(&self, path: &[String]) -> Option<(Def, usize)> {
        self.program.resolve(self.memory.module(), path)
    }

    /// The kinds the type parameters `names` get from the types written in `args`.
    pub(super) fn turbofish(
        &mut self,
        args: Option<SyntaxNode>,
        names: &[String],
    ) -> HashMap<String, Head> {
        let mut out = HashMap::new();
        if let Some(a) = args {
            let args: Vec<SyntaxNode> = a
                .children()
                .filter(|c| matches!(c.kind(), K::TYPE_ARG | K::CONST_ARG))
                .collect();
            for (n, arg) in names.iter().zip(args) {
                // A length (`generic.const.1`, `generic.const.3`): an integer, `{e}`, or a const
                // item's name.
                if let Some(h) = self.const_arg(&arg) {
                    out.insert(n.clone(), h);
                    continue;
                }
                let Some(t) = arg.children().find_map(ast::Type::cast) else {
                    continue;
                };
                out.insert(n.clone(), self.head_of(&t));
                self.bind_args(n, &t, self.memory.module(), &mut out);
                // A refinement named for a parameter is remembered beside its base's kind, for
                // `T::refine` (`refine.trait.1`).
                if let Some(k) = self.refinement_named(&t) {
                    out.insert(refined_key(n), Head::Adt(k));
                }
            }
        }
        out
    }

    /// The value of const argument `arg` (a `TYPE_ARG` or `CONST_ARG`), if it is one: an integer,
    /// `{e}`, or the name of an `int` const item, as a length; a `bool`, `char` or string, or a
    /// variant without fields (`generic.const.5`).
    fn const_arg(&mut self, arg: &SyntaxNode) -> Option<Head> {
        if arg.kind() == K::CONST_ARG {
            if let Some(b) = arg.child(K::BLOCK).and_then(ast::Block::cast)
                && let Ok(Value::Int(v)) = self.block(&b)
            {
                return Some(Head::Len(v));
            }
            if arg
                .child_tokens()
                .any(|t| matches!(t.kind(), K::STRING | K::CHAR | K::TRUE_KW | K::FALSE_KW))
            {
                return ConstVal::of(&super::literal(arg, false)).map(Head::Value);
            }
            let lit = arg.child_tokens().find(|t| t.kind() == K::INTEGER)?;
            let v = ast::int_value(lit.text()).and_then(|v| i64::try_from(v).ok())?;
            return Some(Head::Len(if arg.token(K::MINUS).is_some() {
                -v
            } else {
                v
            }));
        }
        let path = arg.children().find(|c| c.kind() == K::PATH_TYPE)?;
        // `Mode::Fast`: a variant without fields of an enum.
        let segs = segments(&path);
        if segs.len() >= 2
            && let Some((ty, info)) = self.ctor(&segs)
            && info.fields.is_empty()
            && self.program.adts.get(&ty).is_some_and(|a| a.is_enum)
        {
            let name = info.name.clone();
            return Some(Head::Value(ConstVal::Variant(ty, name)));
        }
        match self.const_place(&path) {
            Ok(Some(at)) => match self.memory.load(&at) {
                Value::Int(v) => Some(Head::Len(v)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The refinement type `t` names, by key: written out, or a type parameter bound to one.
    fn refinement_named(&self, t: &ast::Type) -> Option<String> {
        let path = crate::program::type_path(t.syntax());
        if let [p] = path.as_slice()
            && let Some(Head::Adt(k)) = self.memory.type_of(&refined_key(p))
        {
            return Some(k);
        }
        match self.resolve(&path) {
            Some((Def::Item(k), n))
                if n == path.len()
                    && self.program.types.get(&k).is_some_and(|t| t.pred.is_some()) =>
            {
                Some(k)
            }
            _ => None,
        }
    }

    /// Finds the kinds of type parameters `names` from a value of type `t` (`v`), as far as
    /// the value shows them.
    pub(super) fn infer_types(
        &self,
        t: &ast::Type,
        v: &Value,
        names: &[String],
        out: &mut HashMap<String, Head>,
    ) {
        match (t, v) {
            (_, Value::Moved) => {}
            (ast::Type::Ref(_), Value::Ref(p, _)) => {
                if let Some(inner) = t.syntax().children().find_map(ast::Type::cast) {
                    let target = self.memory.load_shallow(p);
                    self.infer_types(&inner, &target, names, out);
                }
            }
            (ast::Type::Paren(_), v) => {
                if let Some(inner) = t.syntax().children().find_map(ast::Type::cast) {
                    self.infer_types(&inner, v, names, out);
                }
            }
            (ast::Type::Tuple(_), Value::Tuple(xs)) => {
                for (inner, x) in t.syntax().children().filter_map(ast::Type::cast).zip(xs) {
                    self.infer_types(&inner, x, names, out);
                }
            }
            // `[T; N]`: `N` is the array's length, and `T` its elements' kind.
            (ast::Type::Array(_) | ast::Type::Slice(_), Value::Array(xs) | Value::Buf(_, xs)) => {
                if let Some(inner) = t.syntax().children().find_map(ast::Type::cast)
                    && let Some(x) = xs.first()
                {
                    self.infer_types(&inner, x, names, out);
                }
                if let Some(len) = t.syntax().children().find_map(ast::Expr::cast) {
                    let name = len.syntax().text().to_string();
                    if names.contains(&name) {
                        out.entry(name).or_insert(Head::Len(xs.len() as i64));
                    } else if let Some((name, a, k)) = linear_len(&len, names)
                        && a != 0
                        && (xs.len() as i64 - k) % a == 0
                    {
                        // `N + 1`, `2 * N`: the parameter that gives the array's length
                        // (`generic.const.3`).
                        out.entry(name)
                            .or_insert(Head::Len((xs.len() as i64 - k) / a));
                    }
                }
            }
            (ast::Type::Path(_), v) => {
                // A unit parameter, from the argument's unit (`unit.param.2`).
                self.infer_units(t, v, names, out);
                let name = first_name(t.syntax());
                if names.contains(&name) {
                    out.entry(name).or_insert_with(|| v.head());
                    return;
                }
                // A generic struct or enum: what its fields' values say about its arguments.
                let Value::Adt {
                    ty,
                    variant,
                    fields,
                } = v
                else {
                    return;
                };
                let Some(adt) = self.program.adts.get(ty) else {
                    return;
                };
                let Some(args) = t
                    .syntax()
                    .descendants()
                    .into_iter()
                    .find(|n| n.kind() == K::GENERIC_ARGS)
                else {
                    return;
                };
                let mut inner = HashMap::new();
                let info = self.program.variant(ty, variant);
                for (ft, fv) in info.types.iter().zip(fields) {
                    if let Some(ft) = ft {
                        self.infer_types(ft, fv, &adt.params, &mut inner);
                    }
                }
                let written = args
                    .children()
                    .filter(|c| c.kind() == K::TYPE_ARG)
                    .filter_map(|c| c.children().find_map(ast::Type::cast));
                for (p, w) in adt.params.iter().zip(written) {
                    let wn = first_name(w.syntax());
                    if names.contains(&wn)
                        && let Some(h) = inner.get(p)
                    {
                        out.entry(wn).or_insert_with(|| h.clone());
                    }
                }
            }
            _ => {}
        }
    }

    /// Calls method `m` (found for `self_head`) with `args`, the first being `self` if it has one.
    pub(super) fn run_method(
        &mut self,
        m: Method,
        self_head: &Head,
        args: Vec<Value>,
        range: TextRange,
    ) -> Eval {
        match m {
            Method::Copy => match &args[0] {
                Value::Ref(p, _) => Ok(self.memory.load(p)),
                v => Ok(v.clone()),
            },
            Method::Derived(tr) if tr == "Default" => self.derived_default(self_head, range),
            Method::Derived(tr) => self.derived(&tr, &args, range),
            Method::Code(f, imp) => {
                let mut types = HashMap::new();
                types.insert("Self".to_string(), self_head.clone());
                if let Some(k) = imp {
                    let i = &self.program.impls[k];
                    if let Some(first) = args.first() {
                        let self_value = self.target_shallow(first);
                        self.infer_types(&i.self_ty, &self_value, &i.params, &mut types);
                    }
                }
                self.invoke(&f, args, types, range)
            }
        }
    }

    /// Calls trait `tr`'s method `name` for the kind of value its first argument (or, through a
    /// borrow, what it points to) is.
    pub(super) fn call_trait(
        &mut self,
        tr: &str,
        name: &str,
        args: Vec<Value>,
        range: TextRange,
    ) -> Eval {
        // A `Simd::splat(x)` beside a `Simd` takes its lane count (`simd.make.1`).
        let args = self.simd_settle(args);
        let head = self.target_shallow(&args[0]).head();
        // A borrow compares as what it points to (`trait.borrow.eq.1`): each argument, a borrow
        // of a borrow, read once.
        if head == Head::Ref && matches!(tr, "PartialEq" | "Eq" | "PartialOrd" | "Ord") {
            let args = args
                .into_iter()
                .map(|a| match a {
                    Value::Ref(p, _) => self.memory.load(&p),
                    v => v,
                })
                .collect();
            return self.call_trait(tr, name, args, range);
        }
        // An operator's trait may have impls for more than one right operand.
        let by_arg = match args.get(1) {
            Some(b) if matches!(tr, "Add" | "Sub" | "Mul" | "Div" | "Rem") => {
                let arg = self.target_shallow(b).head();
                self.program.trait_method_by_arg(tr, &head, name, &arg)
            }
            _ => None,
        };
        let m = by_arg
            .or_else(|| self.program.trait_method(tr, &head, name))
            .expect("a checked trait call");
        self.run_method(m, &head, args, range)
    }

    /// Whether refinement `key`'s predicate holds for `v`: the predicate, run in a call of its
    /// own with `self` bound to `v`.
    pub(super) fn holds(&mut self, key: &str, v: &Value, range: TextRange) -> Eval<bool> {
        let t = self.program.types[key].clone();
        let (pred, _) = t.pred.expect("a refinement");
        let file = self.memory.file();
        self.memory.push_frame(HashMap::new(), file, t.module, true);
        self.memory.push("self".to_string(), v.clone());
        let r = self.eval(&pred);
        self.memory.pop_frame();
        match r {
            Ok(Value::Bool(b)) => Ok(b),
            Ok(_) => unreachable!("a checked predicate"),
            // A trap in the predicate is reported where it was asked.
            Err(Flow::Trap(t, _)) => Err(trap(t.class, range)),
            Err(f) => Err(f),
        }
    }

    /// `X::new(v)`: `v`, if the predicate holds for it, or else the error
    /// `RefinementError { ty, clause, value }`.
    pub(super) fn refine(&mut self, key: &str, v: Value, range: TextRange) -> Eval {
        if self.holds(key, &v, range)? {
            // Told from its base's, if it has impls of its own (`refine.own.1`).
            if self.program.own.contains(key) {
                return Ok(Value::Refined(key.to_string(), Box::new(v.plain())));
            }
            return Ok(v);
        }
        let t = self.program.types[key].clone();
        let clause = t.pred.expect("a refinement").1;
        let empty = self.string_call("new", Vec::new(), range)?;
        let out = self.memory.temp(empty);
        let at = self.memory.temp(v);
        self.call_trait(
            "Debug",
            "fmt",
            vec![Value::Ref(at, false), Value::Ref(out.clone(), true)],
            range,
        )?;
        let shown = self.memory.load(&out);
        let error = Value::Adt {
            ty: "RefinementError".to_string(),
            variant: "RefinementError".to_string(),
            fields: vec![
                crate::value::make_string(&t.name),
                crate::value::make_string(&clause),
                shown,
            ],
        };
        Err(Flow::Fail(error, range))
    }

    /// The derived `Default` (`attr.derive.default.1`): a struct of each field's default, by
    /// the field's type as written, or an enum's `#[default]` variant.
    pub(super) fn derived_default(&mut self, head: &Head, range: TextRange) -> Eval {
        let Head::Adt(ty) = head else {
            unreachable!("a struct or enum")
        };
        let info = self.program.adts[ty].clone();
        if info.is_enum {
            let v = info
                .variants
                .iter()
                .find(|v| v.default)
                .expect("a checked derive");
            return Ok(Value::Adt {
                ty: ty.clone(),
                variant: v.name.clone(),
                fields: Vec::new(),
            });
        }
        let v = &info.variants[0];
        let mut fields = Vec::new();
        for t in &v.types {
            let t = t.as_ref().expect("a field's type");
            fields.push(self.default_of(&self.program.head_in(info.module, t), range)?);
        }
        Ok(Value::Adt {
            ty: ty.clone(),
            variant: v.name.clone(),
            fields,
        })
    }

    /// The default value of the kind of value `head`.
    pub(super) fn default_of(&mut self, head: &Head, range: TextRange) -> Eval {
        let m = self
            .program
            .trait_method("Default", head, "default")
            .expect("a checked `Default`");
        self.run_method(m, head, Vec::new(), range)
    }

    /// The derived methods, built in and structural (`attr.derive.1`): `self` and `other` are
    /// borrows.
    pub(super) fn derived(&mut self, tr: &str, args: &[Value], range: TextRange) -> Eval {
        let ptr = |v: &Value| match v {
            Value::Ref(p, _) => p.clone(),
            _ => unreachable!("a borrow"),
        };
        let a = ptr(&args[0]);
        let av = self.memory.load(&a);
        let Value::Adt {
            ty,
            variant,
            fields,
        } = &av
        else {
            unreachable!("a struct or enum")
        };
        let field = |p: &Pointer, i: usize| {
            let mut q = p.clone();
            q.path.push(i);
            q
        };
        match tr {
            "Clone" => {
                let mut out = Vec::new();
                for (i, f) in fields.iter().enumerate() {
                    // A borrow (a view's field) is copied: borrows are `Copy`.
                    if matches!(f, Value::Ref(..) | Value::Str(_)) {
                        out.push(f.clone());
                        continue;
                    }
                    let x = vec![Value::Ref(field(&a, i), false)];
                    out.push(self.call_trait("Clone", "clone", x, range)?);
                }
                Ok(Value::Adt {
                    ty: ty.clone(),
                    variant: variant.clone(),
                    fields: out,
                })
            }
            // As Moddil source writes the value (`attr.derive.debug.1`).
            "Debug" => {
                let Value::Ref(out, _) = args[1].clone() else {
                    unreachable!("a `&mut dyn TextWrite`")
                };
                // What a tagged literal's `read` gives: its fields, named, and no type's name
                // (`comptime.tag.fields.1`).
                if ty == super::FIELDS {
                    self.push_text(&out, "{ ")?;
                    for (i, f) in variant.split(',').enumerate() {
                        let sep = if i == 0 { "" } else { ", " };
                        self.push_text(&out, &format!("{sep}{f}: "))?;
                        let x = vec![Value::Ref(field(&a, i), false), args[1].clone()];
                        self.call_trait("Debug", "fmt", x, range)?;
                    }
                    self.push_text(&out, " }")?;
                    return Ok(Value::Unit);
                }
                let info = &self.program.adts[ty];
                let path = if info.is_enum {
                    format!("{}::{variant}", info.name)
                } else {
                    info.name.clone()
                };
                let v = self.program.variant(ty, variant).clone();
                match v.shape {
                    crate::program::Shape::Unit => self.push_text(&out, &path)?,
                    crate::program::Shape::Named => {
                        self.push_text(&out, &format!("{path} {{ "))?;
                        for (i, f) in v.fields.iter().enumerate() {
                            let sep = if i == 0 { "" } else { ", " };
                            self.push_text(&out, &format!("{sep}{f}: "))?;
                            let x = vec![Value::Ref(field(&a, i), false), args[1].clone()];
                            self.call_trait("Debug", "fmt", x, range)?;
                        }
                        self.push_text(&out, " }")?;
                    }
                    crate::program::Shape::Tuple => {
                        self.push_text(&out, &format!("{path}("))?;
                        for i in 0..fields.len() {
                            if i > 0 {
                                self.push_text(&out, ", ")?;
                            }
                            let x = vec![Value::Ref(field(&a, i), false), args[1].clone()];
                            self.call_trait("Debug", "fmt", x, range)?;
                        }
                        self.push_text(&out, ")")?;
                    }
                }
                Ok(Value::Unit)
            }
            // An enum's variant's index, then each field in order (`coll.hash.derive.1`).
            "Hash" => {
                let state = args[1].clone();
                let info = &self.program.adts[ty];
                if info.is_enum {
                    let k = info
                        .variants
                        .iter()
                        .position(|v| v.name == *variant)
                        .expect("a variant");
                    let x = vec![state.clone(), Value::Int(k as i64)];
                    self.call_trait("Hasher", "write_int", x, range)?;
                }
                for i in 0..fields.len() {
                    let x = vec![Value::Ref(field(&a, i), false), state.clone()];
                    self.call_trait("Hash", "hash", x, range)?;
                }
                Ok(Value::Unit)
            }
            "PartialEq" => {
                let b = ptr(&args[1]);
                let Value::Adt { variant: bv, .. } = self.memory.load(&b) else {
                    unreachable!("a struct or enum")
                };
                if *variant != bv {
                    return Ok(Value::Bool(false));
                }
                for i in 0..fields.len() {
                    let x = vec![
                        Value::Ref(field(&a, i), false),
                        Value::Ref(field(&b, i), false),
                    ];
                    if self.call_trait("PartialEq", "eq", x, range)? != Value::Bool(true) {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            _ => {
                // `PartialOrd` and `Ord`: by variant, in declaration order, then field by field.
                let partial = tr == "PartialOrd";
                let b = ptr(&args[1]);
                let Value::Adt { variant: bv, .. } = self.memory.load(&b) else {
                    unreachable!("a struct or enum")
                };
                let order = |n: &str| {
                    self.program.adts[ty]
                        .variants
                        .iter()
                        .position(|v| v.name == n)
                        .expect("a variant")
                };
                let wrap = |o: &str| {
                    let ordering = Value::Adt {
                        ty: "Ordering".to_string(),
                        variant: o.to_string(),
                        fields: Vec::new(),
                    };
                    if partial {
                        Value::Adt {
                            ty: "Option".to_string(),
                            variant: "Some".to_string(),
                            fields: vec![ordering],
                        }
                    } else {
                        ordering
                    }
                };
                let (i, j) = (order(variant), order(&bv));
                if i != j {
                    return Ok(wrap(if i < j { "Less" } else { "Greater" }));
                }
                let method = if partial { "partial_cmp" } else { "cmp" };
                for k in 0..fields.len() {
                    let x = vec![
                        Value::Ref(field(&a, k), false),
                        Value::Ref(field(&b, k), false),
                    ];
                    let c = self.call_trait(tr, method, x, range)?;
                    if c != wrap("Equal") {
                        return Ok(c);
                    }
                }
                Ok(wrap("Equal"))
            }
        }
    }

    /// The value of the associated const `name` of the type `ty` names (`item.const.assoc.1`),
    /// if it has one: its inherent impl's, else a trait impl's, else that trait's default. Its
    /// value is computed in a call of its own, in the impl's (or trait's) module, with `Self` the
    /// type.
    pub(super) fn assoc_const(
        &mut self,
        ty: &[String],
        name: &str,
        args: Option<SyntaxNode>,
    ) -> Eval<Option<Value>> {
        let head = self.type_head(ty);
        let program = &self.program;
        let mut found = None;
        // A generic impl's const, for the type arguments the path gives (`Wrap::<T>::N`): the
        // impl's parameters its type names, bound to them (`comptime.static.1`).
        let mut params = Vec::new();
        for inherent in [true, false] {
            for i in &program.impls {
                if i.head == head
                    && i.trait_.is_none() == inherent
                    && let Some(e) = i.consts.get(name)
                {
                    found = Some((e.clone(), i.module as usize));
                    params = i
                        .self_ty
                        .syntax()
                        .descendants()
                        .into_iter()
                        .filter(|n| n.kind() == K::TYPE_ARG)
                        .map(|n| n.text().to_string().trim().to_string())
                        .collect();
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        if found.is_none() {
            for i in &program.impls {
                if i.head == head
                    && let Some(t) = &i.trait_
                    && let Some(e) = program.traits.get(t).and_then(|t| t.consts.get(name))
                {
                    found = Some((e.clone(), i.module as usize));
                    break;
                }
            }
        }
        let Some((e, module)) = found else {
            return Ok(None);
        };
        let file = self.memory.file();
        let mut types = self.turbofish(args, &params);
        types.insert("Self".to_string(), head);
        self.memory.push_frame(types, file, module, false);
        let v = self.eval(&e);
        self.memory.pop_frame();
        v.map(Some)
    }

    /// Runs function `f` with `args` and the kinds of its parent's type parameters `types`
    /// (`expr.call.1`). Its own type parameters' kinds come from the arguments.
    pub(super) fn invoke(
        &mut self,
        f: &FnDef,
        args: Vec<Value>,
        types: HashMap<String, Head>,
        range: TextRange,
    ) -> Eval {
        // The fields lent by `&mut` (`grow(&mut p.items)`, `p.items.push(x)`): changed in place
        // by the call (`contract.invariant.1`).
        let lent: Vec<Pointer> = args
            .iter()
            .filter_map(|a| match a {
                Value::Ref(p, true) if !p.path.is_empty() => Some(p.clone()),
                _ => None,
            })
            .collect();
        let depth = self.memory.depth();
        let saved = self.running.replace(f.node.syntax().clone());
        let result = self.invoke_inner(f, args, types, range);
        self.running = saved;
        // The borrows the call's frames made and gave no call are gone with them.
        self.lent.retain(|(_, d), _| *d <= depth);
        let result = match result {
            Ok(v) => {
                let mut broken = Ok(());
                for p in &lent {
                    // The borrows as written: this one, and those it is inside (a `Vec`'s
                    // storage, lent to the method a `Vec`'s method calls), innermost first.
                    let mut written: Vec<(Pointer, usize)> = self
                        .lent
                        .iter()
                        .filter(|((k, d), _)| {
                            *d == depth
                                && k.task == p.task
                                && k.frame == p.frame
                                && k.slot == p.slot
                                && p.path.starts_with(&k.path)
                        })
                        .map(|((k, _), n)| (k.clone(), *n))
                        .collect();
                    written.sort_by_key(|(k, _)| std::cmp::Reverse(k.path.len()));
                    for (at, fields) in written {
                        self.lent.remove(&(at.clone(), depth));
                        broken = self.changed_in_place(&at, fields, range);
                        if broken.is_err() {
                            break;
                        }
                    }
                    if broken.is_err() {
                        break;
                    }
                }
                broken.map(|()| v)
            }
            r => r,
        };
        // Whether a `?` on this call takes its errors, rather than an `Option` it gives: its
        // signature says it can fail (`err.question.1`).
        self.failing_call = f.node.syntax().child(K::EFFECT_CLAUSE).is_some_and(|c| {
            c.descendants()
                .iter()
                .any(|d| d.token(K::FAIL_KW).is_some())
        });
        result
    }

    /// The trait's method impl method `f` is of, if it is an impl's of a trait
    /// (`contract.trait.1`).
    fn trait_decl(&self, f: &FnDef) -> Option<FnDef> {
        let name = f.node.name()?.text().to_string();
        let imp = self.program.impls.iter().find(|i| {
            i.trait_.is_some()
                && i.methods
                    .values()
                    .any(|m| m.node.syntax() == f.node.syntax())
        })?;
        let tr = self.program.traits.get(imp.trait_.as_ref()?)?;
        let d = tr.methods.get(&name)?;
        d.node
            .syntax()
            .children()
            .any(|c| c.kind() == K::CONTRACT)
            .then(|| d.clone())
    }

    /// The contracts of trait method `d`, each `requires` or not, and its expression.
    fn clauses(d: &FnDef) -> Vec<(bool, ast::Expr)> {
        d.node
            .syntax()
            .children()
            .filter(|c| c.kind() == K::CONTRACT)
            .filter_map(|c| {
                let requires = c.token(K::REQUIRES_KW).is_some();
                c.children()
                    .find_map(ast::Expr::cast)
                    .map(|e| (requires, e))
            })
            .collect()
    }

    /// Method `f`'s parameters, `self` first if it has one: each one's name, or its pattern if
    /// it destructures.
    fn param_pats(f: &FnDef) -> Vec<Result<String, ast::Pat>> {
        let mut out = Vec::new();
        if f.self_kind.is_some() {
            out.push(Ok("self".to_string()));
        }
        for p in f
            .node
            .params()
            .map(|l| l.params().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            match p.pat() {
                // A name: a one-segment path pattern, or `mut x`.
                Some(pat)
                    if matches!(pat.syntax().kind(), K::IDENT_PAT | K::PATH_PAT)
                        && !pat.syntax().text().to_string().contains("::") =>
                {
                    let name = pat.syntax().text().to_string();
                    out.push(Ok(name.trim().trim_start_matches("mut ").to_string()));
                }
                Some(pat) => out.push(Err(pat)),
                None => out.push(Ok(String::new())),
            }
        }
        out
    }

    /// A frame of trait method `d`'s file and module in which its parameters name impl method
    /// `f`'s arguments (`contract.trait.1`): a number, `bool` or `char` as it is, anything else
    /// as a borrow; a pattern that destructures matches the argument the call was given.
    fn contract_frame(&mut self, f: &FnDef, d: &FnDef, given: &[Value]) {
        let scalar = |v: &Value| {
            matches!(
                v,
                Value::Ref(..)
                    | Value::Int(_)
                    | Value::Num(..)
                    | Value::Bool(_)
                    | Value::Char(_)
                    | Value::Unit
            )
        };
        let mut values: Vec<(Result<String, ast::Pat>, Value)> = Vec::new();
        for (i, (mine, theirs)) in Self::param_pats(f)
            .into_iter()
            .zip(Self::param_pats(d))
            .enumerate()
        {
            // The impl's own variable, if it names one; else the argument as given.
            let current = match &mine {
                Ok(name) => self.memory.slot(name).map(|slot| self.memory.here(slot)),
                Err(_) => None,
            };
            let v = match current {
                Some(at) => match self.memory.load(&at) {
                    v if scalar(&v) => v,
                    _ => Value::Ref(at, false),
                },
                None => match given.get(i) {
                    Some(v) => v.clone(),
                    None => continue,
                },
            };
            values.push((theirs, v));
        }
        let file = d.user.then_some(d.file);
        self.memory
            .push_frame(HashMap::new(), file, d.module as usize, false);
        for (theirs, v) in values {
            match theirs {
                Ok(n) => self.memory.push(n, v),
                Err(pat) => {
                    let slot = self.memory.temp(v);
                    let mut binds = Vec::new();
                    let matched = self.matches(&pat, &Src::Place(slot, false), &mut binds);
                    debug_assert!(matched, "parameter patterns are irrefutable");
                    self.bind(binds);
                }
            }
        }
    }

    /// Trait method `d`'s `requires`, for impl method `f`'s call: a broken one is the caller's
    /// fault, reported where it called (`contract.trait.1`).
    fn trait_requires(
        &mut self,
        f: &FnDef,
        d: &FnDef,
        given: &[Value],
        caller_file: u32,
        placed: bool,
        range: TextRange,
    ) -> Eval<()> {
        let clauses = Self::clauses(d);
        if !clauses.iter().any(|(r, _)| *r) {
            return Ok(());
        }
        self.contract_frame(f, d, given);
        let mut result = Ok(());
        for (_, e) in clauses.iter().filter(|(r, _)| *r) {
            match self.eval(e) {
                Ok(Value::Bool(true)) => {}
                Ok(_) => {
                    let t = crate::Trap {
                        class: TrapClass::Precondition,
                        file: caller_file,
                        range,
                    };
                    result = Err(Flow::Trap(t, placed));
                    break;
                }
                Err(flow) => {
                    result = Err(flow);
                    break;
                }
            }
        }
        self.memory.truncate(0);
        self.memory.pop_frame();
        result
    }

    /// The values trait method `d`'s `ensures` name with `old`, on entry to impl method `f`'s
    /// call, by where each `old` is.
    fn trait_olds(
        &mut self,
        f: &FnDef,
        d: &FnDef,
        given: &[Value],
    ) -> Eval<HashMap<TextRange, Value>> {
        let clauses = Self::clauses(d);
        let mut olds = HashMap::new();
        let calls: Vec<SyntaxNode> = clauses
            .iter()
            .filter(|(r, _)| !*r)
            .flat_map(|(_, e)| e.syntax().descendants())
            .filter(|c| {
                c.kind() == K::CALL_EXPR
                    && c.children()
                        .find_map(ast::Expr::cast)
                        .is_some_and(|x| segments(x.syntax()) == ["old"])
            })
            .collect();
        if calls.is_empty() {
            return Ok(olds);
        }
        self.contract_frame(f, d, given);
        let mut result = Ok(());
        for call in calls {
            let Some(arg) = call
                .child(K::ARG_LIST)
                .and_then(ast::ArgList::cast)
                .and_then(|l| l.args().next())
                .and_then(|a| a.expr())
            else {
                continue;
            };
            match self.eval(&arg) {
                Ok(v) => {
                    olds.insert(call.text_range(), v);
                }
                Err(flow) => {
                    result = Err(flow);
                    break;
                }
            }
        }
        self.memory.truncate(0);
        self.memory.pop_frame();
        result.map(|()| olds)
    }

    /// Trait method `d`'s `ensures`, as impl method `f` returns `v`: a broken one is reported at
    /// its clause, in the trait's file (`contract.trait.1`).
    fn trait_ensures(&mut self, f: &FnDef, d: &FnDef, given: &[Value], v: Value) -> Eval {
        let clauses = Self::clauses(d);
        if !clauses.iter().any(|(r, _)| !*r) {
            return Ok(v);
        }
        self.contract_frame(f, d, given);
        self.memory.push("result".to_string(), v);
        let mut broken = None;
        for (_, e) in clauses.iter().filter(|(r, _)| !*r) {
            match self.eval(e) {
                Ok(Value::Bool(true)) => {}
                Ok(_) => {
                    let t = crate::Trap {
                        class: TrapClass::Postcondition,
                        file: d.file,
                        range: e.syntax().text_range(),
                    };
                    broken = Some(Flow::Trap(t, d.user));
                    break;
                }
                Err(flow) => {
                    broken = Some(flow);
                    break;
                }
            }
        }
        let slot = self.memory.slot("result").expect("`result`");
        let v = self.memory.load(&self.memory.here(slot));
        self.memory.truncate(0);
        self.memory.pop_frame();
        match broken {
            Some(flow) => Err(flow),
            None => Ok(v),
        }
    }

    fn invoke_inner(
        &mut self,
        f: &FnDef,
        args: Vec<Value>,
        mut types: HashMap<String, Head>,
        range: TextRange,
    ) -> Eval {
        if self.memory.depth() >= MAX_DEPTH {
            return Err(trap(TrapClass::StackOverflow, range));
        }
        // A stub mod's function without a body (`mod.stub.1`).
        if f.node.body().is_none() && f.user {
            return Err(trap(TrapClass::Unimplemented, range));
        }
        // The prelude's built-in methods have no body (`#[intrinsic]`).
        if f.node.body().is_none() {
            let head = types.get("Self").cloned().unwrap_or(Head::Unit);
            // A conversion's target (`num.convert.1`).
            self.convert_to = types.get("T").cloned();
            return self.intrinsic(f, &head, &args, range);
        }
        let params: Vec<ast::Param> = f
            .node
            .params()
            .map(|l| l.params().collect())
            .unwrap_or_default();
        let skip = usize::from(f.self_kind.is_some());
        for (p, v) in params.iter().zip(&args[skip..]) {
            if let Some(t) = p.ty() {
                self.infer_types(&t, v, &f.params, &mut types);
            }
        }
        // A template's method: its parameter names the struct (`comptime.template.1`).
        if let Some((var, head)) = &f.template {
            types.insert(var.clone(), head.clone());
        }
        let caller_user = self.memory.user();
        let caller_tracked = self.memory.tracked();
        let caller_file = self.memory.file().unwrap_or(0);
        // The callee sees only its parameters, in a frame of its own.
        let file = f.user.then_some(f.file);
        self.memory
            .push_frame(types, file, f.module as usize, f.tracked);
        // The arguments as given, for a trait's method's contracts whose parameters destructure
        // (`contract.trait.1`).
        let given: Vec<Value> = if self.trait_decl(f).is_some() {
            args.clone()
        } else {
            Vec::new()
        };
        let mut args = args.into_iter();
        // A method taking `&mut self` leaves its struct's invariants holding
        // (`contract.invariant.1`): what `self` points to, checked when it returns.
        let mut changed = None;
        if f.self_kind.is_some() {
            let v = args.next().expect("`self`");
            if f.self_kind == Some(SelfKind::RefMut)
                && let Value::Ref(p, _) = &v
            {
                changed = Some(p.clone());
            }
            self.memory.push("self".to_string(), v);
        }
        for (p, v) in params.iter().zip(args) {
            let pat = p.pat().expect("a parameter pattern");
            let v = self.deref_coerced(v, p.ty().as_ref(), range)?;
            let v = self.typed(v, p.ty().as_ref());
            let slot = self.memory.temp(v);
            let mut binds = Vec::new();
            let matched = self.matches(&pat, &Src::Place(slot, false), &mut binds);
            debug_assert!(matched, "parameter patterns are irrefutable");
            self.bind(binds);
        }
        self.bind_effects(&f.node);
        // Contracts (`contract.1`): the preconditions hold, or the caller is at fault; then the
        // values `old(e)` keeps.
        let contracts: Vec<(bool, ast::Expr)> = f
            .node
            .syntax()
            .children()
            .filter(|c| c.kind() == K::CONTRACT)
            .filter_map(|c| {
                let requires = c.token(K::REQUIRES_KW).is_some();
                c.children()
                    .find_map(ast::Expr::cast)
                    .map(|e| (requires, e))
            })
            .collect();
        for (_, e) in contracts.iter().filter(|(r, _)| *r) {
            match self.eval(e) {
                Ok(Value::Bool(true)) => {}
                Ok(_) => {
                    self.memory.pop_frame();
                    let t = crate::Trap {
                        class: TrapClass::Precondition,
                        file: caller_file,
                        range,
                    };
                    return Err(Flow::Trap(t, caller_user && !caller_tracked));
                }
                Err(flow) => {
                    self.memory.pop_frame();
                    return Err(flow);
                }
            }
        }
        // Its trait's method's contracts (`contract.trait.1`): the `requires`, the caller's fault.
        let decl = self.trait_decl(f);
        if let Some(d) = &decl
            && let Err(flow) = self.trait_requires(
                f,
                d,
                &given,
                caller_file,
                caller_user && !caller_tracked,
                range,
            )
        {
            self.memory.pop_frame();
            return Err(flow);
        }
        let mut olds = HashMap::new();
        if let Some(d) = &decl {
            match self.trait_olds(f, d, &given) {
                Ok(kept) => olds.extend(kept),
                Err(flow) => {
                    self.memory.pop_frame();
                    return Err(flow);
                }
            }
        }
        for (_, e) in contracts.iter().filter(|(r, _)| !*r) {
            for call in e.syntax().descendants() {
                if call.kind() != K::CALL_EXPR {
                    continue;
                }
                let Some(callee) = call.children().find_map(ast::Expr::cast) else {
                    continue;
                };
                if segments(callee.syntax()) != ["old"] {
                    continue;
                }
                let Some(arg) = call
                    .child(K::ARG_LIST)
                    .and_then(ast::ArgList::cast)
                    .and_then(|l| l.args().next())
                    .and_then(|a| a.expr())
                else {
                    continue;
                };
                match self.eval(&arg) {
                    Ok(v) => {
                        olds.insert(call.text_range(), v);
                    }
                    Err(flow) => {
                        self.memory.pop_frame();
                        return Err(flow);
                    }
                }
            }
        }
        self.olds.push(olds);
        let me = super::CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let saved_home = self.home.replace(me);
        let saved_body = std::mem::replace(&mut self.closure_body, false);
        let result = self.wrapped_body(f, 0, range);
        self.home = saved_home;
        self.closure_body = saved_body;
        let result = match result {
            Ok(v) | Err(Flow::Return(v)) => Ok(v),
            // A closure written in this call `escape`d (`expr.escape.1`).
            Err(Flow::Escape(to, v)) if to == me => Ok(v),
            // `?` on `None` in a function returning an `Option` returns `None`.
            Err(Flow::Absent) => Ok(Value::Adt {
                ty: "Option".to_string(),
                variant: "None".to_string(),
                fields: Vec::new(),
            }),
            Err(f) => Err(f),
        };
        // The result, where the function's type is a borrow of what it dereferences to
        // (`type.deref.coerce.1`).
        let result = match result {
            Ok(v) => {
                let ret = f.node.ret_type().and_then(|r| r.ty());
                let v = self.as_written(v, ret.as_ref(), f.module as usize);
                // A number where the result's type names one: of that type (`num.lit.1`), as
                // `fn zero() -> u8 { 0 }` gives a `u8`.
                let v = crate::num::typed(v, ret.as_ref());
                self.deref_coerced(v, ret.as_ref(), range)
            }
            r => r,
        };
        let result = match (result, changed) {
            (Ok(v), Some(p)) => {
                let at = f.node.name().map_or(range, |n| n.syntax().text_range());
                self.invariant(&p, at).map(|()| v)
            }
            (r, _) => r,
        };
        // The postconditions, with `result` the value returned.
        let result = match result {
            Ok(v) if contracts.iter().any(|(r, _)| !*r) => {
                let mark = self.memory.mark();
                self.memory.push("result".to_string(), v);
                let mut broken = None;
                for (_, e) in contracts.iter().filter(|(r, _)| !*r) {
                    match self.eval(e) {
                        Ok(Value::Bool(true)) => {}
                        Ok(_) => {
                            broken = Some(trap(TrapClass::Postcondition, e.syntax().text_range()));
                            break;
                        }
                        Err(flow) => {
                            broken = Some(flow);
                            break;
                        }
                    }
                }
                let slot = self.memory.slot("result").expect("`result`");
                let v = self.memory.load(&self.memory.here(slot));
                self.memory.truncate(mark);
                match broken {
                    Some(flow) => Err(flow),
                    None => Ok(v),
                }
            }
            r => r,
        };
        // Its trait's method's `ensures` (`contract.trait.1`).
        let result = match (result, &decl) {
            (Ok(v), Some(d)) => self.trait_ensures(f, d, &given, v),
            (r, _) => r,
        };
        self.olds.pop();
        // The parameters are dropped at the end of the call; a destructor's `self` only by its
        // fields.
        let result = if matches!(result, Err(Flow::Trap(..))) {
            result
        } else {
            let mut result = result;
            if let Ok(v) = &mut result {
                self.keep_captures(v, 0);
            }
            while let Some((name, v)) = self.memory.pop() {
                let own = !(f.destructor && name == "self");
                if let Err(e) = self.drop_value(v, own, range) {
                    result = Err(e);
                    break;
                }
            }
            result
        };
        self.memory.pop_frame();
        // A trap in the prelude's code is reported where the file's code called it.
        match result {
            Err(Flow::Trap(mut t, false)) if f.user && !f.tracked => {
                t.file = f.file;
                Err(Flow::Trap(t, true))
            }
            // A trap in the prelude's code or a `#[track_caller]` function is reported where it
            // was called from, and on up while that is in one too (`attr.track-caller.1`).
            Err(Flow::Trap(mut t, false)) if caller_user => {
                t.range = range;
                t.file = caller_file;
                Err(Flow::Trap(t, !caller_tracked))
            }
            r => r,
        }
    }

    /// The declaration, in its trait, of the method `name` that impl `k` defines, if `k` is an
    /// impl of a trait: where the method's defaults are written.
    fn trait_method(&self, k: usize, name: &str) -> Option<FnDef> {
        let t = self.program.impls[k].trait_.as_ref()?;
        self.program.traits.get(t)?.methods.get(name).cloned()
    }

    /// The arguments of a call of `f` at `node`, in its parameters' order (`expr.call.named.1`):
    /// `first` (a receiver), then the `written` ones, positional ones in order and named ones by
    /// their names, and for each one left out its default (`expr.call.default.1`), its own or
    /// `inherited`'s (the trait's method's), evaluated in its module.
    fn arranged(
        &mut self,
        f: &FnDef,
        inherited: Option<&FnDef>,
        node: &SyntaxNode,
        first: Vec<Value>,
        written: Vec<Value>,
    ) -> Eval<Vec<Value>> {
        let params: Vec<ast::Param> = f
            .node
            .params()
            .map(|l| l.params().collect())
            .unwrap_or_default();
        let labels: Vec<Option<String>> = node
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .map(|l| {
                l.args()
                    .filter(|a| a.expr().is_some())
                    .map(|a| a.label().map(|t| t.text().to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let mut out = first;
        // `Type::method(x, …)` passes `self` as its first argument.
        let mut written = written;
        let mut labels = labels;
        if f.self_kind.is_some() && out.is_empty() && !written.is_empty() {
            out.push(written.remove(0));
            if !labels.is_empty() {
                labels.remove(0);
            }
        }
        if labels.iter().all(Option::is_none) && written.len() == params.len() {
            out.extend(written);
            return Ok(out);
        }
        let name = |p: &ast::Param| {
            p.pat().map(|q| {
                q.syntax()
                    .text()
                    .to_string()
                    .trim_start_matches("mut ")
                    .trim()
                    .to_string()
            })
        };
        let mut slots: Vec<Option<Value>> = vec![None; params.len()];
        let mut next = 0;
        for (v, label) in written.into_iter().zip(labels) {
            let k = match label {
                None => {
                    next += 1;
                    next - 1
                }
                Some(l) => params
                    .iter()
                    .position(|p| name(p).as_deref() == Some(l.as_str()))
                    .expect("a checked named argument"),
            };
            slots[k] = Some(v);
        }
        for (k, slot) in slots.into_iter().enumerate() {
            let v = match slot {
                Some(v) => v,
                None => {
                    let own = params[k].syntax().children().find_map(ast::Expr::cast);
                    let (e, from) = match own {
                        Some(e) => (e, f),
                        None => {
                            let g = inherited.expect("a checked default");
                            let p = g
                                .node
                                .params()
                                .and_then(|l| l.params().nth(k))
                                .expect("the trait's parameter");
                            let e = p
                                .syntax()
                                .children()
                                .find_map(ast::Expr::cast)
                                .expect("a checked default");
                            (e, g)
                        }
                    };
                    let file = from.user.then_some(from.file);
                    self.memory
                        .push_frame(HashMap::new(), file, from.module as usize, false);
                    let v = self.eval(&e);
                    self.memory.pop_frame();
                    v?
                }
            };
            out.push(v);
        }
        Ok(out)
    }

    /// A call of a function, a tuple struct or variant, a function of a type (`Type::f`,
    /// `T::f`), or a trait's method (`Trait::f`) (`expr.call.1`, `expr.struct.1`,
    /// `expr.path.assoc.1`).
    pub(super) fn call(&mut self, node: &SyntaxNode, e: &ast::Expr, range: TextRange) -> Eval {
        let callee = &e.sub_exprs()[0];
        let args: Vec<ast::Expr> = node
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .map(|l| l.args().filter_map(|a| a.expr()).collect())
            .unwrap_or_default();
        let segments = segments(callee.syntax());
        let local = matches!(segments.as_slice(), [one] if self.memory.slot(one).is_some());
        // `old(e)` in a postcondition: `e` as it was on entry (`contract.old.1`).
        if segments == ["old"]
            && !local
            && let Some(v) = self.olds.last().and_then(|o| o.get(&node.text_range()))
        {
            return Ok(v.clone());
        }
        // A closure (`expr.closure.call.1`), or one kept in a box (`expr.closure.stored.1`).
        if local || !matches!(callee, ast::Expr::Path(_)) {
            let p = self.place(callee)?;
            if let Some(c) = self.closure_at(p, range)? {
                let values = self.eval_all(&args)?;
                return self.call_closure(&c, values, range);
            }
        }
        let item = |one: &str| self.program.lookup(self.memory.module(), one).is_some();
        // `discard` is in the prelude too (`err.discard.1`).
        if !local && matches!(segments.as_slice(), [one] if one == "discard" && !item(one)) {
            return self.discard(&args, range);
        }
        // `assert` is in the prelude, so a local or item of that name comes first
        // (`expr.assert.1`).
        if !local && matches!(segments.as_slice(), [one] if one == "assert" && !item(one)) {
            return match self.eval(&args[0])? {
                Value::Bool(true) => Ok(Value::Unit),
                _ => Err(trap(TrapClass::Assertion, range)),
            };
        }
        // So are `unreachable` and `todo` (`expr.unreachable.1`, `expr.todo.1`).
        if !local && matches!(segments.as_slice(), [one] if one == "unreachable" && !item(one)) {
            return Err(trap(TrapClass::Unreachable, range));
        }
        if !local && matches!(segments.as_slice(), [one] if one == "todo" && !item(one)) {
            return Err(trap(TrapClass::Unimplemented, range));
        }
        let resolved = self.resolve(&segments);
        let is_fn = !local
            && matches!(&resolved, Some((Def::Item(k), n)) if *n == segments.len() && self.program.fns.contains_key(k));
        if !local
            && !is_fn
            && let Some((ty, info)) = self.ctor(&segments)
        {
            let variant = info.name.clone();
            let types = info.types.clone();
            let fields: Vec<Value> = self
                .eval_all(&args)?
                .into_iter()
                .enumerate()
                .map(|(i, v)| self.typed(v, types.get(i).and_then(Option::as_ref)))
                .collect();
            return Ok(Value::Adt {
                ty,
                variant,
                fields,
            });
        }
        let turbofish = callee
            .syntax()
            .child(K::PATH)
            .and_then(|p| p.children().find(|c| c.kind() == K::GENERIC_ARGS));
        if is_fn && let Some((Def::Item(k), _)) = &resolved {
            let f = self.program.fns[k].clone();
            let mut types = self.turbofish(turbofish, &f.params);
            self.bind_by_context(node, &f, &f.params, &mut types);
            let values = self.eval_all(&args)?;
            let values = self.arranged(&f, None, node, Vec::new(), values)?;
            return self.invoke(&f, values, types, range);
        }
        // A const holding a function, called (`comptime.static.2`): the function it holds.
        if !local
            && let Some(p) = self.const_place(callee.syntax())?
            && let Some(c) = self.closure_at(p, range)?
        {
            let values = self.eval_all(&args)?;
            return self.call_closure(&c, values, range);
        }
        let (ty, name) = segments.split_at(segments.len() - 1);
        let name = &name[0];
        match ty {
            [] => unreachable!("a checked call"),
            ty => {
                let values = self.eval_all(&args)?;
                // `X::new(v)` of a refinement (`refine.new.1`).
                if let Some((Def::Item(k), n)) = self.resolve(ty)
                    && n == ty.len()
                    && name == "new"
                    && self.program.types.get(&k).is_some_and(|t| t.pred.is_some())
                {
                    return self.refine(&k, values.into_iter().next().expect("a value"), range);
                }
                // `Trait::method(x, …)`: for the kind of value `x` is.
                if let Some((Def::Item(k), n)) = self.resolve(ty)
                    && n == ty.len()
                    && self.program.traits.contains_key(&k)
                {
                    // With no value to choose the impl by (`Default::default()`): by the type
                    // its context names.
                    if values.is_empty() {
                        let head = self.context_head(node).expect("a checked call");
                        let m = self
                            .program
                            .trait_method(&k, &head, name)
                            .expect("a checked call");
                        return self.run_method(m, &head, values, range);
                    }
                    return self.call_trait(&k, name, values, range);
                }
                // `T::refine(v)`, `T` a refinement (`refine.trait.1`).
                if name == "refine"
                    && let [t] = ty
                    && let Some(Head::Adt(k)) = self.memory.type_of(&refined_key(t))
                {
                    return self.refine(&k, values.into_iter().next().expect("a value"), range);
                }
                let head = self.type_head(ty);
                // A packed struct of its bits (`num.packed.1`).
                if name == "from_bits"
                    && let Head::Adt(k) = &head
                    && self.program.adts.get(k).is_some_and(|a| a.packed)
                    && let Some(v) = values.first()
                {
                    // Its bits, typed or a literal not typed yet (`num.lit.1`).
                    let bits = match v {
                        Value::Num(_, b) => *b,
                        Value::Int(i) => *i as u128,
                        Value::BigLit(i) => *i as u128,
                        Value::HugeLit(u) => *u,
                        v => unreachable!("a packed struct's bits: {v:?}"),
                    };
                    return Ok(self.unpack(k, bits));
                }
                let m = self
                    .program
                    .type_fns(&head, name)
                    .into_iter()
                    .next()
                    .expect("a checked function of a type");
                if let Method::Code(f, imp) = m {
                    let mut types = HashMap::new();
                    types.insert("Self".to_string(), head.clone());
                    if let Some(k) = imp
                        && f.self_kind.is_some()
                        && let Some(first) = values.first()
                    {
                        let i = &self.program.impls[k];
                        let v = self.target_shallow(first);
                        self.infer_types(&i.self_ty, &v, &i.params, &mut types);
                    }
                    // A function with no `self` called through a type parameter whose type
                    // arguments are known (`T::deserialize`, `T` an `Untrusted<int>`): the
                    // impl's parameters are those arguments, by where its type names them.
                    if let Some(k) = imp
                        && let [p] = ty
                        && self.memory.type_of(p).is_some()
                    {
                        let i = &self.program.impls[k];
                        self.bind_impl_params(&i.self_ty, &i.params, p, &mut types);
                        self.copy_args(p, "Self", &mut types);
                    }
                    let own = callee
                        .syntax()
                        .child(K::PATH)
                        .and_then(|p| p.children().filter(|c| c.kind() == K::GENERIC_ARGS).last());
                    types.extend(self.turbofish(own, &f.params));
                    let mut names = f.params.clone();
                    if let Some(k) = imp {
                        names.extend(self.program.impls[k].params.iter().cloned());
                    }
                    self.bind_by_context(node, &f, &names, &mut types);
                    let inherited = imp.and_then(|k| self.trait_method(k, name));
                    let values = self.arranged(&f, inherited.as_ref(), node, Vec::new(), values)?;
                    return self.invoke(&f, values, types, range);
                }
                self.run_method(m, &head, values, range)
            }
        }
    }

    /// Whether `segments` name a function, or a trait's method (`Trait::method`).
    pub(super) fn fn_path(&self, segments: &[String]) -> bool {
        // A tuple struct or variant (`Some`), as a value.
        if let Some((_, info)) = self.ctor(segments) {
            return info.shape == crate::program::Shape::Tuple;
        }
        match self.resolve(segments) {
            Some((Def::Item(k), n)) if n == segments.len() => self.program.fns.contains_key(&k),
            Some((Def::Item(k), n))
                if n + 1 == segments.len() && self.program.traits.contains_key(&k) =>
            {
                true
            }
            // A type's function (`Vec::new`).
            _ if segments.len() >= 2 => {
                let (ty, name) = segments.split_at(segments.len() - 1);
                let head = self.type_head(ty);
                self.program
                    .methods(&head, &name[0])
                    .iter()
                    .any(|m| matches!(m, Method::Code(..)))
            }
            _ => false,
        }
    }

    /// The kind of value the type path `ty` names (`int`, `Vec`, a type parameter).
    pub(super) fn type_head(&self, ty: &[String]) -> Head {
        match ty {
            [t] if t == "int" || t == "i64" => Head::Int,
            [t] if crate::num::Kind::named(t).is_some() => {
                Head::Num(crate::num::Kind::named(t).expect("a number type"))
            }
            [t] if t == "bool" => Head::Bool,
            [t] if t == "char" => Head::Char,
            [t] if t == "str" => Head::Str,
            [t] if t == "Buf" => Head::Buf,
            [t] if self.memory.type_of(t).is_some() => {
                self.memory.type_of(t).expect("known").clone()
            }
            // `T::Bits`: the associated type of the impl for what `T` is (`generic.assoc.1`).
            [t, name] if let Some(head) = self.memory.type_of(t) => self
                .program
                .impls
                .iter()
                .find(|i| i.head == head && i.types.contains_key(name))
                .map(|i| self.program.head_in(i.module as usize, &i.types[name]))
                .expect("a checked associated type"),
            path => match self.resolve(path) {
                // A refinement with impls of its own (`refine.own.1`).
                Some((Def::Item(k), _)) if self.program.own.contains(&k) => {
                    let t = &self.program.types[&k];
                    let base = self.program.head_in(t.module, &t.ty);
                    Head::Refined(k, Box::new(base))
                }
                Some((Def::Item(k), _)) => Head::Adt(k),
                _ => Head::Adt(path.join("::")),
            },
        }
    }

    /// A call of the function or trait method path `node` names, with `values`
    /// (`expr.fn-value.1`).
    pub(super) fn call_fn_path(
        &mut self,
        node: &SyntaxNode,
        values: Vec<Value>,
        range: TextRange,
    ) -> Eval {
        let segments = segments(node);
        // A tuple struct or variant: built from the values.
        if let Some((ty, info)) = self.ctor(&segments) {
            let variant = info.name.clone();
            let types = info.types.clone();
            let fields = values
                .into_iter()
                .enumerate()
                .map(|(i, v)| self.typed(v, types.get(i).and_then(Option::as_ref)))
                .collect();
            return Ok(Value::Adt {
                ty,
                variant,
                fields,
            });
        }
        match self.resolve(&segments) {
            Some((Def::Item(k), n)) if n == segments.len() => {
                let f = self.program.fns[&k].clone();
                let turbofish = node
                    .child(K::PATH)
                    .and_then(|p| p.children().find(|c| c.kind() == K::GENERIC_ARGS));
                let types = self.turbofish(turbofish, &f.params);
                self.invoke(&f, values, types, range)
            }
            Some((Def::Item(k), n))
                if n + 1 == segments.len() && self.program.traits.contains_key(&k) =>
            {
                let name = segments.last().expect("a method's name").clone();
                self.call_trait(&k, &name, values, range)
            }
            // A type's function.
            _ => {
                let (ty, name) = segments.split_at(segments.len() - 1);
                let head = self.type_head(ty);
                let m = self
                    .program
                    .type_fns(&head, &name[0])
                    .into_iter()
                    .find(|m| matches!(m, Method::Code(..)))
                    .expect("a checked function of a type");
                self.run_method(m, &head, values, range)
            }
        }
    }

    /// `receiver.name(args)`: the method is looked for on the receiver's value, then on a
    /// borrow of it, then on a `&mut` borrow of it, and then the same for what it points to if
    /// it is a borrow (`expr.method.1`).
    pub(super) fn method_call(
        &mut self,
        node: &SyntaxNode,
        e: &ast::Expr,
        range: TextRange,
    ) -> Eval {
        // A selectable function's receive, done already by a `select` (`task.select.4`).
        if self.received.as_ref().is_some_and(|(r, _)| *r == range) {
            return Ok(self.received.take().expect("received").1);
        }
        let receiver = &e.sub_exprs()[0];
        // A method's name may be a keyword (`s.spawn(…)`).
        let name = ast::member_name(node)
            .expect("a method name")
            .text()
            .to_string();
        let args: Vec<ast::Expr> = node
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .map(|l| l.args().filter_map(|a| a.expr()).collect())
            .unwrap_or_default();
        // `w.write_fmt(fmt"…")` (`text.write.2`): the literal written straight onto `w`.
        if name == "write_fmt"
            && let [arg] = args.as_slice()
            && let ast::Expr::Literal(_) = arg
            && let Some(tok) = arg
                .syntax()
                .child_tokens()
                .find(|t| t.kind() == K::TAGGED_STRING)
        {
            let v = match self.place_of(receiver)? {
                Some((p, _)) => Value::Ref(p, true),
                None => self.eval(receiver)?,
            };
            let mut at = match v {
                Value::Ref(p, _) => p,
                other => self.memory.temp(other),
            };
            while let Value::Ref(q, _) = self.memory.load(&at) {
                at = q;
            }
            self.fmt_into(&tok, &at, true)?;
            return Ok(Value::Unit);
        }
        // A reflected variant's `is(x)` and `make()` (`comptime.template.variant.1`).
        if let Some((key, i)) = self.reflected_variant(receiver.syntax()) {
            let info = &self.program.adts[&key].variants[i];
            let variant = info.name.clone();
            return match name.as_str() {
                // Its shape, in `if const` (`comptime.template.if.1`).
                "is_unit" => Ok(Value::Bool(info.fields.is_empty())),
                "is_positional" => Ok(Value::Bool(
                    !info.fields.is_empty() && info.shape != crate::program::Shape::Named,
                )),
                "make" => Ok(Value::Adt {
                    ty: key,
                    variant,
                    fields: Vec::new(),
                }),
                _ => {
                    let mut v = self.eval(&args[0])?;
                    while let Value::Ref(p, _) = v {
                        v = self.memory.load(&p);
                    }
                    Ok(Value::Bool(
                        matches!(&v, Value::Adt { variant: w, .. } if *w == variant),
                    ))
                }
            };
        }
        // `t.variant_count()` in a template (`comptime.template.if.1`): an enum's number of
        // variants.
        if name == "variant_count"
            && let Some(Head::Adt(k)) = self.template_type(receiver)
            && let Some(adt) = self.program.adts.get(&k)
        {
            return Ok(Value::Int(adt.variants.len() as i64));
        }
        // `t.is_enum()`, `t.is_unit()` and `t.is_positional()` in a template
        // (`comptime.template.if.1`): what kind of type `t` is.
        if matches!(name.as_str(), "is_enum" | "is_unit" | "is_positional")
            && let Some(head) = self.template_type(receiver)
        {
            let adt = match &head {
                Head::Adt(k) => self.program.adts.get(k),
                _ => None,
            };
            let first = adt.filter(|a| !a.is_enum).map(|a| &a.variants[0]);
            let answer = match name.as_str() {
                "is_enum" => adt.is_some_and(|a| a.is_enum),
                "is_unit" => first.is_some_and(|v| v.fields.is_empty()),
                _ => first.is_some_and(|v| {
                    !v.fields.is_empty() && v.shape != crate::program::Shape::Named
                }),
            };
            return Ok(Value::Bool(answer));
        }
        // A reflected field's `is_refined()` and `new(e)` (`comptime.template.field.1`), and
        // `is_pub()` (`comptime.template.field.2`).
        if let Some((key, i)) = self.reflected(receiver.syntax()) {
            let refined = self.field_refinement(&key, i);
            return match name.as_str() {
                "is_refined" => Ok(Value::Bool(refined.is_some())),
                // `f.is_option()` and `f.is_default()` (`comptime.template.field.3`).
                "is_option" | "is_default" => {
                    let (_, v, _) = self
                        .reflected_of(receiver.syntax())
                        .expect("a reflected field");
                    let (option, default) = self.field_option_default(&key, v, i);
                    Ok(Value::Bool(if name == "is_option" {
                        option
                    } else {
                        default
                    }))
                }
                "is_pub" => {
                    let (_, v, _) = self
                        .reflected_of(receiver.syntax())
                        .expect("a reflected field");
                    Ok(Value::Bool(self.field_is_pub(&key, v, i)))
                }
                // `f.implements(Trait)` (`comptime.template.if.1`): whether the field's type,
                // as declared, does; a type parameter does where every type does.
                "implements" => {
                    let (_, v, _) = self
                        .reflected_of(receiver.syntax())
                        .expect("a reflected field");
                    Ok(Value::Bool(self.field_implements(&key, v, i, &args[0])))
                }
                _ => {
                    let v = self.eval(&args[0])?;
                    let k = refined.expect("a checked refinement");
                    self.refine(&k, v, range)
                }
            };
        }
        let (place, indirect) = match self.place_of(receiver)? {
            Some(p) => p,
            None => {
                let v = self.eval(receiver)?;
                (self.memory.temp(v), false)
            }
        };
        // The receiver, to find the method by: with each `Buf` in it cut to its first element
        // (`Value::shallow`), as copying a large value at each call would cost its size. Text
        // that is parsed, and a tagged literal that is read, are needed whole.
        let value = if matches!(name.as_str(), "parse_quantity" | "read") {
            self.memory.load(&place)
        } else {
            self.memory.load_shallow(&place)
        };
        // A packed struct's bits (`num.packed.1`).
        if name == "to_bits" && args.is_empty() {
            let mut v = self.memory.load(&place);
            while let Value::Ref(q, _) = &v {
                v = self.memory.load(q);
            }
            if let Value::Adt { ty, .. } = &v
                && self.program.adts.get(ty).is_some_and(|a| a.packed)
            {
                let key = ty.clone();
                let bits = self.pack(&key, &v);
                let w = self.packed_width(&key);
                return Ok(Value::Num(bits_kind(w), bits));
            }
        }
        // A quantity's methods (`unit.method.1`), and text read as one (`unit.parse.1`).
        if name == "parse_quantity"
            && let Some(v) = self.parse_quantity(node, &value, range)?
        {
            return Ok(v);
        }
        if let Some(v) = self.quantity_method(node, &name, &value, &args, range)? {
            return Ok(v);
        }
        // A tagged literal's `read` (`comptime.tag.fields.1`).
        if name == "read" {
            let mut w = place.clone();
            let mut v = value.clone();
            while let Value::Ref(q, _) = &v {
                w = q.clone();
                v = self.memory.load(&w);
            }
            if let Value::Adt { ty, variant, .. } = &v
                && ty == super::fields::WRAPPER
            {
                let spec = variant.clone();
                let text = self.eval(&args[0])?;
                return self.read_fields(&w, &spec, text, range);
            }
        }
        // An anonymous impl's method is its closure; one it leaves out, the trait's default.
        // A boxed one is reached through its box (`expr.anon-impl.2`).
        let (anon, inside) = match self.target(value.clone()) {
            Value::Adt { ty, fields, .. } if ty == "Box" => match fields.first() {
                Some(Value::Buf(_, xs)) if matches!(xs.first(), Some(Value::Anon(..))) => {
                    (xs[0].clone(), true)
                }
                _ => (Value::Unit, false),
            },
            v => (v, false),
        };
        if let Value::Anon(tr, methods) = anon {
            let values = self.eval_all(&args)?;
            if let Some((_, c)) = methods.iter().find(|(n, _)| *n == name) {
                return self.call_closure(c, values, range);
            }
            let f = self.program.traits[&tr]
                .methods
                .get(&name)
                .cloned()
                .expect("a checked method");
            let recv = match value {
                Value::Ref(mut p, m) if inside => {
                    p.path.extend([0, 0]);
                    Value::Ref(p, m)
                }
                Value::Ref(..) => value,
                _ if inside => {
                    let mut p = place;
                    p.path.extend([0, 0]);
                    Value::Ref(p, true)
                }
                _ => Value::Ref(place, true),
            };
            let mut all = vec![recv];
            all.extend(values);
            return self.invoke(&f, all, HashMap::new(), range);
        }
        // The steps: the receiver itself, then what it points to.
        // Through every borrow: `self` of a method of an impl for `&str` is a `&&str`.
        let mut steps = vec![(place.clone(), value.clone(), indirect)];
        let mut at = value.clone();
        while let Value::Ref(q, _) = &at {
            let next = self.memory.load_shallow(q);
            steps.push((q.clone(), next.clone(), true));
            at = next;
        }
        let mut found = None;
        let mut from = 0;
        loop {
            'search: for (p, v, ind) in &steps[from..] {
                let head = v.head();
                // By value: `self` of the receiver's kind, or `&self` / `&mut self` of what a borrow
                // points to.
                let mut by_value = Vec::new();
                for m in self.program.methods(&head, &name) {
                    if m.self_kind() == Some(SelfKind::Value) {
                        by_value.push((m, head.clone()));
                    }
                }
                if let Value::Ref(q, mutable) = v {
                    let inner = self.memory.with(q, Value::head);
                    for m in self.program.methods(&inner, &name) {
                        match m.self_kind() {
                            Some(SelfKind::Ref) => by_value.push((m, inner.clone())),
                            Some(SelfKind::RefMut) if *mutable => by_value.push((m, inner.clone())),
                            _ => {}
                        }
                    }
                }
                if let Some((m, h)) = by_value.into_iter().next() {
                    let recv = if matches!(m.self_kind(), Some(SelfKind::Value)) {
                        self.take(p, *ind)
                    } else {
                        v.clone()
                    };
                    found = Some((m, h, recv));
                    break 'search;
                }
                for (kind, mutable) in [(SelfKind::Ref, false), (SelfKind::RefMut, true)] {
                    if let Some(m) = self
                        .program
                        .methods(&head, &name)
                        .into_iter()
                        .find(|m| m.self_kind() == Some(kind))
                    {
                        // A `&str` is its text already: it is passed as it is, not borrowed again.
                        let recv = match v {
                            Value::Str(_) if !mutable => v.clone(),
                            _ => Value::Ref(p.clone(), mutable),
                        };
                        // A `&mut` of the receiver as written (`p.items.push(x)`).
                        if mutable && *p == place {
                            let depth = self.memory.depth();
                            self.lent
                                .insert((p.clone(), depth), super::exprs::fields_of(receiver));
                        }
                        found = Some((m, head.clone(), recv));
                        break 'search;
                    }
                }
            }
            // None: what the receiver dereferences to, through `Deref` (`expr.method.deref.1`).
            if found.is_some() {
                break;
            }
            from = steps.len();
            let (p, v, _) = steps.last().cloned().expect("a receiver");
            let Value::Adt { .. } = &v else { break };
            let Some(q) = self.deref_place(p, range)? else {
                break;
            };
            let mut at = self.memory.load_shallow(&q);
            steps.push((q, at.clone(), true));
            while let Value::Ref(q, _) = &at {
                let next = self.memory.load_shallow(q);
                steps.push((q.clone(), next.clone(), true));
                at = next;
            }
        }
        // A borrow is `Copy`, so its `clone` is a copy of it, where what it points to has none
        // (`&str`'s); and so is a closure that is `Copy` (`expr.closure.copy.1`).
        if found.is_none()
            && name == "clone"
            && let v @ (Value::Str(_) | Value::Ref(..) | Value::Closure(_)) =
                self.target(value.clone())
        {
            return Ok(v);
        }
        let (m, head, recv) = found.unwrap_or_else(|| {
            panic!(
                "a checked method call: `{name}` on {:?}",
                self.target(value.clone())
            )
        });
        // Each argument where its parameter's type is written (`num.lit.1`), when none is
        // named: positional arguments are the parameters in order.
        let labelled = node
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .is_some_and(|l| l.args().any(|a| a.label().is_some()));
        let written = match &m {
            Method::Code(f, _) if !labelled => {
                let params: Vec<ast::Param> = f
                    .node
                    .params()
                    .map(|l| l.params().collect())
                    .unwrap_or_default();
                let mut out = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let ty = params.get(i).and_then(ast::Param::ty);
                    out.push(self.eval_as(a, ty.as_ref())?);
                }
                out
            }
            _ => self.eval_all(&args)?,
        };
        let values = match &m {
            Method::Code(f, imp) => {
                let inherited = imp.and_then(|k| self.trait_method(k, &name));
                self.arranged(f, inherited.as_ref(), node, vec![recv], written)?
            }
            _ => {
                let mut values = vec![recv];
                values.extend(written);
                values
            }
        };
        if let Method::Code(f, imp) = &m {
            let mut types = HashMap::new();
            types.insert("Self".to_string(), head.clone());
            if let Some(k) = *imp {
                let i = &self.program.impls[k];
                let sv = self.target_shallow(&values[0]);
                self.infer_types(&i.self_ty, &sv, &i.params, &mut types);
            }
            types.extend(self.turbofish(node.child(K::GENERIC_ARGS), &f.params));
            // A type parameter only the result names (`collect`'s `C`, `field`'s `T`): the type
            // the context writes, with its arguments (`iter.collect.1`), or else the kind the
            // context names.
            self.bind_by_context(node, f, &f.params, &mut types);
            if let Some(ret) = f.node.ret_type().and_then(|r| r.ty()) {
                let ret = ret.syntax().text().to_string();
                if f.params.contains(&ret)
                    && !types.contains_key(&ret)
                    && let Some(head) = self.context_head(node)
                {
                    types.insert(ret, head);
                }
            }
            let f = f.clone();
            return self.invoke(&f, values, types, range);
        }
        self.run_method(m, &head, values, range)
    }
}

/// Where a frame's types keep the refinement type parameter `name` is bound to.
fn refined_key(name: &str) -> String {
    format!("{name}#refined")
}

/// The key under which type parameter `name`'s type argument `i` is kept beside it: `T<0>` is
/// `int` while `T` is an `Untrusted<int>`.
pub(super) fn arg_key(name: &str, i: usize) -> String {
    format!("{name}<{i}>")
}

/// The type arguments written in type `t` (`int` of `Untrusted<int>`), in order.
fn type_args(t: &ast::Type) -> Vec<ast::Type> {
    if !matches!(t, ast::Type::Path(_)) {
        return Vec::new();
    }
    t.syntax()
        .descendants()
        .into_iter()
        .find(|c| c.kind() == K::GENERIC_ARGS)
        .into_iter()
        .flat_map(|g| g.children().collect::<Vec<_>>())
        .filter(|c| c.kind() == K::TYPE_ARG)
        .filter_map(|c| c.children().find_map(ast::Type::cast))
        .collect()
}

/// A length written as `a * N + k` for one of the parameters `names` (`generic.const.3`): the
/// parameter, `a` and `k`. `None` if it names none of them, more than one, or applies another
/// operation to one.
fn linear_len(e: &ast::Expr, names: &[String]) -> Option<(String, i64, i64)> {
    let node = e.syntax();
    match e {
        ast::Expr::Literal(_) => {
            let tok = node.child_tokens().find(|t| t.kind() == K::INTEGER)?;
            let v = i64::try_from(ast::int_value(tok.text())?).ok()?;
            Some((String::new(), 0, v))
        }
        ast::Expr::Paren(_) => linear_len(&node.children().find_map(ast::Expr::cast)?, names),
        ast::Expr::Path(_) => {
            let name = node.text().to_string();
            names.contains(&name).then_some((name, 1, 0))
        }
        ast::Expr::Bin(_) => {
            let parts = e.sub_exprs();
            let [l, r] = parts.as_slice() else {
                return None;
            };
            let (x, a, k) = linear_len(l, names)?;
            let (y, b, j) = linear_len(r, names)?;
            let one = |x: String, y: String| match (x.is_empty(), y.is_empty()) {
                (true, _) => Some(y),
                (_, true) => Some(x),
                _ if x == y => Some(x),
                _ => None,
            };
            match ast::operator(node)?.kind() {
                K::PLUS => Some((one(x, y)?, a + b, k + j)),
                K::MINUS => Some((one(x, y)?, a - b, k - j)),
                K::STAR if a == 0 => Some((y, b * k, j * k)),
                K::STAR if b == 0 => Some((x, a * j, k * j)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The unsigned integer kind of width `w`, a packed struct's bits (`num.packed.1`): `u1` for none.
fn bits_kind(w: u32) -> crate::num::Kind {
    crate::num::Kind::named(&format!("u{}", w.clamp(1, 128))).expect("an unsigned integer kind")
}
