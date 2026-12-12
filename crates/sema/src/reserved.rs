//! Reserved names (`names.reserved.1`): a name that starts with `__` is the compiler's and the
//! prelude's to declare, and the roots the code the compiler writes starts its paths at
//! ([`moddil_syntax::PRELUDE_ROOT`], [`moddil_syntax::DEPS_ROOT`]) are its own to write.
//!
//! The check is on a program's files as they are parsed, so it is by where a name is written:
//! the prelude and the code the compiler writes are other sources, and never come here.

use moddil_syntax::{SyntaxKind as K, SyntaxNode, is_reserved, is_reserved_root};

use crate::db::SourceFile;
use crate::{Code, Db, Diagnostic};

/// E0114 for each reserved name `file` declares, and each path in it through a reserved root.
#[salsa::tracked(returns(ref))]
pub(crate) fn reserved_names(db: &dyn Db, file: SourceFile) -> Vec<Diagnostic> {
    if !file.text(db).contains("__") {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tok in crate::parse(db, file).syntax().tokens() {
        if tok.kind() != K::IDENT || !is_reserved(tok.text()) {
            continue;
        }
        let name = tok.text();
        let parent = tok.parent();
        let message = match parent.kind() {
            K::PATH_SEGMENT if is_reserved_root(name) => format!(
                "`{name}` starts the paths of the code the compiler writes: a program names the \
                 prelude's items, and its dependencies, by their own names"
            ),
            // What declares a name: an item, a field, a type parameter, a binding with `mut`
            // or `@`; an effect a signature names; a field of a record type; and a name alone
            // as a pattern, which binds it.
            K::NAME | K::SIG_EFFECT | K::RECORD_TYPE_FIELD => declared(name),
            K::PATH_SEGMENT if binds(&parent) => declared(name),
            _ => continue,
        };
        out.push(Diagnostic::error(Code::E0114, tok.text_range(), message));
    }
    out
}

fn declared(name: &str) -> String {
    format!(
        "`{name}` is a reserved name: the names that start with `__` are the compiler's and the \
         prelude's to declare"
    )
}

/// Whether path segment `segment` is a pattern by itself, which binds its name.
fn binds(segment: &SyntaxNode) -> bool {
    let Some(path) = segment.parent() else {
        return false;
    };
    path.children().count() == 1 && path.parent().is_some_and(|p| p.kind() == K::PATH_PAT)
}
