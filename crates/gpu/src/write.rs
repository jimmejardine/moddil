//! Writing a naga function: its expressions, each emitted where it is made, and its statements.

use moddil_cast::Fit;
use naga::{
    BinaryOperator, Binding, Block, Expression, Function, FunctionArgument, FunctionResult,
    GlobalVariable, Handle, Literal, LocalVariable, ScalarKind, Statement as S, Type,
};

use crate::U;

/// A function being written: what it is, and the statements written so far of the sequence
/// being written (the function's body, or a block inside it).
pub(crate) struct Writer {
    f: Function,
    out: Vec<S>,
}

impl Writer {
    pub(crate) fn new(name: String) -> Self {
        Writer {
            f: Function {
                name: Some(name),
                ..Function::default()
            },
            out: Vec::new(),
        }
    }

    /// One more argument: which it is.
    pub(crate) fn argument(
        &mut self,
        name: String,
        ty: Handle<Type>,
        binding: Option<Binding>,
    ) -> u32 {
        self.f.arguments.push(FunctionArgument {
            name: Some(name),
            ty,
            binding,
        });
        self.f.arguments.len().fit::<u32>() - 1
    }

    pub(crate) fn result(&mut self, ty: Handle<Type>) {
        self.f.result = Some(FunctionResult { ty, binding: None });
    }

    pub(crate) fn local(&mut self, name: String, ty: Handle<Type>) -> Handle<LocalVariable> {
        self.f.local_variables.append(
            LocalVariable {
                name: Some(name),
                ty,
                init: None,
            },
            U,
        )
    }

    /// The function, its body the statements written and then `rest`.
    pub(crate) fn finish(mut self, rest: Vec<S>) -> Function {
        self.out.extend(rest);
        self.f.body = Block::from_vec(self.out);
        self.f
    }

    /// An expression that needs no emitting (a literal, a variable).
    pub(crate) fn add(&mut self, e: Expression) -> Handle<Expression> {
        self.f.expressions.append(e, U)
    }

    pub(crate) fn lit(&mut self, l: Literal) -> Handle<Expression> {
        self.add(Expression::Literal(l))
    }

    /// An expression, emitted in the statements being written.
    pub(crate) fn emit(&mut self, e: Expression) -> Handle<Expression> {
        let h = self.f.expressions.append(e, U);
        self.out.push(S::Emit(naga::Range::new_from_bounds(h, h)));
        h
    }

    pub(crate) fn push(&mut self, s: S) {
        self.out.push(s);
    }

    /// The statements written so far, leaving none: what is written next is a sequence of its
    /// own (a block's), until [`Writer::resume`].
    pub(crate) fn take(&mut self) -> Vec<S> {
        std::mem::take(&mut self.out)
    }

    /// Goes on with the statements `outer`, giving those written since they were taken.
    pub(crate) fn resume(&mut self, outer: Vec<S>) -> Vec<S> {
        std::mem::replace(&mut self.out, outer)
    }

    /// `left op right`.
    pub(crate) fn bin(
        &mut self,
        op: BinaryOperator,
        left: Handle<Expression>,
        right: Handle<Expression>,
    ) -> Handle<Expression> {
        self.emit(Expression::Binary { op, left, right })
    }

    /// What `pointer` points to.
    pub(crate) fn load(&mut self, pointer: Handle<Expression>) -> Handle<Expression> {
        self.emit(Expression::Load { pointer })
    }

    /// Member `index` of `base`: of a value, or a pointer to it from a pointer.
    pub(crate) fn member(&mut self, base: Handle<Expression>, index: u32) -> Handle<Expression> {
        self.emit(Expression::AccessIndex { base, index })
    }

    /// `expr`'s bits read as a value of `kind`.
    pub(crate) fn bits_as(
        &mut self,
        expr: Handle<Expression>,
        kind: ScalarKind,
    ) -> Handle<Expression> {
        self.emit(Expression::As {
            expr,
            kind,
            convert: None,
        })
    }

    /// `expr`'s value as a 32-bit number of `kind`.
    pub(crate) fn value_as(
        &mut self,
        expr: Handle<Expression>,
        kind: ScalarKind,
    ) -> Handle<Expression> {
        self.emit(Expression::As {
            expr,
            kind,
            convert: Some(4),
        })
    }

    pub(crate) fn store(&mut self, pointer: Handle<Expression>, value: Handle<Expression>) {
        self.push(S::Store { pointer, value });
    }

    /// `if condition { accept }`.
    pub(crate) fn when(&mut self, condition: Handle<Expression>, accept: Vec<S>) {
        self.push(S::If {
            condition,
            accept: Block::from_vec(accept),
            reject: Block::new(),
        });
    }

    /// A pointer to global `g`.
    pub(crate) fn global(&mut self, g: Handle<GlobalVariable>) -> Handle<Expression> {
        self.add(Expression::GlobalVariable(g))
    }

    /// The value of global `g`.
    pub(crate) fn global_value(&mut self, g: Handle<GlobalVariable>) -> Handle<Expression> {
        let p = self.global(g);
        self.load(p)
    }

    /// Word `i` of buffer `g`.
    pub(crate) fn word(&mut self, g: Handle<GlobalVariable>, i: u32) -> Handle<Expression> {
        let base = self.global(g);
        let p = self.member(base, i);
        self.load(p)
    }

    /// The words `lo` and `hi` as an `int` (`WideInt` type `wide`).
    pub(crate) fn wide(
        &mut self,
        wide: Handle<Type>,
        lo: Handle<Expression>,
        hi: Handle<Expression>,
    ) -> Handle<Expression> {
        self.emit(Expression::Compose {
            ty: wide,
            components: vec![lo, hi],
        })
    }

    /// The `i32` `x` as an `int` (`WideInt` type `wide`): its low word, and its sign.
    pub(crate) fn wide_of_i32(
        &mut self,
        wide: Handle<Type>,
        x: Handle<Expression>,
    ) -> Handle<Expression> {
        let lo = self.bits_as(x, ScalarKind::Uint);
        let zero = self.lit(Literal::I32(0));
        let neg = self.bin(BinaryOperator::Less, x, zero);
        let all = self.lit(Literal::U32(u32::MAX));
        let none = self.lit(Literal::U32(0));
        let hi = self.emit(Expression::Select {
            condition: neg,
            accept: all,
            reject: none,
        });
        self.wide(wide, lo, hi)
    }

    /// The `int` `w`'s low 32 bits, as an `i32`: an index, a position.
    pub(crate) fn wide_i32(&mut self, w: Handle<Expression>) -> Handle<Expression> {
        let lo = self.member(w, 0);
        self.bits_as(lo, ScalarKind::Sint)
    }
}
