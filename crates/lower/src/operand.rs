//! Operands: their types and values, constants, and `const` items' values.

use moddil_cast::{Fit, Low};
use moddil_layout::{Scalar, scalar_of, statics, wide};
use moddil_mir::CompileError;
use moddil_mir::{Const, Operand};
use moddil_rt::RtFn;
use moddil_sema::{Callee, FnId, Num, Ty};
use moddil_syntax::TextRange;

use crate::{Calls, Cmp, Emit, PlaceRef, Places, Run, Threads, Val, odd_width, signed};

/// Operands' types and values.
pub trait Operands<'a, 'db: 'a>: Emit<'a, 'db> {
    /// The type of `o` as arithmetic and comparisons see it: a refined type as its base, so a
    /// refined integer compares as signed (`refine.1`).
    fn number_ty(&mut self, o: &Operand) -> Result<Ty, CompileError> {
        let mut t = self.operand_ty(o)?;
        while matches!(t, Ty::Refined(..)) {
            t = self.items().base(&t);
        }
        Ok(t)
    }

    /// The type of `o`.
    fn operand_ty(&mut self, o: &Operand) -> Result<Ty, CompileError> {
        Ok(match o {
            Operand::Copy(p) | Operand::Move(p) => self.place(p)?.ty,
            Operand::Const(Const::Int(_)) => Ty::Int,
            Operand::Const(Const::Num(n, _)) => Ty::Num(*n),
            Operand::Const(Const::Bool(_) | Const::Target(_)) => Ty::Bool,
            Operand::Const(Const::Unit) => Ty::Unit,
            Operand::Const(Const::Char(_)) => Ty::Char,
            Operand::Const(Const::Str(_)) => Ty::reference(false, Ty::Str),
        })
    }

    /// The value of `o`.
    fn operand(&mut self, o: &Operand) -> Result<Val<Self>, CompileError> {
        Ok(match o {
            Operand::Copy(p) | Operand::Move(p) => {
                let r = self.place(p)?;
                self.read(&r)?
            }
            Operand::Const(c) => match *c {
                Const::Int(v) => Val::Scalar(self.int(v)),
                Const::Bool(v) => Val::Scalar(self.byte(u8::from(v))),
                Const::Char(c) => Val::Scalar(self.int32(u32::from(c))),
                Const::Unit => Val::Unit,
                Const::Num(n, bits) => Val::Scalar(self.num_const(n, bits)?),
                Const::Str(i) => {
                    let body = self.cx().body;
                    Val::Mem(self.text_const(&body.strs[i as usize])?)
                }
                // An `if const` on the target `mir_for` left (none does): decided here too.
                Const::Target(i) => {
                    let holds = self.cx().body.targets[i as usize].eval(&self.spec().target);
                    Val::Scalar(self.byte(u8::from(holds)))
                }
            },
        })
    }

    /// The constant of type `n` of these bits.
    fn num_const(&mut self, n: Num, bits: u128) -> Result<Self::V, CompileError> {
        let ty = Ty::Num(n);
        let s = scalar_of(&ty, self.layouts().word())?.ok_or("a number without bytes")?;
        // A `usize` or `isize` computed when compiling, which this target's word does not
        // hold (a literal is written in 32 bits, `num.lit.2`).
        if n.is_pointer_sized() && s.bits() < 64 {
            let v = bits.low::<u64>();
            let fits = if n.is_signed() {
                i32::try_from(v.cast_signed()).is_ok()
            } else {
                u32::try_from(v).is_ok()
            };
            if !fits {
                return Err(CompileError::limit(format!(
                    "a `{}` constant, {v}, past 32 bits",
                    n.name()
                )));
            }
        }
        let v = self.bits(s, bits);
        Ok(self.canonical(&ty, v))
    }

    /// A `&str` of `text`, in a new slot.
    fn text_const(&mut self, text: &str) -> Result<Self::V, CompileError> {
        let p = self.text_data(text)?;
        let n = self.int(text.len().fit::<i64>());
        Ok(self.wide(p, n))
    }

    /// `v`, of type `ty`, as its storage holds it: for an integer of an odd width
    /// (`num.types.3`), its bits past the width are copies of its sign (zero if unsigned),
    /// whatever they were; other types' values as they are.
    fn canonical(&mut self, ty: &Ty, v: Self::V) -> Self::V {
        match odd_width(ty) {
            Some(w) => self.narrowed(v, w, signed(ty)),
            None => v,
        }
    }

    /// The scalar `o` is.
    fn value(&mut self, o: &Operand) -> Result<Self::V, CompileError> {
        match self.operand(o)? {
            Val::Scalar(v) => Ok(v),
            _ => Err(CompileError::unsupported(
                "an operator on a value that is not a scalar",
            )),
        }
    }

    /// The address and the length (an `int`) of the text `o`, a borrow of it (or a borrow of
    /// such a borrow).
    fn text(&mut self, o: &Operand) -> Result<(Self::V, Self::V), CompileError> {
        let ty = self.operand_ty(o)?;
        let w = match (self.operand(o)?, &ty) {
            (Val::Mem(w), _) => w,
            // `&&str`: the borrow it points to.
            (Val::Scalar(p), Ty::Ref(_, inner)) if matches!(**inner, Ty::Ref(..)) => self.as_ptr(p),
            _ => return Err(CompileError::unsupported(format!("text from a `{ty}`"))),
        };
        let at = self.wide_at(wide::META);
        Ok((self.load_word(w, 0), self.load_len(w, at)))
    }

    /// The const item a call of `callee` reads, and its instance's type arguments: a trait's
    /// const found for the type it is called for.
    fn const_of(&self, callee: &Callee) -> Result<(FnId, Vec<Ty>), CompileError> {
        let found = self.mono().constant(callee, &[]);
        found.ok_or_else(|| CompileError::unsupported("a trait's const for a type without it"))
    }

    /// The address of `const` item `f`'s value for `targs`, computed the first time it is
    /// asked for.
    fn static_ref(&mut self, f: FnId, targs: &[Ty]) -> Result<Self::V, CompileError> {
        // Computed when compiling, and written as data (`comptime.static.1`): a generic one
        // for each instance.
        let ret = &self.items().fns[f].ret;
        let ty = self.mono().concrete(ret, targs);
        if let Some(at) = self.frozen_static(f, targs, &ty)? {
            return Ok(at);
        }
        let func = self.declare_fn(f, targs)?;
        let ret = Self::result(&func).clone();
        let base = self.static_slot(f, targs, &ret)?;
        let value = self.offset(base, statics::VALUE);
        // Its first byte: 0 before the value is computed, 1 while a task computes it, 2 once
        // it is; the runtime gives the computing to one task, and the others wait for it.
        let state = match self.threads() {
            Threads::Many => self.atomic_load(&Ty::Bool, Scalar::I8, base),
            Threads::One => self.load(Scalar::I8, base, 0),
        };
        let done = self.cmp_int(Cmp::Eq, state, 2);
        let (claim, compute, join) = (self.new_block(), self.new_block(), self.new_block());
        self.branch(done, join, claim);
        self.begin(claim);
        let mine = self.rt_call(RtFn::StaticBegin, &[base]).expect("whether");
        let mine = self.truth(mine);
        self.branch(mine, compute, join);
        self.begin(compute);
        let at = PlaceRef::at(value, ret);
        let span: TextRange = self.cx().span;
        self.emit_call(Run::Direct(func), Vec::new(), Some(&at), span)?;
        self.rt_call(RtFn::StaticEnd, &[base]);
        self.jump(join);
        self.begin(join);
        Ok(value)
    }
}

impl<'a, 'db: 'a, E: Emit<'a, 'db>> Operands<'a, 'db> for E {}
