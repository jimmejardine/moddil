//! Operands: their types and values, constants, and `const` items' values.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::{DataDescription, Module};
use moddil_mir::{Const, Operand};
use moddil_rt::RtFn;
use moddil_sema::{Callee, Num, Ty};

use super::call::Run;
use super::{Lower, PlaceRef, Val};
use crate::lower::Threads;
use crate::lower::abi::{clif_type, odd_width, signed};

impl<M: Module> Lower<'_, '_, '_, M> {
    // ----- operands --------------------------------------------------------------------------

    /// The type of `o` as arithmetic and comparisons see it: a refined type as its base, so a
    /// refined integer compares as signed (`refine.1`).
    pub(super) fn number_ty(&mut self, o: &Operand) -> Result<Ty, String> {
        Ok(match self.operand_ty(o)? {
            t @ Ty::Refined(..) => self.c.items.base(&t),
            t => t,
        })
    }

    pub(super) fn operand_ty(&mut self, o: &Operand) -> Result<Ty, String> {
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

    pub(super) fn operand(&mut self, o: &Operand) -> Result<Val, String> {
        Ok(match o {
            Operand::Copy(p) | Operand::Move(p) => {
                let r = self.place(p)?;
                let v = self.read(&r)?;
                if let Operand::Move(p) = o {
                    self.set_flag(p, false);
                }
                v
            }
            Operand::Const(c) => match *c {
                Const::Int(v) => Val::Scalar(self.b.ins().iconst(types::I64, v)),
                Const::Bool(v) => Val::Scalar(self.b.ins().iconst(types::I8, i64::from(v))),
                Const::Char(c) => {
                    Val::Scalar(self.b.ins().iconst(types::I32, i64::from(u32::from(c))))
                }
                Const::Unit => Val::Unit,
                Const::Num(n, bits) => Val::Scalar(self.num_const(n, bits)?),
                Const::Str(i) => {
                    let text = self.body.strs[i as usize].clone();
                    let data = self.c.text_data(&text)?;
                    let gv = self.c.module.declare_data_in_func(data, self.b.func);
                    let ptr = self.ptr();
                    let p = self.b.ins().symbol_value(ptr, gv);
                    let n = self.b.ins().iconst(types::I64, text.len() as i64);
                    Val::Mem(self.wide(p, n))
                }
                // An `if const` on the target `mir_for` left (none does): decided here too.
                Const::Target(i) => {
                    let holds = self.body.targets[i as usize].eval(&self.c.target);
                    Val::Scalar(self.b.ins().iconst(types::I8, i64::from(holds)))
                }
            },
        })
    }

    fn num_const(&mut self, n: Num, bits: u128) -> Result<ir::Value, String> {
        let t = clif_type(&Ty::Num(n), self.ptr())?.expect("a number type");
        // A `usize` or `isize` computed when compiling, which this target's word does not
        // hold (a literal is written in 32 bits, `num.lit.2`).
        if n.is_pointer_sized() && t.bits() < 64 {
            let v = bits as u64;
            let fits = if n.is_signed() {
                i32::try_from(v as i64).is_ok()
            } else {
                u32::try_from(v).is_ok()
            };
            if !fits {
                return Err(format!("a `{}` constant, {v}, past 32 bits", n.name()));
            }
        }
        let v = self.bits_const(t, bits);
        Ok(self.canonical(&Ty::Num(n), v))
    }

    /// `v`, of type `ty`, as its storage holds it: for an integer of an odd width
    /// (`num.types.3`), its bits past the width are copies of its sign (zero if unsigned),
    /// whatever they were; other types' values as they are.
    pub(super) fn canonical(&mut self, ty: &Ty, v: ir::Value) -> ir::Value {
        let Some(w) = odd_width(ty) else {
            return v;
        };
        let t = self.b.func.dfg.value_type(v);
        let k = i64::from(t.bits() - w);
        let up = self.b.ins().ishl_imm_u(v, k);
        if signed(ty) {
            self.b.ins().sshr_imm_u(up, k)
        } else {
            self.b.ins().ushr_imm_u(up, k)
        }
    }

    pub(super) fn bits_const(&mut self, t: ir::Type, bits: u128) -> ir::Value {
        match t {
            types::F32 => self
                .b
                .ins()
                .f32const(ir::immediates::Ieee32::with_bits(bits as u32)),
            types::F64 => self
                .b
                .ins()
                .f64const(ir::immediates::Ieee64::with_bits(bits as u64)),
            types::I128 => {
                let lo = self.b.ins().iconst(types::I64, bits as u64 as i64);
                let hi = self.b.ins().iconst(types::I64, (bits >> 64) as u64 as i64);
                self.b.ins().iconcat(lo, hi)
            }
            t => self.b.ins().iconst(t, bits as u64 as i64),
        }
    }

    pub(super) fn value(&mut self, o: &Operand) -> Result<ir::Value, String> {
        match self.operand(o)? {
            Val::Scalar(v) => Ok(v),
            _ => Err("an operator on a value that is not a scalar".to_string()),
        }
    }

    /// The address of `const` item `f`'s value, computed the first time it is asked for.
    /// The const item a call of `callee` reads, and its instance's type arguments: a trait's
    /// const found for the type it is called for.
    pub(super) fn const_of(&self, callee: &Callee) -> Result<(u32, Vec<Ty>), String> {
        let args: Vec<Ty> = callee
            .args()
            .iter()
            .map(|t| self.c.concrete(t, self.targs))
            .collect();
        match callee {
            Callee::Fn { func, .. } => Ok((*func, args)),
            Callee::Trait { func, .. } => self
                .c
                .items
                .impl_call(*func, &args[0], &args)
                .ok_or_else(|| "a trait's const for a type without it".to_string()),
        }
    }

    pub(super) fn static_ref(&mut self, f: u32, targs: &[Ty]) -> Result<ir::Value, String> {
        // Computed when compiling, and written as data (`comptime.static.1`): a generic one
        // for each instance.
        let ty = self
            .c
            .concrete(&self.c.items.fns[f as usize].ret.clone(), targs);
        if let Some(data) = self.c.frozen_static(f, targs, &ty)? {
            let gv = self.c.module.declare_data_in_func(data, self.b.func);
            let ptr = self.ptr();
            return Ok(self.b.ins().symbol_value(ptr, gv));
        }
        let (id, _, ret) = self.c.declare_fn(f, targs)?;
        let l = self.layout(&ret)?;
        let key = (f, targs.to_vec());
        let data = match self.c.statics.get(&key) {
            Some(d) => *d,
            None => {
                let d = self
                    .c
                    .module
                    .declare_anonymous_data(true, false)
                    .map_err(|e| e.to_string())?;
                let mut desc = DataDescription::new();
                desc.define_zeroinit((16 + l.size) as usize);
                desc.set_align(16);
                self.c
                    .module
                    .define_data(d, &desc)
                    .map_err(|e| e.to_string())?;
                self.c.statics.insert(key, d);
                d
            }
        };
        let gv = self.c.module.declare_data_in_func(data, self.b.func);
        let ptr = self.ptr();
        let base = self.b.ins().symbol_value(ptr, gv);
        let value = self.offset(base, 16);
        // Its first byte: 0 before the value is computed, 1 while a task computes it, 2 once
        // it is; the runtime gives the computing to one task, and the others wait for it.
        let flags = ir::MemFlagsData::trusted();
        let state = match self.c.threads {
            Threads::Many => self.b.ins().atomic_load(types::I8, flags, base),
            Threads::One => self.b.ins().load(types::I8, flags, base, 0),
        };
        let done = self.b.ins().icmp_imm_s(IntCC::Equal, state, 2);
        let claim = self.b.create_block();
        let compute = self.b.create_block();
        let join = self.b.create_block();
        self.b.ins().brif(done, join, &[], claim, &[]);
        self.b.switch_to_block(claim);
        let begin = self
            .c
            .module
            .declare_func_in_func(self.c.rt.func(RtFn::StaticBegin), self.b.func);
        let call = self.b.ins().call(begin, &[base]);
        let mine = self.b.inst_results(call)[0];
        self.b.ins().brif(mine, compute, &[], join, &[]);
        self.b.switch_to_block(compute);
        let at = PlaceRef::at(value, ret.clone());
        let span = self.span;
        self.emit_call(Run::Direct(id, ret), Vec::new(), Some(&at), span)?;
        let end = self
            .c
            .module
            .declare_func_in_func(self.c.rt.func(RtFn::StaticEnd), self.b.func);
        self.b.ins().call(end, &[base]);
        self.b.ins().jump(join, &[]);
        self.b.seal_block(claim);
        self.b.seal_block(compute);
        self.b.switch_to_block(join);
        Ok(value)
    }
}
