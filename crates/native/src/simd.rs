//! `Simd<T, N>` and `Mask<N>` (`simd.*`), lowered lane by lane: each lane's scalar operation,
//! with its scalar checks (an integer lane traps as its scalar would), and reductions in the
//! fixed tree order. The value stays in memory, its lanes at `i · size(T)`.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, types};
use cranelift_module::Module;
use moddil_mir::{BinOp, Operand, TrapClass};
use moddil_sema::{Num, Ty};
use moddil_syntax::TextRange;

use super::{Lower, PlaceRef, Val, clif_type, is_float, signed};

/// A `Simd`'s lane type and lane count, from the call's type arguments.
fn lane_type(targs: &[Ty]) -> Result<(Ty, usize), String> {
    let n = targs
        .iter()
        .find_map(|t| match t {
            Ty::Len(n) => Some(*n as usize),
            _ => None,
        })
        .ok_or("a `Simd` without its lane count")?;
    let t = targs
        .iter()
        .find(|t| !matches!(t, Ty::Len(_)))
        .cloned()
        .unwrap_or(Ty::Bool);
    Ok((t, n))
}

impl<M: Module> Lower<'_, '_, '_, M> {
    /// The address of a `Simd` or `Mask` operand: its value's, or what a borrow of one points
    /// to.
    fn simd_addr(&mut self, o: &Operand) -> Result<ir::Value, String> {
        match self.operand(o)? {
            Val::Mem(a) => Ok(a),
            Val::Scalar(p) => Ok(p),
            Val::Unit => Err("a `Simd` with no lanes".to_string()),
        }
    }

    fn load_lane(&mut self, ty: ir::Type, base: ir::Value, at: i32) -> ir::Value {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().load(ty, flags, base, at)
    }

    fn store_lane(&mut self, v: ir::Value, base: ir::Value, at: i32) {
        let flags = ir::MemFlagsData::trusted();
        self.b.ins().store(flags, v, base, at);
    }

    /// Lane `x op y` of type `t`, with the scalar's checks unless `wrapping`.
    fn lane_op(
        &mut self,
        op: BinOp,
        t: &Ty,
        x: ir::Value,
        y: ir::Value,
        wrapping: bool,
        range: TextRange,
    ) -> Result<ir::Value, String> {
        if !is_float(t) {
            if matches!(op, BinOp::Div | BinOp::Rem) {
                let ok = self.b.ins().icmp_imm_s(IntCC::NotEqual, y, 0);
                self.check(ok, TrapClass::DivisionByZero, range)?;
            }
            if !wrapping
                && matches!(
                    op,
                    BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem
                )
            {
                let over =
                    self.overflows(if op == BinOp::Rem { BinOp::Div } else { op }, t, x, y)?;
                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, over, 0);
                self.check(ok, TrapClass::Overflow, range)?;
            }
        }
        self.binary(op, t, x, y)
    }

    /// The scalar float function `name` of a float lane.
    fn float_lane(
        &mut self,
        n: Num,
        name: &str,
        x: ir::Value,
        y: ir::Value,
    ) -> Result<ir::Value, String> {
        let Some(k) = moddil_rt::FLOAT_FNS.iter().position(|f| *f == name) else {
            return Err(format!("the float function `{name}`"));
        };
        let k = self.b.ins().iconst(types::I32, k as i64);
        let rt = if n == Num::F32 {
            self.c.rt.float_fn_f32
        } else {
            self.c.rt.float_fn
        };
        Ok(self.rt_call(rt, &[k, x, y]))
    }

    /// Lane `x`'s `min` or `max` with `y`: a float's by its scalar function, an integer's by
    /// comparing.
    fn lane_minmax(
        &mut self,
        t: &Ty,
        min: bool,
        x: ir::Value,
        y: ir::Value,
    ) -> Result<ir::Value, String> {
        if let Ty::Num(n) = t
            && n.is_float()
        {
            return self.float_lane(*n, if min { "min" } else { "max" }, x, y);
        }
        let less = self.binary(BinOp::Lt, t, x, y)?;
        Ok(if min {
            self.b.ins().select(less, x, y)
        } else {
            self.b.ins().select(less, y, x)
        })
    }

    /// `Simd`'s and `Mask`'s built-in functions.
    pub(super) fn simd(
        &mut self,
        name: &str,
        targs: &[Ty],
        args: &[Operand],
        d: &PlaceRef,
        range: TextRange,
    ) -> Result<(), String> {
        let (t, n) = lane_type(targs)?;
        let lt = clif_type(&t)?.ok_or("a lane without a value")?;
        let size = lt.bytes() as i32;
        let at = |i: usize| i as i32 * size;
        let lanes = |this: &mut Self, base: ir::Value| -> Vec<ir::Value> {
            (0..n).map(|i| this.load_lane(lt, base, at(i))).collect()
        };
        match name {
            "mask_splat" => {
                let x = self.value(&args[0])?;
                let out = self.addr_of(d)?;
                for i in 0..n {
                    self.store_lane(x, out, i as i32);
                }
            }
            "splat" => {
                let x = self.value(&args[0])?;
                let out = self.addr_of(d)?;
                for i in 0..n {
                    self.store_lane(x, out, at(i));
                }
            }
            "from_slice" | "write_to" => {
                let slice = if name == "from_slice" {
                    &args[0]
                } else {
                    &args[1]
                };
                let (p, len) = self.text(slice)?;
                let ok = self
                    .b
                    .ins()
                    .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, len, n as i64);
                self.check(ok, TrapClass::IndexOutOfBounds, range)?;
                let (from, to) = if name == "from_slice" {
                    (p, self.addr_of(d)?)
                } else {
                    (self.simd_addr(&args[0])?, p)
                };
                for i in 0..n {
                    let x = self.load_lane(lt, from, at(i));
                    self.store_lane(x, to, at(i));
                }
            }
            "lane_add" | "lane_sub" | "lane_mul" | "lane_div" | "lane_rem" | "wrapping_add"
            | "wrapping_sub" | "wrapping_mul" | "min" | "max" => {
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let mut out = Vec::new();
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push(match name {
                        "min" | "max" => self.lane_minmax(&t, name == "min", x, y)?,
                        _ => {
                            let (op, wrapping) = match name {
                                "lane_add" => (BinOp::Add, false),
                                "lane_sub" => (BinOp::Sub, false),
                                "lane_mul" => (BinOp::Mul, false),
                                "lane_div" => (BinOp::Div, false),
                                "lane_rem" => (BinOp::Rem, false),
                                "wrapping_add" => (BinOp::Add, true),
                                "wrapping_sub" => (BinOp::Sub, true),
                                _ => (BinOp::Mul, true),
                            };
                            self.lane_op(op, &t, x, y, wrapping, range)?
                        }
                    });
                }
                let dst = self.addr_of(d)?;
                for (i, v) in out.into_iter().enumerate() {
                    self.store_lane(v, dst, at(i));
                }
            }
            "lane_neg" | "abs" | "sqrt" | "floor" | "ceil" | "trunc" => {
                let a = self.simd_addr(&args[0])?;
                let xs = lanes(self, a);
                let mut out = Vec::new();
                for x in xs {
                    out.push(match (&t, name) {
                        (Ty::Num(k), "lane_neg") if k.is_float() => self.b.ins().fneg(x),
                        (Ty::Num(k), _) if k.is_float() => self.float_lane(*k, name, x, x)?,
                        (_, "lane_neg" | "abs") => {
                            let neg = self.b.ins().ineg(x);
                            if signed(&t) {
                                let min = self.min(&t)?;
                                let ok = self.b.ins().icmp(IntCC::NotEqual, x, min);
                                if name == "lane_neg" {
                                    self.check(ok, TrapClass::Overflow, range)?;
                                    neg
                                } else {
                                    let below =
                                        self.b.ins().icmp_imm_s(IntCC::SignedLessThan, x, 0);
                                    let need = self.b.ins().band(below, below);
                                    let fine = self.b.ins().bor_not(ok, need);
                                    self.check(fine, TrapClass::Overflow, range)?;
                                    self.b.ins().select(below, neg, x)
                                }
                            } else if name == "lane_neg" {
                                // An unsigned lane's negation overflows unless it is zero.
                                let ok = self.b.ins().icmp_imm_s(IntCC::Equal, x, 0);
                                self.check(ok, TrapClass::Overflow, range)?;
                                x
                            } else {
                                x
                            }
                        }
                        _ => x,
                    });
                }
                let dst = self.addr_of(d)?;
                for (i, v) in out.into_iter().enumerate() {
                    self.store_lane(v, dst, at(i));
                }
            }
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => {
                let op = match name {
                    "eq" => BinOp::Eq,
                    "ne" => BinOp::Ne,
                    "lt" => BinOp::Lt,
                    "le" => BinOp::Le,
                    "gt" => BinOp::Gt,
                    _ => BinOp::Ge,
                };
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let dst = self.addr_of(d)?;
                for (i, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                    let c = self.binary(op, &t, x, y)?;
                    self.store_lane(c, dst, i as i32);
                }
            }
            "sum" | "product" | "min_lane" | "max_lane" | "and_lanes" | "or_lanes"
            | "xor_lanes" => {
                let a = self.simd_addr(&args[0])?;
                let mut xs = lanes(self, a);
                // The fixed tree order (`simd.reduce.1`).
                while xs.len() > 1 {
                    let h = xs.len() / 2;
                    let mut next = Vec::with_capacity(h + 1);
                    for i in 0..h {
                        let (x, y) = (xs[i], xs[i + h]);
                        next.push(match name {
                            "sum" => self.lane_op(BinOp::Add, &t, x, y, false, range)?,
                            "product" => self.lane_op(BinOp::Mul, &t, x, y, false, range)?,
                            "min_lane" => self.lane_minmax(&t, true, x, y)?,
                            "max_lane" => self.lane_minmax(&t, false, x, y)?,
                            "and_lanes" => self.b.ins().band(x, y),
                            "or_lanes" => self.b.ins().bor(x, y),
                            _ => self.b.ins().bxor(x, y),
                        });
                    }
                    if xs.len() % 2 == 1 {
                        next.push(xs[xs.len() - 1]);
                    }
                    xs = next;
                }
                self.write(d, Val::Scalar(xs[0]))?;
            }
            "reverse" => {
                let a = self.simd_addr(&args[0])?;
                let xs = lanes(self, a);
                let dst = self.addr_of(d)?;
                for (i, x) in xs.into_iter().rev().enumerate() {
                    self.store_lane(x, dst, at(i));
                }
            }
            "rotate_left" | "rotate_right" => {
                let a = self.simd_addr(&args[0])?;
                let k = self.value(&args[1])?;
                let len = self.b.ins().iconst(types::I64, n as i64);
                // `k` modulo `N`, as a non-negative number of lanes to the left.
                let r = self.b.ins().srem(k, len);
                let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, r, 0);
                let up = self.b.ins().iadd(r, len);
                let r = self.b.ins().select(neg, up, r);
                let r = if name == "rotate_left" {
                    r
                } else {
                    let back = self.b.ins().isub(len, r);
                    self.b.ins().urem(back, len)
                };
                let dst = self.addr_of(d)?;
                for i in 0..n {
                    let j = self.b.ins().iadd_imm_s(r, i as i64);
                    let j = self.b.ins().urem(j, len);
                    let off = self.b.ins().imul_imm_s(j, i64::from(size));
                    let p = self.b.ins().iadd(a, off);
                    let x = self.load_lane(lt, p, 0);
                    self.store_lane(x, dst, at(i));
                }
            }
            "interleave" | "deinterleave" => {
                let (a, b) = (self.simd_addr(&args[0])?, self.simd_addr(&args[1])?);
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let all: Vec<ir::Value> = if name == "interleave" {
                    xs.into_iter().zip(ys).flat_map(|(x, y)| [x, y]).collect()
                } else {
                    let both: Vec<ir::Value> = xs.into_iter().chain(ys).collect();
                    let evens = both.iter().step_by(2).copied();
                    let odds = both.iter().skip(1).step_by(2).copied();
                    evens.chain(odds).collect()
                };
                // A pair of two `Simd`s of one type: the second after the first.
                let dst = self.addr_of(d)?;
                for (i, x) in all.into_iter().enumerate() {
                    self.store_lane(x, dst, at(i));
                }
            }
            "select" => {
                let m = self.simd_addr(&args[0])?;
                let (a, b) = (self.simd_addr(&args[1])?, self.simd_addr(&args[2])?);
                let xs = lanes(self, a);
                let ys = lanes(self, b);
                let dst = self.addr_of(d)?;
                for (i, (x, y)) in xs.into_iter().zip(ys).enumerate() {
                    let c = self.load_lane(types::I8, m, i as i32);
                    let v = self.b.ins().select(c, x, y);
                    self.store_lane(v, dst, at(i));
                }
            }
            other => return Err(format!("no built-in `{other}` for `Simd`")),
        }
        Ok(())
    }
}
