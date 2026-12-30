//! A text form of MIR, in the style of Rust's MIR dumps, for snapshot tests and debugging.

use std::fmt;

use crate::{
    AggregateKind, BinOp, BlockId, Body, Const, Operand, Place, Projection, Rvalue, ScopeId,
    Statement, Terminator, UnOp,
};

impl fmt::Debug for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = format!("{:?}", self.local);
        for p in &self.projection {
            s = match p {
                Projection::Field(n) => format!("{s}.{n}"),
                Projection::Downcast(v) => format!("({s} as #{v})"),
                Projection::Deref => format!("(*{s})"),
                Projection::Index(i) => format!("{s}[{i:?}]"),
                Projection::Subslice(a, b) => format!("{s}[{a:?}..{b:?}]"),
            };
        }
        f.write_str(&s)
    }
}

impl fmt::Debug for Operand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Operand::Copy(l) => write!(f, "{l:?}"),
            Operand::Move(l) => write!(f, "move {l:?}"),
            Operand::Const(c) => write!(f, "{c:?}"),
        }
    }
}

impl fmt::Debug for Const {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Const::Int(v) => write!(f, "const {v}"),
            Const::Num(n, bits) => write!(f, "const {} {}", n.name(), crate::num_text(*n, *bits)),
            Const::Bool(v) => write!(f, "const {v}"),
            Const::Unit => write!(f, "const ()"),
            Const::Char(c) => write!(f, "const {c:?}"),
            Const::Str(i) => write!(f, "const str{i}"),
            Const::Target(i) => write!(f, "const target{i}"),
        }
    }
}

impl fmt::Display for Rvalue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rvalue::Use(a) => write!(f, "{a:?}"),
            Rvalue::Len(p) => write!(f, "Len({p:?})"),
            Rvalue::Holds(p) => write!(f, "Holds({p:?})"),
            Rvalue::SpanOk(a, b, p) => write!(f, "SpanOk({a:?}, {b:?}, {p:?})"),
            Rvalue::Unsize(a, t) => write!(f, "Unsize({a:?}, {t:?})"),
            Rvalue::Widen(a, t) => write!(f, "Widen({a:?}, {t:?})"),
            Rvalue::Unary(UnOp::Neg, a) => write!(f, "Neg({a:?})"),
            Rvalue::Unary(UnOp::Not, a) => write!(f, "Not({a:?})"),
            Rvalue::Binary(op, a, b) => write!(f, "{op:?}({a:?}, {b:?})"),
            Rvalue::Overflows(op, a, b) => write!(f, "{op:?}Overflows({a:?}, {b:?})"),
            Rvalue::NegOverflows(a) => write!(f, "NegOverflows({a:?})"),
            Rvalue::Aggregate(kind, ops) => {
                let ops: Vec<String> = ops.iter().map(|o| format!("{o:?}")).collect();
                match kind {
                    AggregateKind::Tuple if ops.len() == 1 => write!(f, "({},)", ops[0]),
                    AggregateKind::Tuple => write!(f, "({})", ops.join(", ")),
                    AggregateKind::Array => write!(f, "[{}]", ops.join(", ")),
                    AggregateKind::Adt { path, .. } => write!(f, "{path}({})", ops.join(", ")),
                    AggregateKind::Closure(_) => write!(f, "{{closure}}({})", ops.join(", ")),
                }
            }
            Rvalue::Discriminant(p) => write!(f, "discriminant({p:?})"),
            Rvalue::ErrorIs(p, a) => write!(f, "error_is({p:?}, #{a})"),
            Rvalue::Ref(true, p) => write!(f, "&mut {p:?}"),
            Rvalue::Ref(false, p) => write!(f, "&{p:?}"),
            Rvalue::Repeat(a, n) => write!(f, "[{a:?}; {n:?}]"),
            Rvalue::ConstArg(n) => write!(f, "length({n:?})"),
            Rvalue::InBounds(i, p) => write!(f, "in_bounds({i:?}, {p:?})"),
            Rvalue::StaticRef(c) => write!(f, "&static#{}", c.func()),
            Rvalue::StaticBlock(item) => write!(f, "&static{item:?}"),
            Rvalue::FnPtr(n) => write!(f, "fn_ptr#{n}"),
        }
    }
}

impl BinOp {
    /// The operator's symbol.
    pub fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
        }
    }
}

impl fmt::Display for Statement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Statement::Assign(l, r) => write!(f, "{l:?} = {r};"),
            Statement::Assert {
                cond,
                expected,
                trap,
                range,
                parts,
            } => {
                let not = if *expected { "" } else { "!" };
                let shown: Vec<String> = parts
                    .iter()
                    .map(|p| format!("{:?} if {:?}", p.value, p.evaluated))
                    .collect();
                let shown = if shown.is_empty() {
                    String::new()
                } else {
                    format!(" showing [{}]", shown.join(", "))
                };
                write!(f, "assert({not}{cond:?}, {trap}) @ {range:?}{shown};")
            }
            Statement::Assume { cond, ty, range } => {
                write!(f, "assume({cond:?}, of {ty:?}) @ {range:?};")
            }
            Statement::Read(p) => write!(f, "read({p:?});"),
            Statement::Destructure(p) => write!(f, "destructure({p:?});"),
            Statement::StorageDead(l) => write!(f, "StorageDead({l:?});"),
            Statement::Suppressed(o) => write!(f, "Suppressed({o:?});"),
            Statement::Trace { step, note, .. } => write!(
                f,
                "Trace({step:?}{});",
                note.as_ref()
                    .map(|n| format!(", {n:?}"))
                    .unwrap_or_default()
            ),
            Statement::Observe { range, value } => {
                write!(f, "observe({value:?}) @ {range:?};")
            }
            Statement::AllocTaint {
                place,
                from,
                borrow,
            } => write!(f, "alloc_taint({place:?}, {from:?}, {borrow:?});"),
        }
    }
}

impl fmt::Display for Terminator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Terminator::Resume => write!(f, "resume;"),
            Terminator::Escape { slot, value } => {
                write!(f, "escape({slot:?} = {value:?});")
            }
            Terminator::Goto(t) => write!(f, "goto -> {t:?};"),
            Terminator::SwitchBool { cond, then, else_ } => {
                write!(f, "switch({cond:?}) -> [true: {then:?}, false: {else_:?}];")
            }
            Terminator::Call {
                callee,
                name,
                args,
                dest,
                target,
                on_error,
                range,
            } => {
                let args: Vec<String> = args.iter().map(|a| format!("{a:?}")).collect();
                let targs = callee.args();
                let targs = if targs.is_empty() {
                    String::new()
                } else {
                    let ts: Vec<String> = targs.iter().map(|t| format!("{t:?}")).collect();
                    format!("::<{}>", ts.join(", "))
                };
                let error = match on_error {
                    Some((p, b)) => format!(", error {p:?} -> {b:?}"),
                    None => String::new(),
                };
                write!(
                    f,
                    "{dest:?} = {name}{targs}({}) -> {target:?}{error} @ {range:?};",
                    args.join(", ")
                )
            }
            Terminator::Fail(e) => write!(f, "fail({e:?});"),
            Terminator::Trap(class, reason) => {
                write!(f, "trap({class}, {reason:?});")
            }
            Terminator::Drop {
                place,
                target,
                glue_only,
            } => {
                let what = if *glue_only { "drop_fields" } else { "drop" };
                write!(f, "{what}({place:?}) -> {target:?};")
            }
            Terminator::Select {
                arms,
                chosen,
                target,
                range,
            } => {
                let arms: Vec<String> = arms
                    .iter()
                    .map(|a| {
                        let send = match &a.send {
                            Some(p) => format!(", send {p:?}"),
                            None => String::new(),
                        };
                        format!(
                            "{:?}({:?}{send}) -> {:?}, error {:?} if {:?}",
                            a.op, a.handle, a.result, a.error, a.failed
                        )
                    })
                    .collect();
                write!(
                    f,
                    "{chosen:?} = select [{}] -> {target:?} @ {range:?};",
                    arms.join("; ")
                )
            }
            Terminator::Return => write!(f, "return;"),
            Terminator::Unreachable => write!(f, "unreachable;"),
        }
    }
}

impl Body {
    /// The first block that does something of the cleanup chain from `block`: past the blocks
    /// that only go on to the next (the cleanup of a scope node that holds nothing to undo).
    fn first_cleanup(&self, mut block: BlockId) -> BlockId {
        for _ in 0..self.blocks.len() {
            match self.blocks.get(block.index()) {
                Some(b) if b.cleanup && b.statements.is_empty() => match b.terminator {
                    Terminator::Goto(next) => block = next,
                    _ => break,
                },
                _ => break,
            }
        }
        block
    }

    /// Where unwinding from scope node `node` begins: the first block of its cleanup that does
    /// something, if the cleanup table has the node.
    fn unwinds_to(&self, node: u32) -> Option<BlockId> {
        let c = self.cleanups.get(node as usize)?;
        Some(self.first_cleanup(*c))
    }
}

/// ```text
/// fn add(_1: int, _2: int) -> int {
///     let _3: bool;
///
///     bb0: {
///         _3 = AddOverflows(_1, _2);
///         assert(!_3, overflow) @ 30..35;
///         _0 = Add(_1, _2);
///         return;
///     }
///
///     bb1 (cleanup): {
///         resume;
///     }
/// }
/// ```
///
/// A body that can fail says with what after its result (`-> int fails Missing {`). Cleanup
/// blocks, which only unwinding reaches, are marked, and so are the locals only they
/// use, and the drop flags. Where unwinding from a statement begins is said by a `// unwind -> bb7` line before the
/// first statement it holds for, down to the next such line or the end of the block; a block
/// with none before a statement unwinds from there to the body's last cleanup block (node 0's,
/// which resumes in the caller). The target named is the first block of the chain that does
/// something: a cleanup block that only goes on to the next is shown on one line.
impl Body {
    /// The body's lexical scopes as text, for tests and for reading: each scope with the
    /// source it covers, the locals declared in it (with the name and the source of each that
    /// has one), and the scopes in it.
    ///
    /// ```text
    /// scope 0 @ 30..58 {
    ///     _1: n @ 5..6
    ///     scope 1 @ 30..58 {
    ///         _2: x @ 36..37
    ///     }
    /// }
    /// ```
    #[must_use]
    pub fn scope_tree(&self) -> String {
        let mut out = String::new();
        if !self.scopes.is_empty() {
            self.scope_text(ScopeId::BODY, 0, &mut out);
        }
        out
    }

    fn scope_text(&self, scope: ScopeId, depth: usize, out: &mut String) {
        use std::fmt::Write;
        let pad = "    ".repeat(depth);
        let span = self.scopes[scope.index()].span;
        let _ = writeln!(out, "{pad}scope {} @ {span:?} {{", scope.0);
        for (i, l) in self.locals.iter().enumerate().skip(1) {
            if l.scope != scope {
                continue;
            }
            let name = l.name.as_ref().map_or(String::new(), |n| format!(": {n}"));
            let at = if l.span.is_empty() {
                String::new()
            } else {
                format!(" @ {:?}", l.span)
            };
            let _ = writeln!(out, "{pad}    _{i}{name}{at}");
        }
        for (i, s) in self.scopes.iter().enumerate() {
            if s.parent == Some(scope) {
                self.scope_text(ScopeId(i as u32), depth + 1, out);
            }
        }
        let _ = writeln!(out, "{pad}}}");
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let args: Vec<String> = (self.locals.iter().enumerate().skip(1).take(self.arg_count))
            .map(|(i, l)| format!("_{i}: {:?}", l.ty))
            .collect();
        write!(f, "fn {}({}) -> ", self.name, args.join(", "))?;
        match self.locals.first() {
            Some(ret) => write!(f, "{:?}", ret.ty)?,
            None => write!(f, "?")?,
        }
        if self.fails != moddil_sema::Ty::Never {
            write!(f, " fails {:?}", self.fails)?;
        }
        writeln!(f, " {{")?;
        for (i, local) in self.locals.iter().enumerate().skip(1).take(self.arg_count) {
            if let Some(n) = &local.name {
                writeln!(f, "    // _{i}: {n}")?;
            }
        }
        for (i, local) in self.locals.iter().enumerate().skip(self.arg_count + 1) {
            let flag = (self.flags.iter()).find(|(l, _)| l.index() == i);
            let note = match (self.cleanup_locals.contains(&i), &local.name) {
                (false, None) if flag.is_some() => {
                    format!(" // drop flag of {:?}", flag.expect("one").1)
                }
                (false, None) => String::new(),
                (false, Some(n)) => format!(" // {n}"),
                (true, None) => " // in cleanup".to_string(),
                (true, Some(n)) => format!(" // in cleanup: {n}"),
            };
            writeln!(f, "    let _{i}: {:?};{note}", local.ty)?;
        }
        // Unwinding from a point with nothing to undo.
        let outer = self.unwinds_to(0);
        let mut forwards = false;
        let inlined = self.inlined_at();
        for (i, block) in self.blocks.iter().enumerate() {
            let mark = match inlined[i].map(|k| &self.inlined[k as usize]) {
                _ if block.cleanup => " (cleanup)".to_string(),
                Some(call) if call.entry() == i => format!(" (the call of {})", call.name),
                Some(call) if call.exit() == i => format!(" (the return of {})", call.name),
                Some(call) => format!(" (in {})", call.name),
                None => String::new(),
            };
            // A cleanup block that only goes on to the next: on one line, in a run of them.
            let forward = block.cleanup
                && block.statements.is_empty()
                && matches!(block.terminator, Terminator::Goto(_));
            if !(forward && forwards) {
                writeln!(f)?;
            }
            forwards = forward;
            if forward {
                writeln!(f, "    bb{i}{mark}: {{ {} }}", block.terminator)?;
                continue;
            }
            writeln!(f, "    bb{i}{mark}: {{")?;
            let mut unwinds = outer;
            let mut unwind = |f: &mut fmt::Formatter<'_>, node: Option<&u32>| {
                let to = node.and_then(|n| self.unwinds_to(*n));
                if to != unwinds && to.is_some() {
                    unwinds = to;
                    if let Some(to) = to {
                        writeln!(f, "        // unwind -> {to:?}")?;
                    }
                }
                Ok(())
            };
            for (k, s) in block.statements.iter().enumerate() {
                unwind(f, block.nodes.get(k))?;
                writeln!(f, "        {s}")?;
            }
            unwind(f, Some(&block.terminator_node))?;
            writeln!(f, "        {}", block.terminator)?;
            writeln!(f, "    }}")?;
        }
        writeln!(f, "}}")
    }
}
