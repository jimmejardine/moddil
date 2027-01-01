//! The lengths a call gives no value (`generic.const.3`): a length that is arithmetic on const
//! parameters is worked out for each instance, and one that overflows, divides by zero or is
//! negative for the lengths a call gives is an error at that call (E0201). It is found from the
//! bodies: the function's own, and those of the functions it gives its lengths to.

use std::collections::HashMap;

use moddil_sema::{Callee, Code, Db, Diagnostic, Item, ItemTree, Owner, Program, Ty};

use crate::{Terminator, mir};

/// How many calls deep a length is followed: a function that calls itself with a longer length
/// each time has no end.
const DEPTH: u32 = 24;

/// The calls in `owner`'s body that give a function lengths for which one of its types has no
/// length (E0201).
#[salsa::tracked(returns(ref))]
pub fn bad_lengths<'db>(db: &'db dyn Db, owner: Owner<'db>) -> Vec<Diagnostic> {
    let Some(body) = mir(db, owner).as_ref() else {
        return Vec::new();
    };
    let program = owner.program(db);
    let mut cx = Lengths {
        db,
        program,
        items: moddil_sema::item_tree(db, program),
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
        if let Some(ty) = cx.instance(f, &args, 0) {
            out.push(Diagnostic::error(
                Code::E0201,
                *range,
                format!(
                    "with the lengths this call gives `{name}`, `{ty}` has no length: it \
                     overflows `int`, divides by zero or is negative"
                ),
            ));
        }
    }
    out
}

struct Lengths<'a> {
    db: &'a dyn Db,
    program: Program,
    items: &'a ItemTree,
    /// Each instance decided, or being decided (taken as sound while it is, for recursion):
    /// the type without a length, as it is written.
    memo: HashMap<(u32, Vec<Ty>), Option<Ty>>,
}

impl Lengths<'_> {
    /// The function a call runs and its arguments, if they are all known: no parameter of the
    /// caller is left in them.
    fn target(&self, callee: &Callee) -> Option<(u32, Vec<Ty>)> {
        let (f, args) = match callee {
            Callee::Fn { func, args } => (*func, args.clone()),
            Callee::Trait { func, args } => {
                if matches!(args.first(), Some(Ty::Dyn(..) | Ty::Param(..)) | None) {
                    return None;
                }
                self.items.impl_call(*func, &args[0], args)?
            }
        };
        let open = |t: &Ty| matches!(t, Ty::Param(..) | Ty::Infer(_) | Ty::Error);
        // Only the lengths matter: an instance without one cannot have a bad one.
        let has_len = args
            .iter()
            .any(|a| a.any(&|t| matches!(t, Ty::Len(_) | Ty::Array(..))));
        (has_len && !args.iter().any(|a| a.any(&open))).then_some((f, args))
    }

    /// The type of function `f` that has no length when its parameters are `args`, as it is
    /// written, if there is one: in its signature, its body, or a function it calls.
    fn instance(&mut self, f: u32, args: &[Ty], depth: u32) -> Option<Ty> {
        let key = (f, args.to_vec());
        if let Some(known) = self.memo.get(&key) {
            return known.clone();
        }
        self.memo.insert(key.clone(), None);
        let found = self.decide(f, args, depth);
        self.memo.insert(key, found.clone());
        found
    }

    fn decide(&mut self, f: u32, args: &[Ty], depth: u32) -> Option<Ty> {
        let sig = &self.items.fns[f as usize];
        let written = sig.params.iter().map(|p| &p.ty).chain([&sig.ret]);
        if let Some(t) = written.into_iter().find(|t| self.bad(&t.subst(args))) {
            return Some(t.clone());
        }
        if sig.is_intrinsic() || depth == DEPTH {
            return None;
        }
        let owner = Owner::new(self.db, self.program, Item::Fn(f));
        let body = mir(self.db, owner).as_ref()?;
        if let Some(l) = body.locals.iter().find(|l| self.bad(&l.ty.subst(args))) {
            return Some(l.ty.clone());
        }
        for block in &body.blocks {
            let Terminator::Call { callee, .. } = &block.terminator else {
                continue;
            };
            let given = match callee {
                Callee::Fn { func, args: own } => Callee::Fn {
                    func: *func,
                    args: own.iter().map(|t| t.subst(args)).collect(),
                },
                Callee::Trait { func, args: own } => Callee::Trait {
                    func: *func,
                    args: own.iter().map(|t| t.subst(args)).collect(),
                },
            };
            // A length that has no value where it is given.
            let (Callee::Fn { args: own, .. } | Callee::Trait { args: own, .. }) = callee;
            let (Callee::Fn { args: now, .. } | Callee::Trait { args: now, .. }) = &given;
            if let Some((t, _)) = own.iter().zip(now).find(|(_, n)| self.bad(n)) {
                return Some(t.clone());
            }
            if let Some((g, next)) = self.target(&given)
                && let Some(t) = self.instance(g, &next, depth + 1)
            {
                return Some(t);
            }
        }
        None
    }

    fn bad(&self, t: &Ty) -> bool {
        self.items.no_length(t)
    }
}
