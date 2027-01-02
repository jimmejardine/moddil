//! The calls in lengths (`generic.const.4`): `[int; table_size()]`, `Grid<{side() * 2}>`, an
//! `int` const item's `const N: int = table_size();`. Lengths are folded when the program is
//! collected, before any body is checked, so the calls are evaluated before that: found in the
//! files' syntax, and run by the [`Evaluator`](crate::Evaluator), each as a const item's
//! initialiser at the end of its file.
//!
//! A const item of another type whose initialiser is code (`const MADE: Point = made();`) is run
//! too, as it is, if a const argument may name it (`generic.const.5`).

use crate::{FileId, ModId};
use std::collections::{BTreeMap, BTreeSet};

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode};

use crate::db::{Db, LengthRequest, Program};

use super::root;

/// What was evaluated before `program` is collected.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Evaluations {
    /// The value of each call in a length, by its file and range, or why it has none.
    pub calls: BTreeMap<(FileId, u32, u32), Result<crate::Evaluated, String>>,
    /// The value of each const item that was run, by its file and name, or why it has none.
    pub items: BTreeMap<(FileId, String), Result<crate::Evaluated, String>>,
}

/// The value of each call in a length of `program`'s files, and of each const item a const
/// argument may name whose initialiser is code: empty if nothing evaluates them.
#[salsa::tracked(returns(ref))]
pub(crate) fn length_calls(db: &dyn Db, program: Program) -> Evaluations {
    if let Some(beneath) = super::kept_beneath(db, program) {
        return beneath.evaluated.clone();
    }
    // Those of the mods a program is collected on: its own mod has none.
    if let Some(under) = super::layer(db, program) {
        return length_calls(db, under).clone();
    }
    let Some(evaluator) = db.evaluator() else {
        return Evaluations::default();
    };
    let files = program.files(db);
    let mut found = Vec::new();
    let mut whole = Vec::new();
    let roots: Vec<SyntaxNode> = files
        .iter()
        .enumerate()
        .map(|(f, _)| root(db, program, FileId::new(f)))
        .collect();
    for (f, root) in roots.iter().enumerate() {
        for (c, all) in calls(root) {
            let r = c.text_range();
            found.push((FileId::new(f), r.start, r.end));
            whole.push(all);
        }
    }
    let items = run_items(&roots);
    if found.is_empty() && items.is_empty() {
        return Evaluations::default();
    }
    let request = LengthRequest {
        files: files
            .iter()
            .map(|file| {
                (
                    file.source.path(db).clone(),
                    file.source.text(db).clone(),
                    file.mod_,
                    file.module.clone(),
                )
            })
            .collect(),
        mods: program.mods(db).clone(),
        target: *program.target(db),
        calls: found.clone(),
        whole,
        items: items.clone(),
    };
    let answer = evaluator.lengths(&request);
    Evaluations {
        calls: found.into_iter().zip(answer.calls).collect(),
        items: items.into_iter().zip(answer.items).collect(),
    }
}

/// The names of the free const items of `program`'s files of another type than `int`: those a
/// const argument may name for a value that is run for ([`run_items`]).
#[salsa::tracked(returns(ref))]
pub(super) fn valued_consts(db: &dyn Db, program: Program) -> BTreeSet<String> {
    if let Some(beneath) = super::kept_beneath(db, program) {
        return beneath.valued_consts.clone();
    }
    let mut names = BTreeSet::new();
    for f in 0..program.files(db).len() {
        names.extend(
            valued(&root(db, program, FileId::new(f)))
                .into_iter()
                .map(|c| c.0),
        );
    }
    names
}

/// The free const items of the file `root` of another type than `int`: each one's name and
/// initialiser.
fn valued(root: &SyntaxNode) -> Vec<(String, SyntaxNode)> {
    let mut out = Vec::new();
    for node in root.descendants_of(|k| k == K::CONST_ITEM) {
        let free = node
            .ancestors()
            .skip(1)
            .all(|a| !matches!(a.kind(), K::IMPL_ITEM | K::TRAIT_ITEM));
        let int = node
            .children()
            .find_map(ast::Type::cast)
            .is_none_or(|t| t.syntax().text() == "int");
        let name = super::name_of(&node).0;
        if let Some(init) = node.children().find_map(ast::Expr::cast)
            && free
            && !int
            && !name.is_empty()
        {
            out.push((name, init.syntax().clone()));
        }
    }
    out
}

/// Whether `program` can be collected on top of `under`, the mods its own depends on
/// ([`super::layer`]), for what is evaluated: its own mod has no call in a length and no const
/// item of another type than `int` whose initialiser is code, and names none of theirs in a
/// const or type argument or in such an item's initialiser, so what was evaluated for `under`
/// is all that is for it.
pub(crate) fn layers(db: &dyn Db, program: Program, under: Program) -> bool {
    let theirs = valued_consts(db, under);
    let names_theirs = |node: &SyntaxNode| {
        let segments = node.descendants_of(|k| k == K::PATH_SEGMENT);
        let mut names = segments.iter().filter_map(|s| s.token(K::IDENT));
        names.any(|t| theirs.contains(t.text()))
    };
    let is_code = |k| {
        matches!(
            k,
            K::CALL_EXPR | K::METHOD_CALL_EXPR | K::IF_EXPR | K::MATCH_EXPR
        )
    };
    let files = program.files(db).iter().enumerate();
    for (f, _) in files.filter(|(_, f)| f.mod_ == ModId::ROOT) {
        let root = root(db, program, FileId::new(f));
        if !calls(&root).is_empty() {
            return false;
        }
        for (_, init) in valued(&root) {
            if is_code(init.kind()) || !init.descendants_of(is_code).is_empty() {
                return false;
            }
            if !theirs.is_empty() && names_theirs(&init) {
                return false;
            }
        }
        if theirs.is_empty() {
            continue;
        }
        if root
            .descendants_of(|k| k == K::GENERIC_ARGS)
            .iter()
            .any(names_theirs)
        {
            return false;
        }
    }
    true
}

/// The free const items of the files `roots` to run for their values: those of a type other
/// than `int` whose initialiser has a call, an `if` or a `match`, and whose name is written in
/// a const or type argument, or in the initialiser of a const item that is.
fn run_items(roots: &[SyntaxNode]) -> Vec<(FileId, String)> {
    let idents = |node: &SyntaxNode, into: &mut BTreeSet<String>| {
        for s in node.descendants_of(|k| k == K::PATH_SEGMENT) {
            if let Some(t) = s.token(K::IDENT) {
                into.insert(t.text().to_string());
            }
        }
    };
    // Each candidate: its file, name, initialiser, and whether that is code.
    let mut consts = Vec::new();
    let mut named = BTreeSet::new();
    for (f, root) in roots.iter().enumerate() {
        for args in root.descendants_of(|k| k == K::GENERIC_ARGS) {
            idents(&args, &mut named);
        }
        for node in root.descendants_of(|k| k == K::CONST_ITEM) {
            let free = node
                .ancestors()
                .skip(1)
                .all(|a| !matches!(a.kind(), K::IMPL_ITEM | K::TRAIT_ITEM));
            let int = node
                .children()
                .find_map(ast::Type::cast)
                .is_none_or(|t| t.syntax().text() == "int");
            let Some(init) = node.children().find_map(ast::Expr::cast) else {
                continue;
            };
            let name = super::name_of(&node).0;
            if !free || int || name.is_empty() {
                continue;
            }
            let init = init.syntax().clone();
            let is_code = |k| {
                matches!(
                    k,
                    K::CALL_EXPR | K::METHOD_CALL_EXPR | K::IF_EXPR | K::MATCH_EXPR
                )
            };
            let code = is_code(init.kind()) || !init.descendants_of(is_code).is_empty();
            consts.push((FileId::new(f), name, init, code));
        }
    }
    if !consts.iter().any(|c| c.3) {
        return Vec::new();
    }
    // The names written in the initialisers of those named, until there are no more.
    let mut followed = BTreeSet::new();
    loop {
        let mut more = BTreeSet::new();
        for (f, name, init, _) in &consts {
            if named.contains(name) && followed.insert((*f, name.clone())) {
                idents(init, &mut more);
            }
        }
        if more.is_subset(&named) {
            break;
        }
        named.extend(more);
    }
    consts
        .into_iter()
        .filter(|(_, name, _, code)| *code && named.contains(name))
        .map(|(f, name, ..)| (f, name))
        .collect()
}

/// The call that is all of the const argument's block `block`, in parentheses or not.
fn whole_of(block: &SyntaxNode) -> Option<SyntaxNode> {
    let mut e = ast::Expr::cast(block.clone())?;
    loop {
        let node = e.syntax().clone();
        match e {
            ast::Expr::Call(_) => return Some(node),
            ast::Expr::Paren(_) => e = node.children().find_map(ast::Expr::cast)?,
            ast::Expr::Block(_)
                if ast::Block::cast(node.clone()).is_some_and(|b| b.stmts().is_empty()) =>
            {
                e = node.children().filter_map(ast::Expr::cast).last()?;
            }
            _ => return None,
        }
    }
}

/// The calls in the lengths of the file `root`: the outermost ones of each array type's length,
/// each `[x; n]`'s and each free `int` const item's initialiser, and every one of each const
/// argument's block; with each, whether it is all of such a block.
fn calls(root: &SyntaxNode) -> Vec<(SyntaxNode, bool)> {
    let mut out: Vec<(SyntaxNode, bool)> = Vec::new();
    let holds_length = |k| {
        matches!(
            k,
            K::ARRAY_TYPE | K::ARRAY_EXPR | K::CONST_ARG | K::CONST_ITEM
        )
    };
    for node in root.descendants_of(holds_length) {
        let length = match node.kind() {
            K::ARRAY_TYPE => node.children().find_map(ast::Expr::cast),
            K::ARRAY_EXPR if node.token(K::SEMI).is_some() => {
                node.children().filter_map(ast::Expr::cast).nth(1)
            }
            K::CONST_ARG => node.child(K::BLOCK).and_then(ast::Expr::cast),
            K::CONST_ITEM
                if node
                    .ancestors()
                    .skip(1)
                    .all(|a| !matches!(a.kind(), K::IMPL_ITEM | K::TRAIT_ITEM))
                    && node
                        .children()
                        .find_map(ast::Type::cast)
                        .is_some_and(|t| t.syntax().text() == "int") =>
            {
                node.children().find_map(ast::Expr::cast)
            }
            _ => None,
        };
        let Some(length) = length else { continue };
        let root = length.syntax().clone();
        // A const argument's block may be a value (`{ Shape::Circle(size()) }`), whose call is
        // a variant's or a struct's with the calls to run in it: there each call is one.
        let nested = node.kind() == K::CONST_ARG;
        // The call that is all of a const argument's block may give a value of another type.
        let all = nested.then(|| whole_of(&root)).flatten();
        for n in root.descendants_of(|k| matches!(k, K::CALL_EXPR | K::METHOD_CALL_EXPR)) {
            // Inside another call of the length: up to the length itself, and no further (the
            // array may be a call's argument or receiver, `[0; size()].len()`).
            let inner = n != root
                && n.ancestors()
                    .skip(1)
                    .take_while(|a| *a != root)
                    .chain([root.clone()])
                    .any(|a| matches!(a.kind(), K::CALL_EXPR | K::METHOD_CALL_EXPR));
            if (nested || !inner) && !out.iter().any(|(o, _)| *o == n) {
                let whole = all.as_ref() == Some(&n);
                out.push((n, whole));
            }
        }
    }
    out
}
