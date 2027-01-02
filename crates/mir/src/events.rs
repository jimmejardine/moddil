//! The log's interned events (`obs.log.3`): the number an event has, and the events a
//! program's source has, with the text each number stands for.

/// The number of the event of `level` (0 for `debug` to 3 for `error`) whose text is
/// `template` (a `fmt"…"` literal with `{}` for each hole), logged in mod `mod_name`: the same
/// in every build, whatever else the program has, and never negative. FNV-1a over the three.
#[must_use]
pub fn id(mod_name: &str, level: i64, template: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for b in bytes {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    eat(mod_name.as_bytes());
    eat(&[0, level.low::<u8>(), 0]);
    eat(template.as_bytes());
    (h >> 1).cast_signed()
}

use moddil_cast::{Fit, Low};
use moddil_sema::hir::{ExprKind, FmtPiece};
use moddil_sema::{Container, Db, Item, ItemTree, LangType, Program, Ty};
use moddil_sema::{FnId, Home};

/// The names of the log's levels, by their number.
pub const LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];

/// The level (0 for `debug` to 3 for `error`) function `func` logs at, if it is one of the
/// prelude's `Log`'s four (`obs.log.1`).
#[must_use]
pub fn level(items: &ItemTree, func: FnId) -> Option<i64> {
    let sig = &items.fns[func];
    let Container::Impl(k) = sig.container else {
        return None;
    };
    let imp = &items.impls[k];
    let log = items.lang(LangType::Log)?;
    if imp.trait_ref.is_some() || !matches!(&imp.self_ty, Ty::Adt(a, ..) if *a == log) {
        return None;
    }
    LEVELS
        .iter()
        .position(|n| *n == sig.name)
        .map(|l| l.fit::<i64>())
}

/// A `fmt"…"` literal as an event keeps it: its text, a brace doubled, with `{}` where each
/// hole is.
#[must_use]
pub fn template(pieces: &[FmtPiece]) -> String {
    let mut out = String::new();
    for p in pieces {
        match p {
            FmtPiece::Lit(s) => out.push_str(&s.replace('{', "{{").replace('}', "}}")),
            FmtPiece::Hole(..) => out.push_str("{}"),
        }
    }
    out
}

/// The mod the body of `item` is in: its name, and the least level of the events it keeps
/// (its configuration's `LOG_LEVEL`, `obs.log.4`).
#[must_use]
pub fn mod_of(items: &ItemTree, item: Item) -> (String, i64) {
    let module = match item {
        Item::Fn(f) | Item::Closure(Home::Fn(f), _) => items.fns[f].module,
        Item::Test(t) | Item::Closure(Home::Test(t), _) => items.tests[t].module,
    };
    let Some(m) = items
        .modules
        .get(module)
        .and_then(|m| items.mods.get(m.mod_))
    else {
        return (String::new(), 0);
    };
    let floor = m
        .config
        .iter()
        .find(|(n, _)| n == "LOG_LEVEL")
        .map_or(0, |(_, v)| match v {
            moddil_syntax::target::ConfigValue::Int(n) => *n,
            moddil_syntax::target::ConfigValue::Bool(_)
            | moddil_syntax::target::ConfigValue::Str(_) => 0,
        });
    (m.name.clone(), floor)
}

/// An interned event of a program's source.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Event {
    /// The mod it is logged in.
    pub mod_name: String,
    /// Its level's number.
    pub level: i64,
    /// Its text ([`template`]).
    pub template: String,
    /// Its number ([`id`]).
    pub id: i64,
    /// Whether the mod's `LOG_LEVEL` compiles it out.
    pub out: bool,
}

/// The interned events the mods of `program` log (not the prelude's), each once, in order of
/// mod, level and text: what a number a logger wrote stands for.
#[must_use]
pub fn of(db: &dyn Db, program: Program) -> Vec<Event> {
    let items = moddil_sema::item_tree(db, program);
    let mut out = Vec::new();
    for owner in moddil_sema::owners(db, program) {
        let (mod_name, floor) = mod_of(items, owner.item(db));
        if mod_name.is_empty() {
            continue;
        }
        let body = &moddil_sema::body(db, owner).body;
        let types = moddil_sema::infer(db, owner);
        for (e, x) in body.exprs.iter() {
            let ExprKind::MethodCall { args, .. } = &x.kind else {
                continue;
            };
            let Some(ExprKind::Fmt(pieces)) = args.first().map(|a| &body.exprs[*a].kind) else {
                continue;
            };
            let Some(level) = types.callee(e).and_then(|c| level(items, c.func())) else {
                continue;
            };
            let template = template(pieces);
            out.push(Event {
                id: id(&mod_name, level, &template),
                out: level < floor,
                mod_name: mod_name.clone(),
                level,
                template,
            });
        }
    }
    out.sort();
    out.dedup();
    out
}
