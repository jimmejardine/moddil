//! Which type parameters may be given a `dyn` type (`generic.dyn.1`): a function's type
//! parameter may be unsized, a `dyn` or a struct whose last field is one (an `RcBox<dyn Trait>`),
//! only where its body uses it behind pointers alone, and passes it only to functions that do
//! too. A call that gives an unsized type where that does not hold is E0605. The language has no
//! `Sized` to write: this is found from the bodies.

use std::collections::HashMap;

use moddil_sema::{
    Callee, Code, Db, Diagnostic, Item, ItemTree, Owner, Program, Solver, TraitRef, Ty,
};

use crate::{Terminator, mir};

/// The calls in `owner`'s body that give a function a `dyn` type where it uses that type
/// parameter by value (E0605).
#[salsa::tracked(returns(ref))]
pub fn dyn_args<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Vec<Diagnostic> {
    let Some(body) = mir(db, owner).as_ref() else {
        return Vec::new();
    };
    let program = owner.program(db);
    let items = moddil_sema::item_tree(db, program);
    let mut cx = Sized {
        db,
        program,
        items,
        memo: HashMap::new(),
    };
    let mut out = Vec::new();
    for block in &body.blocks {
        let Terminator::Call {
            callee,
            name,
            range,
            ..
        } = &block.terminator
        else {
            continue;
        };
        let Some((f, args)) = cx.target(callee) else {
            continue;
        };
        for (k, a) in args.iter().enumerate() {
            if cx.is_unsized(a) && !cx.allows(f, k as u32) {
                out.push(Diagnostic::error(
                    Code::E0605,
                    *range,
                    format!(
                        "`{name}` uses a value of the type it is given, but `{a}` has no size \
                         of its own: it can only be used behind a borrow, a pointer, a `Box`, \
                         an `Rc` or a `Weak`"
                    ),
                ));
                break;
            }
        }
    }
    out
}

struct Sized<'a> {
    db: &'a dyn Db,
    program: Program,
    items: &'a ItemTree,
    /// Each function's type parameter decided, or being decided (taken as allowed while it is,
    /// for recursion).
    memo: HashMap<(u32, u32), bool>,
}

impl Sized<'_> {
    /// The function a call runs and its type arguments: a trait's method resolved to its impl's,
    /// where the receiver's type is known. `None` for a call through a `dyn`, or one not known.
    fn target(&self, callee: &Callee) -> Option<(u32, Vec<Ty>)> {
        match callee {
            Callee::Fn { func, args } => Some((*func, args.clone())),
            Callee::Trait { func, args } => {
                if matches!(args.first(), Some(Ty::Dyn(..) | Ty::Param(..)) | None) {
                    return None;
                }
                let t = self.items.trait_of(*func)?;
                let def = &self.items.traits[t as usize];
                let n = def.generics.params.len();
                let trait_ref = TraitRef {
                    trait_: t,
                    name: def.name.as_str().into(),
                    args: args.get(1..n).unwrap_or_default().to_vec().into(),
                };
                Solver::new(self.items, &[]).impl_method(*func, &args[0], &trait_ref)
            }
        }
    }

    /// Whether `t` has no size of its own: a `dyn`, or a struct whose last field is one.
    fn is_unsized(&self, t: &Ty) -> bool {
        match t {
            Ty::Dyn(..) => true,
            Ty::Adt(a, ..) if !self.items.adts[*a as usize].is_enum => self
                .items
                .field_types(t, 0)
                .last()
                .is_some_and(|l| self.is_unsized(l)),
            _ => false,
        }
    }

    /// Whether function `f` may be given an unsized type for its type parameter `k`.
    fn allows(&mut self, f: u32, k: u32) -> bool {
        if let Some(&ok) = self.memo.get(&(f, k)) {
            return ok;
        }
        self.memo.insert((f, k), true);
        let ok = self.decide(f, k);
        self.memo.insert((f, k), ok);
        ok
    }

    fn decide(&mut self, f: u32, k: u32) -> bool {
        let sig = &self.items.fns[f as usize];
        // The intrinsics that take a pointer to an unsized value (`core.ptr.1`).
        if sig.intrinsic {
            return match sig.name.as_str() {
                "read" => false,
                _ => {
                    sig.params.iter().all(|p| self.value_ok(&p.ty, k)) && self.value_ok(&sig.ret, k)
                }
            };
        }
        let owner = Owner::new(self.db, self.program, Item::Fn(f));
        let Some(body) = mir(self.db, owner).as_ref() else {
            return sig.params.iter().all(|p| self.value_ok(&p.ty, k))
                && self.value_ok(&sig.ret, k);
        };
        if !body.locals.iter().all(|l| self.value_ok(&l.ty, k)) {
            return false;
        }
        for block in &body.blocks {
            let Terminator::Call { callee, .. } = &block.terminator else {
                continue;
            };
            let (g, args) = match callee {
                Callee::Fn { func, args } => (*func, args.clone()),
                // A method of the parameter's own: through a `dyn`, it takes `self` by borrow
                // (the others are not callable on one).
                Callee::Trait { func, args } if matches!(args.first(), Some(Ty::Param(i, _)) if *i == k) =>
                {
                    let m = &self.items.fns[*func as usize];
                    let by_ref = matches!(
                        m.self_kind,
                        Some(moddil_sema::SelfKind::Ref | moddil_sema::SelfKind::RefMut)
                    );
                    if !by_ref {
                        return false;
                    }
                    continue;
                }
                Callee::Trait { .. } => match self.target(callee) {
                    Some(t) => t,
                    None => continue,
                },
            };
            for (j, a) in args.iter().enumerate() {
                if self.may_be_unsized(a, k) && !self.allows(g, j as u32) {
                    return false;
                }
            }
        }
        true
    }

    /// Whether type `t`, of a body generic over parameter `k`, is unsized when `k` is: `k`
    /// itself, or a struct whose last field's type is.
    fn may_be_unsized(&self, t: &Ty, k: u32) -> bool {
        match t {
            Ty::Param(i, _) => *i == k,
            Ty::Adt(a, ..) if !self.items.adts[*a as usize].is_enum => self
                .items
                .field_types(t, 0)
                .last()
                .is_some_and(|l| self.may_be_unsized(l, k)),
            _ => false,
        }
    }

    /// Whether a value of type `t` is one with parameter `k` unsized: `k` appears in it only
    /// behind a pointer (`&`, `*`, `Box`, `Rc`, `Weak`, or a `Buf`'s, whose values are on the
    /// heap: a `Box<dyn Trait>`'s is a `Buf<dyn Trait>`).
    fn value_ok(&self, t: &Ty, k: u32) -> bool {
        match t {
            Ty::Param(i, _) => *i != k,
            Ty::Ref(_, inner) | Ty::Ptr(_, inner) | Ty::Buf(inner) => self.place_ok(inner, k),
            Ty::Adt(a, _, args)
                if ["Box", "Rc", "Weak"]
                    .iter()
                    .any(|n| self.items.lang(n) == Some(*a)) =>
            {
                args.iter().all(|x| self.place_ok(x, k))
            }
            t => {
                let mut ok = true;
                let _ = t.map(&mut |x| {
                    ok &= self.value_ok(x, k);
                    x.clone()
                });
                ok
            }
        }
    }

    /// Whether a place of type `t`, behind a pointer, may be one with parameter `k` unsized:
    /// `k` itself, a slice of it (a `Buf<dyn Trait>`'s values, `[dyn Trait]`), or a struct whose
    /// last field holds it that way and whose others do not.
    fn place_ok(&self, t: &Ty, k: u32) -> bool {
        match t {
            Ty::Param(..) => true,
            Ty::Slice(elem) => self.place_ok(elem, k),
            Ty::Adt(a, ..) if !self.items.adts[*a as usize].is_enum => {
                let fs = self.items.field_types(t, 0);
                match fs.split_last() {
                    Some((last, rest)) => {
                        rest.iter().all(|f| self.value_ok(f, k)) && self.place_ok(last, k)
                    }
                    None => true,
                }
            }
            t => self.value_ok(t, k),
        }
    }
}
