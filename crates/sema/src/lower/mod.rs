//! Lowering a body from the syntax tree to HIR: the `body` query.
//!
//! [`Lowerer`] holds two components: [`names::Names`] (the locals, loops and `defer` blocks in
//! scope) and a [`Scope`] (what the names in types refer to). The lowering is split by topic:
//! [`paths`] (what a value path names), [`exprs`] and [`patterns`].

use crate::items::LangType;
use moddil_cast::Fit;
use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::collect::{expr_at, node_at, source};
use crate::hir::{
    Body, Expr, ExprId, ExprKind, FmtPiece, Local, LocalId, Pat, PatId, PatKind, Stmt,
};
use crate::items::{Container, Def, FnSig, Src};
use crate::resolve::{Scope, generic_args, resolve_type};
use crate::{
    AdtId, Code, Db, Diagnostic, FnId, Item, ItemTree, ModuleId, Owner, ParamId, TraitId, Ty,
    TypeId,
};

mod exprs;
mod fold;
mod names;
mod parts;
mod paths;
mod patterns;
mod property;
pub(crate) mod selectable;
mod templates;
pub(crate) mod text;
mod wrappers;

use names::Names;

/// A body in HIR, with the problems found while lowering it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Lowered {
    /// The body.
    pub body: Body,
    /// Unresolved names, unsupported constructs and the like.
    pub diagnostics: Vec<Diagnostic>,
}

/// The HIR of a function's or a test's body.
#[salsa::tracked(returns(ref))]
pub fn body<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Lowered {
    let program = owner.program(db);
    let items = crate::typed_item_tree(db, program);
    let (src, module) = match owner.item(db) {
        Item::Fn(i) => (items.fns[i].src, items.fns[i].module),
        Item::Closure(..) => unreachable!("a closure's body is its function's or test's"),
        Item::Test(t) => {
            let t = &items.tests[t];
            (Src::File(t.file), t.module)
        }
    };
    let (root, text) = source(db, program, src);
    // An example in a doc comment (`test.doc.1`): its own source, whose ranges are the file's.
    let example = match owner.item(db) {
        Item::Test(i)
            if !items.tests[i].property
                && node_at(&root, K::TEST_ITEM, items.tests[i].node).is_none() =>
        {
            let at = items.tests[i].node;
            moddil_syntax::doc_examples(&root, text)
                .into_iter()
                .find(|e| e.range == at)
        }
        _ => None,
    };
    let example_root = example
        .as_ref()
        .map(|e| moddil_syntax::parse(&e.source).syntax());
    let root = example_root.unwrap_or(root);
    let text = example.as_ref().map_or(text, |e| e.source.as_str());
    let mut cx = Lowerer::new(items, text, src, module);
    match owner.item(db) {
        Item::Fn(i) => cx.function(&items.fns[i], &root),
        // One that is not run: its function needs more than a test has.
        Item::Test(i) if !crate::runs(db, program, &items.tests[i]) => cx.nothing(),
        Item::Test(i) if items.tests[i].property => {
            cx.property(&items.tests[i], &root);
        }
        Item::Test(i) => cx.test(&items.tests[i], &root),
        Item::Closure(..) => {}
    }
    cx.out
}

/// The names a pattern binds as it is lowered.
#[derive(Default)]
struct Binds {
    /// Each name bound so far, with its local and where it is bound.
    names: Vec<(String, LocalId, TextRange)>,
    /// In the second and later alternatives of an or-pattern: the locals the first alternative
    /// bound, so every alternative binds the same ones.
    reuse: Vec<(String, LocalId)>,
}

impl Binds {
    /// The names bound, with their locals, in order.
    fn into_names(self) -> impl Iterator<Item = (String, LocalId)> {
        self.names.into_iter().map(|(n, l, _)| (n, l))
    }
}

/// What a value path names.
enum Resolved {
    Local(LocalId),
    /// A function, with the type arguments for its own parameters.
    Fn(FnId, Vec<Ty>),
    /// A struct (variant 0) or an enum's variant, with the type's arguments.
    Ctor(AdtId, u32, Vec<Ty>),
    /// `Type::name`.
    AssocFn(Ty, String, TextRange, Option<Vec<Ty>>),
    /// `Trait::name`: the trait, the method, the trait's arguments and the method's.
    TraitFn(TraitId, FnId, Vec<Ty>, Option<Vec<Ty>>),
}

struct Lowerer<'a> {
    text: &'a str,
    items: &'a ItemTree,
    out: Lowered,
    /// The steps a `#[fuel(n)]` on the statement being lowered gives its `const { }` blocks.
    fuel: Option<u64>,
    /// The locals, loops and `defer` blocks in scope.
    names: Names,
    /// The innermost closure being lowered, if any.
    closure: Option<ExprId>,
    /// While a postcondition is lowered: the `old(e)` values it names so far.
    olds: Option<Vec<(LocalId, ExprId)>>,
    /// What the names in types refer to; types left out are inferred.
    types: Scope<'a>,
    /// In a method instantiated from a derive's template: what the template's parameter is.
    template: Option<&'a crate::items::Template>,
    /// The reflected fields and variants `inline for` names in scope, innermost last: each
    /// name and what it reflects.
    reflected: Vec<(String, templates::Reflect)>,
    /// The arms of the matches `inline for v in variants(t) { if v.is(x) { … } }` lowers to,
    /// innermost last: in each, which variant `x` is, and the locals its fields are bound to.
    known: Vec<templates::Known>,
    /// The source the body is in.
    src: Src,
    /// The parts of the template being lowered, innermost last (`comptime.template.part.1`):
    /// each one's function, and the closure its call is in.
    parts: Vec<(FnId, Option<ExprId>)>,
    /// How many `unsafe` blocks the expression being lowered is in (`expr.unsafe.1`).
    unsafe_depth: u32,
    /// While a selectable function's rest is lowered: where its receive is, and the local that
    /// holds what was received in its place (`task.select.4`).
    received: Option<(TextRange, LocalId)>,
    /// How many anonymous impls' methods the expression being lowered is in: `escape` leaves
    /// none (`expr.escape.2`).
    anon_depth: u32,
    /// In a trait's method's `ensures` function (`contract.trait.1`): its olds parameter, and
    /// how many `old(e)` have been read from it so far, in order.
    olds_from: Option<(LocalId, usize)>,
    /// In a refinement's `holds_ref`, its parameter, a borrow: the predicate's `self` is the
    /// value it points to, as it is the value itself in `holds`, so that it is written of a
    /// value for both (`f(&self)`, `*self`).
    pointed: Option<LocalId>,
}

impl<'a> Lowerer<'a> {
    /// A lowerer of a body in module `module` of source `src`, whose text is `text`.
    fn new(items: &'a ItemTree, text: &'a str, src: Src, module: ModuleId) -> Lowerer<'a> {
        Lowerer {
            text,
            items,
            out: Lowered::default(),
            fuel: None,
            names: Names::default(),
            closure: None,
            olds: None,
            types: Scope {
                holes: true,
                module,
                derived: src == Src::Derived,
                ..Scope::new(items)
            },
            template: None,
            reflected: Vec::new(),
            known: Vec::new(),
            src,
            parts: Vec::new(),
            unsafe_depth: 0,
            received: None,
            anon_depth: 0,
            olds_from: None,
            pointed: None,
        }
    }

    /// The body of the function with signature `sig`, whose source's root is `root`: its
    /// block, or what the compiler writes for a function that has none of its own.
    fn function(&mut self, sig: &'a FnSig, root: &SyntaxNode) {
        let node = node_at(root, K::FN_ITEM, sig.node).and_then(ast::FnItem::cast);
        self.signature_scope(sig);
        self.params(sig, node.as_ref());
        // A trait's method's contracts (`contract.trait.1`), in its hidden functions.
        if let (Some((_, part)), Some(f)) = (sig.contract(), &node) {
            self.trait_contracts(f.syntax(), part);
            return;
        }
        // A part of a `#[selectable]` impl method, for a `select` through a bound
        // (`task.select.5`).
        if let (Some((_, rest)), Some(f)) = (sig.select_part(), &node) {
            self.select_part(f, rest);
            return;
        }
        if let Some((t, is_new)) = sig.refine() {
            let id = if is_new {
                self.refinement_new(sig, t)
            } else {
                self.refinement_holds(sig, root)
            };
            self.out.body.root = Some(id);
            return;
        }
        if let Some(adt) = sig.made() {
            self.out.body.root = Some(self.struct_made(sig, adt, root));
            return;
        }
        if sig.is_const_item() {
            self.const_init(sig, root);
            return;
        }
        // Contracts (`contract.1`), a trait's method's default body's too.
        if let Some(f) = &node {
            self.contracts(f.syntax(), &sig.ret);
        }
        // Wrappers (`attr.around.1`), on a free function or an inherent impl's method
        // (`attr.around.method.1`) that is not `const`, with plain parameters.
        if let Some(f) = &node
            && crate::wrap::key(self.items, sig).is_some()
            && !sig.is_const
            && sig.src.is_file()
            && crate::wrap::params(f.syntax()).is_some()
        {
            let attrs = crate::wrap::around_attrs(f.syntax());
            if !attrs.is_empty() {
                let id = self.wrapped(sig, &attrs, f.body().as_ref());
                self.out.body.root = Some(id);
                return;
            }
        }
        let Some(block) = node.and_then(|f| f.body()) else {
            return;
        };
        let id = self.block(&block);
        self.out.body.root = Some(id);
        // A selectable function's parts (`task.select.4`).
        if sig.selectable && sig.control & crate::items::SUSPEND != 0 {
            self.selectable_parts(sig, &block);
        }
    }

    /// What the names in types mean in the body of the function with signature `sig`: its type
    /// parameters and bounds, its template's parameter, and `Self`.
    fn signature_scope(&mut self, sig: &'a FnSig) {
        let items = self.items;
        self.types.params = &sig.generics.params;
        self.types.preds = &sig.generics.preds;
        self.template = sig.template.as_ref();
        self.types.template = sig.template.as_ref().map(|t| (t.var.as_str(), &t.ty));
        match sig.container {
            Container::Impl(k) => {
                let imp = &items.impls[k];
                self.types.self_ty = Some(imp.self_ty.clone());
                self.types.impl_assoc = imp.trait_ref.clone().map(|t| (t, imp.assoc.clone()));
            }
            Container::Trait(t) => {
                self.types.self_ty = Some(Ty::Param(ParamId::SELF, "Self".into()));
                self.types.trait_ctx = Some(t);
            }
            Container::Free => {}
        }
    }

    /// A local for each parameter of `sig`, bound to its name or matched with its pattern
    /// (found in the function's `node`), and one for each effect `sig` names.
    fn params(&mut self, sig: &FnSig, node: Option<&ast::FnItem>) {
        let param_nodes: Vec<ast::Param> = node
            .and_then(ast::FnItem::params)
            .map(|l| l.params().collect())
            .unwrap_or_default();
        // `self` has no `PARAM` node.
        let skip = usize::from(sig.self_kind.is_some());
        let mut binds = Binds::default();
        for (k, p) in sig.params.iter().enumerate() {
            let local = self.out.body.locals.alloc(Local {
                name: p.name.clone().unwrap_or_else(|| "_".to_string()),
                mutable: p.mutable,
                range: p.range,
                closure: None,
            });
            self.out.body.params.push(local);
            if let Some(name) = &p.name {
                self.names.bind(name.clone(), local);
            } else if p.destructures
                && let Some(pat) = param_nodes
                    .iter()
                    .filter_map(ast::Param::pat)
                    .find(|pat| pat.syntax().text_range() == p.range)
                    .or_else(|| {
                        k.checked_sub(skip)
                            .and_then(|k| param_nodes.get(k))
                            .and_then(ast::Param::pat)
                    })
            {
                let id = self.pat(&pat, &mut binds);
                self.out.body.param_pats.push((local, id));
            }
        }
        self.names.bind_all(binds.into_names());
        for (k, e) in sig.effects.iter().enumerate() {
            if let Some(name) = &e.name {
                let local = self.hidden_local(name, e.range);
                self.out.body.effect_locals.push((local, k));
                self.names.bind(name.clone(), local);
            }
        }
    }

    /// A local called `name` that is not `mut`, declared at `range`.
    fn hidden_local(&mut self, name: &str, range: TextRange) -> LocalId {
        self.out.body.locals.alloc(Local {
            name: name.to_string(),
            mutable: false,
            range,
            closure: None,
        })
    }

    /// The body of refinement `t`'s `new` (`refine.new.1`), whose signature is `sig`:
    /// `{ let (ok, v) = holds(self); if ok { v as X } else { fail RefinementError { … } } }`.
    fn refinement_new(&mut self, sig: &FnSig, t: TypeId) -> ExprId {
        let items = self.items;
        let range = sig.name_range;
        let this = self.out.body.params[0];
        let def = &items.types[t];
        let r = def.refinement.as_ref().expect("a refinement");
        // With `new`'s type parameters, which are the refinement's.
        let holds = self.alloc(
            ExprKind::Fn {
                func: r.holds,
                args: def.identity(),
            },
            range,
        );
        let arg = self.alloc(ExprKind::Local(this), range);
        let call = self.alloc(
            ExprKind::Call {
                callee: holds,
                args: vec![arg],
            },
            range,
        );
        let ok = self.hidden_local("{ok}", range);
        let value = self.hidden_local("{value}", range);
        let ok_pat = self.alloc_pat(
            PatKind::Bind {
                local: ok,
                sub: None,
            },
            range,
        );
        let value_pat = self.alloc_pat(
            PatKind::Bind {
                local: value,
                sub: None,
            },
            range,
        );
        let pair = self.alloc_pat(
            PatKind::Tuple {
                pats: vec![ok_pat, value_pat],
                rest: None,
            },
            range,
        );
        let cond = self.alloc(ExprKind::Local(ok), range);
        let v = self.alloc(ExprKind::Local(value), range);
        let then = self.alloc(ExprKind::Refine(v, t), range);
        let else_ = self.refinement_error(def, value, range);
        let test = self.alloc(
            ExprKind::If {
                cond,
                then,
                else_: Some(else_),
            },
            range,
        );
        self.alloc(
            ExprKind::Block {
                stmts: vec![Stmt::Let {
                    pat: pair,
                    ty: None,
                    init: Some(call),
                    else_: None,
                }],
                tail: Some(test),
                observe_tail: false,
            },
            range,
        )
    }

    /// `fail RefinementError { … }` for the value in local `value`, which refinement `def`
    /// does not hold for: the refinement's name, its clause and the value, shown by `Debug`.
    fn refinement_error(
        &mut self,
        def: &crate::items::TypeDef,
        value: LocalId,
        range: TextRange,
    ) -> ExprId {
        let r = def.refinement.as_ref().expect("a refinement");
        let name = self.alloc(ExprKind::Fmt(vec![FmtPiece::Lit(def.name.clone())]), range);
        let clause = self.alloc(ExprKind::Fmt(vec![FmtPiece::Lit(r.clause.clone())]), range);
        let shown_v = self.alloc(ExprKind::Local(value), range);
        let shown = self.alloc(
            ExprKind::Fmt(vec![FmtPiece::Hole(
                shown_v,
                crate::hir::Spec {
                    debug: true,
                    ..crate::hir::Spec::default()
                },
            )]),
            range,
        );
        let Some(adt) = self.items.lang(LangType::RefinementError) else {
            return self.missing(range);
        };
        let err = self.alloc(
            ExprKind::Adt {
                adt,
                variant: 0,
                fields: vec![(0, name), (1, clause), (2, shown)],
                args: Vec::new(),
            },
            range,
        );
        self.alloc(ExprKind::Fail(err), range)
    }

    /// The body of a refinement's `holds` (`refine.new.1`), whose signature is `sig`:
    /// `(p, self)`, `p` the refinement's predicate, read from its `type` item under `root`.
    fn refinement_holds(&mut self, sig: &FnSig, root: &SyntaxNode) -> ExprId {
        let range = sig.name_range;
        let this = self.out.body.params[0];
        // `check` of a scalar is `{ let self = *at; p }`.
        let copied = (sig.name == "check").then(|| {
            let at = self.alloc(ExprKind::Local(this), range);
            let value = self.alloc(ExprKind::Deref(at), range);
            let local = self.hidden_local("self", range);
            self.names.bind("self".to_string(), local);
            let pat = self.alloc_pat(PatKind::Bind { local, sub: None }, range);
            Stmt::Let {
                pat,
                ty: None,
                init: Some(value),
                else_: None,
            }
        });
        self.pointed = (sig.name == "holds_ref").then_some(this);
        let pred = node_at(root, K::TYPE_ITEM, sig.node)
            .and_then(|n| n.children().find_map(ast::Expr::cast));
        let pred = match pred {
            Some(e) => self.expr(&e),
            None => self.missing(range),
        };
        // `holds_ref` is `p` of what `self`, a borrow, points to (`refine.pat.2`).
        if let Some(copied) = copied {
            self.alloc(
                ExprKind::Block {
                    stmts: vec![copied],
                    tail: Some(pred),
                    observe_tail: false,
                },
                range,
            )
        } else if sig.name == "holds_ref" {
            pred
        } else {
            let back = self.alloc(ExprKind::Local(this), range);
            self.alloc(ExprKind::Tuple(vec![pred, back]), range)
        }
    }

    /// The body of the function that makes struct `adt` of its fields' values, its parameters
    /// (`comptime.template.new.1`), whose signature is `sig`, its item under `root`: with each
    /// field's name a borrow of its value, `if a { if b { Ok(S { … }) } else { Err("b") } } else
    /// { Err("a") }`, for the invariants `a` and `b`.
    fn struct_made(&mut self, sig: &FnSig, adt: AdtId, root: &SyntaxNode) -> ExprId {
        let range = sig.name_range;
        let def = &self.items.adts[adt];
        let ty = def.ty(adt);
        self.types.self_ty = Some(ty.clone());
        let values = self.out.body.params.clone();
        let mut stmts = Vec::new();
        for (param, &value) in sig.params.iter().zip(&values) {
            let value = self.alloc(ExprKind::Local(value), range);
            let lent = ExprKind::Ref {
                mutable: false,
                expr: value,
            };
            let lent = self.alloc(lent, range);
            let name = param.name.clone().unwrap_or_default();
            let local = self.hidden_local(&name, param.range);
            self.names.bind(name, local);
            let pat = self.alloc_pat(PatKind::Bind { local, sub: None }, range);
            stmts.push(Stmt::Let {
                pat,
                ty: None,
                init: Some(lent),
                else_: None,
            });
        }
        let invariants: Vec<ast::Expr> = [K::STRUCT_ITEM, K::VIEW_ITEM]
            .into_iter()
            .find_map(|k| node_at(root, k, sig.node))
            .map_or(Vec::new(), |n| crate::derive::invariants(&n).collect());
        let asked: Vec<(ExprId, String)> = (invariants.iter())
            .map(|e| (self.expr(e), e.syntax().text().trim().to_string()))
            .collect();
        let fields = (values.iter().enumerate())
            .map(|(i, &v)| (i.fit::<u32>(), self.alloc(ExprKind::Local(v), range)))
            .collect();
        let whole = ExprKind::Adt {
            adt,
            variant: 0,
            fields,
            args: def.generics.identity(),
        };
        let whole = self.alloc(whole, range);
        let mut out = self.made_or_clause(&ty, 0, whole, range);
        for (cond, clause) in asked.into_iter().rev() {
            let clause = self.alloc(ExprKind::Str(clause), range);
            let broken = self.made_or_clause(&ty, 1, clause, range);
            let asked = ExprKind::If {
                cond,
                then: out,
                else_: Some(broken),
            };
            out = self.alloc(asked, range);
        }
        let body = ExprKind::Block {
            stmts,
            tail: Some(out),
            observe_tail: false,
        };
        self.alloc(body, range)
    }

    /// `Ok(value)`, or `Err(value)` for variant 1, of a `Result<made, &str>`.
    fn made_or_clause(
        &mut self,
        made: &Ty,
        variant: u32,
        value: ExprId,
        range: TextRange,
    ) -> ExprId {
        let Some(adt) = self.items.lang(LangType::Result) else {
            return self.missing(range);
        };
        let result = ExprKind::Adt {
            adt,
            variant,
            fields: vec![(0, value)],
            args: vec![made.clone(), Ty::reference(false, Ty::Str)],
        };
        self.alloc(result, range)
    }

    /// A const item's body, which is its initialiser: `sig` is the item's, or a default
    /// argument's, whose expression is where the signature says.
    fn const_init(&mut self, sig: &FnSig, root: &SyntaxNode) {
        let init = if sig.is_default() {
            expr_at(root, sig.node)
        } else {
            node_at(root, K::CONST_ITEM, sig.node)
                .and_then(|n| n.children().find_map(ast::Expr::cast))
        };
        if let Some(e) = init {
            let id = self.expr(&e);
            self.out.body.root = Some(id);
            // `#[fuel(n)] const …` (`comptime.eval.2`).
            let item = node_at(root, K::CONST_ITEM, sig.node);
            if let Some(n) = item.as_ref().and_then(|i| self.fuel_attr(i)) {
                self.out.body.fuel.insert(id, n);
            }
        }
    }

    /// The body of `test`, whose source's root is `root`: its block, after the root
    /// capabilities it takes.
    fn test(&mut self, test: &'a crate::items::TestSig, root: &SyntaxNode) {
        // A test run for listed types (`test.for.2`): its type parameter names this instance's
        // type.
        if let Some((name, ty)) = &test.instance {
            self.types.template = Some((name.as_str(), ty));
        }
        let block = node_at(root, K::TEST_ITEM, test.node)
            .and_then(ast::TestItem::cast)
            .and_then(|t| t.body());
        // The root capabilities it takes (`test.cap.1`): each bound to one made as `main`'s
        // are, its handle zero, before its block.
        let mut caps = Vec::new();
        for (name, ty, range) in &test.caps {
            let Ty::Adt(adt, ..) = ty else {
                continue;
            };
            let local = self.hidden_local(name, *range);
            self.names.bind(name.clone(), local);
            caps.push((local, *adt, *range));
        }
        let Some(block) = block else {
            return;
        };
        let mut id = self.block(&block);
        if !caps.is_empty() {
            let stmts = caps
                .into_iter()
                .map(|(local, adt, range)| self.root_capability(local, adt, range))
                .collect();
            let range = self.out.body.exprs[id].range;
            id = self.alloc(
                ExprKind::Block {
                    stmts,
                    tail: Some(id),
                    observe_tail: false,
                },
                range,
            );
        }
        self.out.body.root = Some(id);
    }

    /// `let local = Cap { 0, … };`: a root capability of type `adt`, its handle zero
    /// (`test.cap.1`).
    fn root_capability(&mut self, local: LocalId, adt: AdtId, range: TextRange) -> Stmt {
        let init = self.zeroed(adt, range);
        let pat = self.alloc_pat(PatKind::Bind { local, sub: None }, range);
        Stmt::Let {
            pat,
            ty: None,
            init: Some(init),
            else_: None,
        }
    }
}

impl Lowerer<'_> {
    /// `Cap { 0, … }`: struct `adt` with each field zero, one that is a struct itself (the
    /// handles `Stdio` hands out) made so too.
    fn zeroed(&mut self, adt: AdtId, range: TextRange) -> ExprId {
        let types: Vec<Ty> = self.items.adts[adt].variants[0]
            .fields
            .iter()
            .map(|f| f.ty.clone())
            .collect();
        let fields = types
            .iter()
            .enumerate()
            .map(|(k, ty)| {
                let value = match ty {
                    Ty::Adt(inner, ..) if !self.items.adts[*inner].is_enum => {
                        self.zeroed(*inner, range)
                    }
                    _ => self.alloc(ExprKind::Int(ast::IntValue::from(0)), range),
                };
                (k.fit::<u32>(), value)
            })
            .collect();
        let made = self.alloc(
            ExprKind::Adt {
                adt,
                variant: 0,
                fields,
                args: Vec::new(),
            },
            range,
        );
        self.out.body.made_roots.insert(made);
        made
    }

    /// What the item name `name` means in the body's module.
    fn item(&self, name: &str) -> Option<Def> {
        self.items.lookup(self.types.module, name)
    }

    /// The types in a `GENERIC_ARGS` node, for something with `want` parameters.
    fn type_args(&mut self, node: &SyntaxNode, want: usize, what: &str) -> Vec<Ty> {
        let mut ds = Vec::new();
        let (types, assoc) = generic_args(node, &self.types, &mut ds);
        for (_, r, _) in assoc {
            ds.push(Diagnostic::error(
                Code::E0413,
                r,
                "associated types are fixed in bounds, not in a call",
            ));
        }
        let ok = crate::resolve::arity(what, want, types.len(), node.text_range(), &mut ds);
        self.out.diagnostics.extend(ds);
        if ok { types } else { vec![Ty::Error; want] }
    }

    fn alloc(&mut self, kind: ExprKind, range: TextRange) -> ExprId {
        let e = self.out.body.exprs.alloc(Expr { kind, range });
        if self.unsafe_depth > 0 {
            self.out.body.in_unsafe.insert(e);
        }
        e
    }

    fn alloc_pat(&mut self, kind: PatKind, range: TextRange) -> PatId {
        self.out.body.pats.alloc(Pat { kind, range })
    }

    fn error(&mut self, d: Diagnostic) {
        self.out.diagnostics.push(d);
    }

    fn report(&mut self, code: Code, range: TextRange, message: impl Into<String>) {
        self.error(Diagnostic::error(code, range, message));
    }

    fn unsupported(&mut self, range: TextRange, what: &str) -> ExprId {
        self.error(Diagnostic::unsupported(range, what));
        self.alloc(ExprKind::Missing, range)
    }

    fn missing(&mut self, range: TextRange) -> ExprId {
        self.alloc(ExprKind::Missing, range)
    }

    fn expr_or_missing(&mut self, e: Option<ast::Expr>, range: TextRange) -> ExprId {
        match e {
            Some(e) => self.expr(&e),
            None => self.missing(range),
        }
    }

    /// Whether a `// =>` expectation follows `end` on the same line (after an optional `;`).
    fn observed(&self, end: u32) -> bool {
        self.expectation(end).is_some()
    }

    /// The `// =>` expectation after `end` on its line, from `=>` on, if there is one.
    fn expectation(&self, end: u32) -> Option<&str> {
        let rest = self.text[end as usize..].trim_start_matches([' ', '\t']);
        let rest = rest
            .strip_prefix(';')
            .unwrap_or(rest)
            .trim_start_matches([' ', '\t']);
        rest.strip_prefix("// =>").map(str::trim_start)
    }

    /// `e`, an observed statement's expression: `try { e }` if its expectation is `fail(E)`,
    /// so the error it fails with is its value (`item.test.fail.1`).
    fn observed_expr(&mut self, e: &ast::Expr) -> ExprId {
        let fails = self
            .expectation(e.syntax().text_range().end)
            .is_some_and(|x| x.starts_with("fail("));
        let x = self.expr(e);
        if !fails {
            return x;
        }
        // `e?` in the `try`, unless written so: the call fails into it.
        let range = e.syntax().text_range();
        let x = match self.out.body.exprs[x].kind {
            ExprKind::Question(_) => x,
            _ => self.alloc(ExprKind::Question(x), range),
        };
        self.alloc(
            ExprKind::Try {
                body: x,
                catch: None,
            },
            range,
        )
    }

    fn block(&mut self, block: &ast::Block) -> ExprId {
        let node = block.syntax();
        if let Some(attr) = node
            .children()
            .find(|c| c.kind() == K::INNER_ATTR && !crate::is_doc(c))
        {
            self.error(Diagnostic::unsupported(attr.text_range(), "an attribute"));
        }
        let mark = self.names.mark();
        let named = self.types.named.len();
        let mut stmts = Vec::new();
        for s in block.stmts() {
            match s {
                ast::Stmt::Let(l) => {
                    if let Some(stmt) = self.let_stmt(&l) {
                        stmts.push(stmt);
                    }
                }
                ast::Stmt::Expr(e) => {
                    let fuel = self.fuel_attr(e.syntax());
                    let semi = e.syntax().token(K::SEMI).is_some();
                    let Some(inner) = e.expr() else { continue };
                    let observe = self.observed(inner.syntax().text_range().end);
                    let outer = self.fuel;
                    self.fuel = fuel.or(outer);
                    let expr = self.observed_expr(&inner);
                    self.fuel = outer;
                    stmts.push(Stmt::Expr {
                        expr,
                        semi,
                        observe,
                    });
                }
                ast::Stmt::BlockLike(e) => {
                    let observe = self.observed(e.syntax().text_range().end);
                    let expr = self.expr(&e);
                    stmts.push(Stmt::Expr {
                        expr,
                        semi: false,
                        observe,
                    });
                }
                ast::Stmt::Item(n) if n.kind() == K::DEFER_STMT => {
                    let Some(b) = n.child(K::BLOCK).and_then(ast::Block::cast) else {
                        self.error(Diagnostic::unsupported(
                            n.text_range(),
                            "a `defer` without a block",
                        ));
                        continue;
                    };
                    let outer = self.names.enter_defer();
                    let body = self.block(&b);
                    self.names.exit_defer(outer);
                    stmts.push(if n.token(K::ERRDEFER_KW).is_some() {
                        Stmt::ErrDefer(body)
                    } else {
                        Stmt::Defer(body)
                    });
                }
                // `const W: type = f.ty;` in a template: `W` names that type to the block's
                // end (`comptime.type.2`).
                ast::Stmt::Item(n)
                    if self.template.is_some()
                        && n.kind() == K::CONST_ITEM
                        && n.child(K::TYPE_TYPE).is_some() =>
                {
                    self.type_const(&n);
                }
                ast::Stmt::Item(n) => {
                    self.error(Diagnostic::unsupported(n.text_range(), "a local item"));
                }
            }
        }
        let (tail, observe_tail) = match block.tail_expr() {
            Some(t) => {
                let observe = self.observed(t.syntax().text_range().end);
                (Some(self.observed_expr(&t)), observe)
            }
            None => (None, false),
        };
        self.names.restore(mark);
        self.types.named.truncate(named);
        self.alloc(
            ExprKind::Block {
                stmts,
                tail,
                observe_tail,
            },
            node.text_range(),
        )
    }

    /// `n` of a `#[fuel(n)]` on `node` (`comptime.eval.2`): the steps compile-time evaluation
    /// of what it holds may take. Any other attribute is not supported here.
    fn fuel_attr(&mut self, node: &SyntaxNode) -> Option<u64> {
        let mut fuel = None;
        for attr in ast::attrs(node) {
            let n = attr
                .input()
                .filter(|_| attr.is("fuel"))
                .map(|i| i.text().to_string())
                .and_then(|t| {
                    let n = t.trim().strip_prefix('(')?.strip_suffix(')')?;
                    n.trim().replace('_', "").parse::<u64>().ok()
                });
            match n {
                Some(n) => fuel = Some(n),
                None => self.error(Diagnostic::unsupported(
                    attr.syntax().text_range(),
                    "an attribute",
                )),
            }
        }
        fuel
    }

    fn let_stmt(&mut self, l: &ast::LetStmt) -> Option<Stmt> {
        let node = l.syntax();
        let fuel = self.fuel_attr(node);
        let outer = self.fuel;
        self.fuel = fuel.or(outer);
        let stmt = self.let_stmt_inner(l);
        self.fuel = outer;
        stmt
    }

    fn let_stmt_inner(&mut self, l: &ast::LetStmt) -> Option<Stmt> {
        let node = l.syntax();
        let ty = l.ty().map(|t| {
            let mut ds = Vec::new();
            let ty = resolve_type(&t, &self.types, &mut ds);
            self.out.diagnostics.extend(ds);
            ty
        });
        let init = l.init().map(|e| self.expr(&e));
        // The `else` block does not see the pattern's names.
        let else_ = node
            .child(K::LET_ELSE)
            .and_then(|e| e.child(K::BLOCK))
            .and_then(ast::Block::cast)
            .map(|b| self.block(&b));
        let p = l.pat()?;
        let mut binds = Binds::default();
        let pat = self.pat(&p, &mut binds);
        // Without a value, one name, given its value later (`stmt.let.uninit.1`).
        if init.is_none()
            && (else_.is_some()
                || !matches!(
                    self.out.body.pats[pat].kind,
                    PatKind::Bind { sub: None, .. }
                ))
        {
            self.error(Diagnostic::unsupported(
                node.text_range(),
                "a `let` without a value that is not a single name",
            ));
        }
        self.bring_into_scope(binds);
        Some(Stmt::Let {
            pat,
            ty,
            init,
            else_,
        })
    }

    fn bring_into_scope(&mut self, binds: Binds) {
        self.names.bind_all(binds.into_names());
    }

    fn lookup(&self, name: &str) -> Option<LocalId> {
        self.names.lookup(name)
    }

    // Patterns.
}

impl Lowerer<'_> {
    /// Part `part` of the contracts of trait method `node`, as the body of its hidden function
    /// (`contract.trait.1`): its parameters, each a borrow, are bound already.
    fn trait_contracts(&mut self, node: &SyntaxNode, part: crate::items::ContractPart) {
        use crate::items::ContractPart;
        let range = node.text_range();
        let clauses: Vec<(bool, ast::Expr)> = node
            .children()
            .filter(|c| c.kind() == K::CONTRACT)
            .filter_map(|c| {
                let requires = c.token(K::REQUIRES_KW).is_some();
                c.children()
                    .find_map(ast::Expr::cast)
                    .map(|e| (requires, e))
            })
            .collect();
        let root = match part {
            // Every `requires`, joined by `&&`.
            ContractPart::Requires => {
                let mut all: Option<ExprId> = None;
                for (_, e) in clauses.iter().filter(|(r, _)| *r) {
                    let id = self.expr(e);
                    all = Some(match all {
                        None => id,
                        Some(a) => {
                            self.alloc(ExprKind::Logic(crate::hir::LogicOp::And, a, id), range)
                        }
                    });
                }
                all.unwrap_or_else(|| self.alloc(ExprKind::Bool(true), range))
            }
            // Each `old(e)` of the `ensures`, in order, kept on entry as a function's are.
            ContractPart::Olds => {
                let mut kept = Vec::new();
                for (_, e) in clauses.iter().filter(|(r, _)| !*r) {
                    for call in e.syntax().descendants_of(|k| k == K::CALL_EXPR) {
                        if !call
                            .child(K::PATH_EXPR)
                            .is_some_and(|p| p.text().to_string().trim() == "old")
                        {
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
                        let value = self.expr(&arg);
                        let local = self.out.body.locals.alloc(Local {
                            name: "{old}".to_string(),
                            mutable: false,
                            range: call.text_range(),
                            closure: None,
                        });
                        self.out.body.olds.push((local, value));
                        kept.push(self.alloc(ExprKind::Local(local), call.text_range()));
                    }
                }
                self.alloc(ExprKind::Tuple(kept), range)
            }
            // Each `ensures`, checked as a function's are when it returns: `result` and the
            // olds are its parameters.
            ContractPart::Ensures => {
                let olds = self.lookup("{olds}");
                self.olds_from = olds.map(|l| (l, 0));
                for (_, e) in clauses.iter().filter(|(r, _)| !*r) {
                    let id = self.expr(e);
                    self.out.body.ensures.push(id);
                }
                self.olds_from = None;
                self.alloc(ExprKind::Unit, range)
            }
        };
        self.out.body.root = Some(root);
    }

    /// The contracts of the function `node`: its `requires` conditions, and its `ensures`
    /// conditions, in which `result` is the value returned and `old(e)` is `e` on entry.
    fn contracts(&mut self, node: &SyntaxNode, ret: &Ty) {
        let _ = ret;
        for c in node.children().filter(|c| c.kind() == K::CONTRACT) {
            let Some(e) = c.children().find_map(ast::Expr::cast) else {
                continue;
            };
            if c.token(K::REQUIRES_KW).is_some() {
                let id = self.expr(&e);
                self.out.body.requires.push(id);
                continue;
            }
            let result = match self.out.body.result {
                Some(r) => r,
                None => {
                    let r = self.out.body.locals.alloc(Local {
                        name: "result".to_string(),
                        mutable: false,
                        range: c.text_range(),
                        closure: None,
                    });
                    self.out.body.result = Some(r);
                    r
                }
            };
            let mark = self.names.mark();
            self.names.bind("result".to_string(), result);
            self.olds = Some(Vec::new());
            let id = self.expr(&e);
            let olds = self.olds.take().unwrap_or_default();
            self.out.body.olds.extend(olds);
            self.names.restore(mark);
            self.out.body.ensures.push(id);
        }
    }
}
