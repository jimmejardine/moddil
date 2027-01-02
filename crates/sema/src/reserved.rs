//! Reserved names (`names.reserved.1`): a name that starts with `__` is the compiler's and the
//! prelude's to declare, and only a mod with the `runtime` capability may name one the prelude
//! declares, but for those that are for the glue the compiler makes and the prelude alone
//! (`names.reserved.2`, [`NO_MODS`]); the roots the code the compiler writes starts its paths at
//! ([`moddil_syntax::is_reserved_root`]) are its own to write.
//!
//! The check is on a program's files as they are parsed, so it is by where a name is written:
//! the prelude and the code the compiler writes are other sources, and never come here. The
//! examples in a file's doc comments are checked as its code.

use moddil_syntax::{SyntaxKind as K, SyntaxNode, SyntaxToken, is_reserved, is_reserved_root};

use crate::db::SourceFile;
use crate::{Code, Db, Diagnostic};

/// The reserved names a file writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Reserved {
    /// E0114 wherever it is: a reserved name declared, a path through a reserved root, or a
    /// name that is the glue's alone.
    pub(crate) always: Vec<Diagnostic>,
    /// E0114 unless the file's mod has the `runtime` capability: a reserved name named.
    pub(crate) named: Vec<Diagnostic>,
}

/// The reserved names `file` writes, in its code and in its doc examples.
#[salsa::tracked(returns(ref))]
pub(crate) fn reserved_names(db: &dyn Db, file: SourceFile) -> Reserved {
    let mut out = Reserved::default();
    let text = file.text(db);
    if !text.contains("__") {
        return out;
    }
    let root = crate::parse(db, file).syntax();
    check(&root, &mut out);
    for ex in moddil_syntax::doc_examples(&root, text) {
        if ex.source.contains("__") {
            check(&moddil_syntax::parse(&ex.source).syntax(), &mut out);
        }
    }
    out
}

/// The prelude's built-in functions that no mod calls (`names.reserved.2`). Only the glue the
/// compiler makes for a type calls `__rebias`, which rebias glue runs on a part of a value a
/// task is moved, and `Buf`'s `__free`, which drop glue runs once a buffer's elements are
/// dropped: a runner that drops and moves values itself has neither. Only the prelude calls
/// `Buf`'s `__set_len`, which makes places that hold nothing a buffer's elements: a method
/// cannot be marked `#[unsafe]` (`attr.unsafe.1`).
const NO_MODS: [&str; 3] = ["__rebias", "__free", "__set_len"];

/// How code writes a reserved name.
enum Use {
    /// As a root of the paths the code the compiler writes.
    Root,
    /// Declaring it.
    Declares,
    /// Naming what declares it.
    Names,
}

fn check(root: &SyntaxNode, out: &mut Reserved) {
    let found: Vec<(SyntaxToken, Use)> = root
        .tokens()
        .into_iter()
        .filter_map(|t| {
            let u = use_of(&t)?;
            Some((t, u))
        })
        .collect();
    // A use of a name the code declares itself is an error at its declaration alone.
    let own: std::collections::HashSet<String> = found
        .iter()
        .filter(|(_, u)| matches!(u, Use::Declares))
        .map(|(t, _)| t.text().to_string())
        .collect();
    for (tok, u) in found {
        let name = tok.text();
        match u {
            Use::Root => out.always.push(error(
                &tok,
                format!(
                    "`{name}` starts the paths of the code the compiler writes: a program names \
                     the prelude's items, and its dependencies, by their own names"
                ),
            )),
            Use::Declares => out.always.push(error(
                &tok,
                format!(
                    "`{name}` is a reserved name: the names that start with `__` are the \
                     compiler's and the prelude's to declare"
                ),
            )),
            Use::Names if own.contains(name) => {}
            Use::Names if NO_MODS.contains(&name) => out.always.push(error(
                &tok,
                format!(
                    "`{name}` is reserved for the prelude and the glue the compiler makes for \
                     a type (what drops a value, and what hands a task the `Rc`s it is moved): \
                     no mod names it"
                ),
            )),
            Use::Names => out.named.push(error(
                &tok,
                format!(
                    "`{name}` is reserved: the prelude's items whose names start with `__` are \
                     what the language's runtimes are built on, and only a mod with the \
                     `runtime` capability names them (`capabilities = [\"runtime\"]` under \
                     `[mod]`)"
                ),
            )),
        }
    }
}

/// How token `tok` writes a reserved name, if it is one.
fn use_of(tok: &SyntaxToken) -> Option<Use> {
    match tok.kind() {
        // A label: declared where it labels a loop or block, named by `break` and `continue`.
        K::LABEL if is_reserved(tok.text().trim_start_matches('\'')) => {
            Some(match tok.parent().kind() {
                K::LABELLED_EXPR => Use::Declares,
                _ => Use::Names,
            })
        }
        K::IDENT if is_reserved(tok.text()) => {
            let parent = tok.parent();
            Some(match parent.kind() {
                K::PATH_SEGMENT if is_reserved_root(tok.text()) => Use::Root,
                // What declares a name: an item, a field, a type parameter, a binding with
                // `mut` or `@`; an effect a signature names; a field of a record type; a name
                // alone as a pattern, and a field pattern's shorthand (`P { x }`), which bind
                // it.
                K::NAME | K::SIG_EFFECT | K::RECORD_TYPE_FIELD => Use::Declares,
                K::PATH_SEGMENT if binds(&parent) => Use::Declares,
                K::FIELD_PAT if !parent.child_tokens().any(|t| t.kind() == K::COLON) => {
                    Use::Declares
                }
                _ => Use::Names,
            })
        }
        _ => None,
    }
}

fn error(tok: &SyntaxToken, message: String) -> Diagnostic {
    Diagnostic::error(Code::E0114, tok.text_range(), message)
}

/// Whether path segment `segment` is a pattern by itself, which binds its name.
fn binds(segment: &SyntaxNode) -> bool {
    let Some(path) = segment.parent() else {
        return false;
    };
    path.children().count() == 1 && path.parent().is_some_and(|p| p.kind() == K::PATH_PAT)
}
