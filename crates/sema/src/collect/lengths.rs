//! The calls in lengths (`generic.const.4`): `[int; table_size()]`, `Grid<{side() * 2}>`, an
//! `int` const item's `const N: int = table_size();`. Lengths are folded when the program is
//! collected, before any body is checked, so the calls are evaluated before that: found in the
//! files' syntax, and run by the [`Evaluator`](crate::Evaluator), each as a const item's
//! initialiser at the end of its file.

use std::collections::BTreeMap;

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode};

use crate::db::{Db, LengthRequest, Program};

use super::parse;

/// The value of each call in a length of `program`'s files, by its file and range, or why it
/// has none: empty if nothing evaluates calls.
#[salsa::tracked(returns(ref))]
pub(crate) fn length_calls(
    db: &dyn Db,
    program: Program,
) -> BTreeMap<(u32, u32, u32), Result<i64, String>> {
    let Some(evaluator) = db.evaluator() else {
        return BTreeMap::new();
    };
    let files = program.files(db);
    let mut found = Vec::new();
    for (f, file) in files.iter().enumerate() {
        for c in calls(&parse(db, file.source).syntax()) {
            let r = c.text_range();
            found.push((f as u32, r.start, r.end));
        }
    }
    if found.is_empty() {
        return BTreeMap::new();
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
        calls: found.clone(),
    };
    found.into_iter().zip(evaluator.lengths(&request)).collect()
}

/// The calls in the lengths of the file `root`: the outermost ones of each array type's length,
/// each `[x; n]`'s, each const argument's block, and each free `int` const item's initialiser.
fn calls(root: &SyntaxNode) -> Vec<SyntaxNode> {
    let mut out = Vec::new();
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
        for n in root.descendants_of(|k| matches!(k, K::CALL_EXPR | K::METHOD_CALL_EXPR)) {
            if !n
                .ancestors()
                .skip(1)
                .take_while(|a| *a != root)
                .any(|a| matches!(a.kind(), K::CALL_EXPR | K::METHOD_CALL_EXPR))
                && !out.contains(&n)
            {
                out.push(n);
            }
        }
    }
    out
}
