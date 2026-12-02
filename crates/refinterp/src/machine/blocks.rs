//! Blocks and statements: scopes, `defer` blocks, `let` and expression statements.

use moddil_syntax::SyntaxKind as K;
use moddil_syntax::ast::{self, AstNode};

use crate::value::Value;
use crate::{Eval, Flow};

use super::Machine;
use super::patterns::Src;

impl Machine<'_> {
    /// Whether block `d` (an `errdefer`'s) names a variable whose value was moved out: a
    /// linear value consumed already, which it would otherwise consume again (`lin.errdefer.1`).
    fn names_a_moved(&self, d: &ast::Block) -> bool {
        d.syntax()
            .descendants()
            .into_iter()
            .filter(|n| n.kind() == K::PATH_EXPR)
            .any(|n| {
                let name = n.text().to_string();
                self.memory.slot(name.trim()).is_some_and(|slot| {
                    let p = self.memory.here(slot);
                    self.memory.with(&p, |v| matches!(v, Value::Moved))
                })
            })
    }

    /// A block. Leaving it in any way but a trap runs its `defer` blocks and drops its
    /// variables, in the reverse of the order they were reached (`stmt.defer.1`,
    /// `own.drop.1`). Leaving it with an error also runs its `errdefer` blocks, whose own
    /// errors are suppressed (`stmt.errdefer.1`).
    pub(super) fn block(&mut self, b: &ast::Block) -> Eval {
        let range = b.syntax().text_range();
        let mark = self.memory.mark();
        self.defers.push(Vec::new());
        let mut result = self.block_inner(b);
        // A trap in an isolated scope unwinds the task (`task.isolate.1`); once it unwinds,
        // cancellation is not seen again.
        if let Err(f @ Flow::Trap(..)) = result {
            result = Err(self.isolate(f));
        }
        if matches!(result, Err(Flow::Unwind)) {
            self.unwinding();
        }
        let defers = self.defers.pop().expect("this block's defers");
        if !matches!(result, Err(Flow::Trap(..))) {
            for (d, at, err) in defers.iter().rev() {
                // The variables declared after the `defer` are dropped before it runs.
                result = self.exit(*at, result, range);
                if matches!(result, Err(Flow::Trap(..))) {
                    break;
                }
                if *err {
                    // An `escape` leaves the closures and functions in between as an error
                    // does, but the function it goes to returns (`expr.escape.1`).
                    let escaping = matches!(&result, Err(Flow::Escape(to, _))
                        if self.home != Some(*to) || self.closure_body);
                    if !escaping && !matches!(result, Err(Flow::Fail(..) | Flow::Unwind)) {
                        continue;
                    }
                    // One that names a value consumed already has nothing to clean up
                    // (`lin.errdefer.1`).
                    if self.names_a_moved(d) {
                        continue;
                    }
                    // The error going on keeps its trace; the block's own errors trace apart.
                    let aside = std::mem::take(&mut self.trace);
                    let aside_suppressed = std::mem::take(&mut self.suppressed);
                    let ran = self.block(d);
                    self.trace = aside;
                    self.suppressed = aside_suppressed;
                    // Its own error is suppressed with the one going on (`err.suppressed.1`).
                    if let Err(Flow::Fail(e, _)) = &ran {
                        self.suppressed.push(super::errors::error_type_name(e));
                    }
                    match ran {
                        Ok(_) | Err(Flow::Fail(..)) => {}
                        // Unwinding from inside it (a join of a cancelled task) leaves it, and
                        // goes on with the rest (`task.cancel.2`).
                        Err(Flow::Unwind) => result = Err(Flow::Unwind),
                        Err(f) => {
                            result = Err(f);
                            break;
                        }
                    }
                    continue;
                }
                match self.block(d) {
                    Ok(_) => {}
                    Err(Flow::Unwind) => result = Err(Flow::Unwind),
                    Err(f) => {
                        result = Err(f);
                        break;
                    }
                }
            }
        }
        // A closure the block gives keeps what it captures of the block's variables
        // (`expr.closure.result.1`).
        if let Ok(v) = &mut result {
            self.keep_captures(v, mark);
        }
        self.exit(mark, result, range)
    }

    pub(super) fn block_inner(&mut self, b: &ast::Block) -> Eval {
        for s in b.stmts() {
            let mark = self.memory.mark();
            let range = match &s {
                ast::Stmt::Let(l) => l.syntax().text_range(),
                ast::Stmt::Expr(e) => e.syntax().text_range(),
                ast::Stmt::BlockLike(x) => x.syntax().text_range(),
                ast::Stmt::Item(n) => n.text_range(),
            };
            match s {
                ast::Stmt::Let(l) => self.let_stmt(&l)?,
                ast::Stmt::Expr(e) => {
                    let x = e.expr().expect("a checked statement");
                    self.expr_stmt(&x)?;
                }
                ast::Stmt::BlockLike(x) => self.expr_stmt(&x)?,
                ast::Stmt::Item(n) => {
                    if n.kind() == K::DEFER_STMT
                        && let Some(d) = n.child(K::BLOCK).and_then(ast::Block::cast)
                    {
                        let at = self.memory.mark();
                        let err = n.token(K::ERRDEFER_KW).is_some();
                        self.defers.last_mut().expect("a block").push((d, at, err));
                    }
                }
            }
            // Temporaries are dropped at the end of their statement.
            self.drop_temps(mark, range)?;
        }
        match b.tail_expr() {
            Some(t) => {
                let mark = self.memory.mark();
                let v = self.eval_observed(&t)?;
                self.observe(t.syntax().text_range(), &v);
                self.drop_temps(mark, t.syntax().text_range())?;
                Ok(v)
            }
            None => Ok(Value::Unit),
        }
    }

    /// An expression statement: a place's value is read but not moved (`stmt.expr.1`); any
    /// other value is dropped.
    pub(super) fn expr_stmt(&mut self, x: &ast::Expr) -> Eval<()> {
        let range = x.syntax().text_range();
        if let Some((p, _)) = self.place_of(x)? {
            let v = self.memory.load(&p);
            self.observe(range, &v);
            return Ok(());
        }
        let v = self.eval_observed(x)?;
        self.observe(range, &v);
        self.drop_value(v, true, range)
    }

    /// `let p = e;` and `let p = e else { … };` (`stmt.let.1`, `stmt.let.else.1`).
    pub(super) fn let_stmt(&mut self, l: &ast::LetStmt) -> Eval<()> {
        let Some(init) = l.init() else {
            // `let x;`: the name, with no value until it is assigned (`stmt.let.uninit.1`).
            let pat = l.pat().expect("a checked `let` has a pattern");
            let src = Src::Place(self.memory.temp(Value::Moved), false);
            let mut binds = Vec::new();
            self.matches(&pat, &src, &mut binds);
            self.bind(binds);
            return Ok(());
        };
        // A sum given a unit by the type written takes it (`unit.op.add.1`).
        if let Some(t) = l.ty()
            && let Some((_, unit)) = self.type_unit(&t)
            && let ast::Expr::Bin(_) = &init
            && init
                .syntax()
                .child_tokens()
                .any(|t| matches!(t.kind(), K::PLUS | K::MINUS))
        {
            self.sum_unit = Some((init.syntax().text_range(), unit));
        }
        // A literal takes the number type written (`num.lit.1`).
        let src = match l.ty() {
            // A `Simd` or `Mask` whose lane count the type gives (`simd.make.1`).
            Some(t)
                if {
                    let n = t.syntax().text().to_string();
                    n.starts_with("Simd<") || n.starts_with("Mask<")
                } =>
            {
                let v = self.eval(&init)?;
                let v = self.typed(v, Some(&t));
                Src::Place(self.memory.temp(v), false)
            }
            // A quantity, in the unit written (`unit.conv.1`).
            Some(t) if t.syntax().child(K::UNIT_SUFFIX).is_some() => {
                let v = self.eval(&init)?;
                let v = self.typed(v, Some(&t));
                Src::Place(self.memory.temp(v), false)
            }
            Some(t)
                if {
                    let n = t.syntax().text().to_string();
                    let n = n.trim();
                    crate::num::Kind::named(n).is_some() || n == "int" || n == "i64"
                } =>
            {
                let v = self.eval_as(&init, Some(&t))?;
                {
                    let v = self.typed(v, Some(&t));
                    Src::Place(self.memory.temp(v), false)
                }
            }
            // A borrow, which may be converted (`type.deref.coerce.1`).
            Some(t @ ast::Type::Ref(_)) => {
                let v = self.eval(&init)?;
                let v = self.deref_coerced(v, Some(&t), init.syntax().text_range())?;
                {
                    let v = self.typed(v, Some(&t));
                    Src::Place(self.memory.temp(v), false)
                }
            }
            // A tuple: each element takes its own type (`let (x, y): (u8, u8) = (250, 10)`).
            Some(t @ ast::Type::Tuple(_)) => {
                let tys: Vec<ast::Type> =
                    t.syntax().children().filter_map(ast::Type::cast).collect();
                let v = match &init {
                    ast::Expr::Tuple(_) if init.sub_exprs().len() == tys.len() => {
                        let mut xs = Vec::new();
                        for (x, ty) in init.sub_exprs().iter().zip(&tys) {
                            let v = self.eval_as(x, Some(ty))?;
                            xs.push(self.typed(v, Some(ty)));
                        }
                        Value::Tuple(xs)
                    }
                    _ => {
                        let v = self.eval(&init)?;
                        self.typed(v, Some(&t))
                    }
                };
                Src::Place(self.memory.temp(v), false)
            }
            // A refinement with impls of its own: its value is told from its base's
            // (`refine.own.1`).
            Some(t)
                if matches!(
                    self.program.head_in(self.memory.module(), &t),
                    crate::value::Head::Refined(..)
                ) =>
            {
                let v = self.eval(&init)?;
                let v = self.typed(v, Some(&t));
                Src::Place(self.memory.temp(v), false)
            }
            // A number where a `Wrapping<T>` is written, wrapped (`num.wrap.3`).
            Some(t) if t.syntax().text().to_string().starts_with("Wrapping<") => {
                let v = self.eval(&init)?;
                let v = self.typed(v, Some(&t));
                Src::Place(self.memory.temp(v), false)
            }
            _ => self.scrutinee(&init)?,
        };
        let pat = l.pat().expect("a checked `let` has a pattern");
        let mut binds = Vec::new();
        let matched = self.matches(&pat, &src, &mut binds);
        self.matched(l.syntax().text_range())?;
        if matched {
            self.bind(binds);
            return Ok(());
        }
        let else_ = l
            .syntax()
            .child(K::LET_ELSE)
            .and_then(|e| e.child(K::BLOCK))
            .and_then(ast::Block::cast)
            .expect("a refutable `let` has an `else`");
        // The `else` block never finishes normally, so this returns its `Flow`.
        self.block(&else_)?;
        unreachable!("the `else` block of `let … else` diverges")
    }

    /// What a pattern matches against the value of `e`: `e`'s own place if it is one, or else
    /// a nameless variable holding its value.
    pub(super) fn scrutinee(&mut self, e: &ast::Expr) -> Eval<Src> {
        if let Some((p, indirect)) = self.place_of(e)? {
            return Ok(Src::Place(p, indirect));
        }
        let v = self.eval(e)?;
        Ok(Src::Place(self.memory.temp(v), false))
    }
}
