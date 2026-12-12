//! The lexer, the hand-written parser and the syntax tree for Moddil source.
//!
//! `parse` turns text into a **lossless** syntax tree (every byte of the input, trivia included,
//! is in it, and its text is the input) plus the syntax errors found. A tree always exists, even
//! for invalid input: errors become `ERROR` nodes and the parser carries on. The typed AST
//! (`ast`) is a view over the tree for the compiler.
//!
//! The parser follows `reference/grammar/moddil.ebnf` rule by rule, and the grammar's generated
//! corpus (`reference/grammar/tests/`) keeps the two in step. See this crate's `README.md`.

#[macro_use]
mod kinds;
pub mod ast;
mod components;
mod doc;
mod expected;
mod grammar;
mod lexer;
mod parser;
pub mod target;
mod text;
mod tree;

pub use components::{ComponentCode, REMOTE, component_code, serve_code};
pub use doc::{DocExample, doc_examples, doc_links};
pub use expected::{Expected, Runner, expected};
pub use kinds::SyntaxKind;
pub use lexer::{Token, lex};
pub use text::{SyntaxError, Tagged, TextRange, line_col};
pub use tree::{
    GreenBuilder, GreenElement, GreenNode, GreenToken, SyntaxElement, SyntaxNode, SyntaxToken,
};

/// The first segment of a path that starts at the prelude's module: how the code the compiler
/// writes names the prelude's items, whatever the module it is written into declares.
pub const PRELUDE_ROOT: &str = "__prelude";

/// The first segment of a path that starts at the dependencies of the mod it is written in, the
/// next being a dependency's name (`__deps::remote::Remote`): how the code the compiler writes
/// names the items of other mods, whatever the module it is written into declares.
pub const DEPS_ROOT: &str = "__deps";

/// The first segment of a path that starts at the built-in `core` mod (`__core::text::Match`):
/// how the code the compiler writes names its items, whatever the mod it is written in calls
/// its own dependencies.
pub const CORE_ROOT: &str = "__core";

/// Whether `name` is reserved to the compiler and the prelude (`names.reserved.1`): only they
/// declare a name that starts with `__`.
pub fn is_reserved(name: &str) -> bool {
    name.starts_with("__")
}

/// Whether `name` is the first segment of the paths only the code the compiler writes has.
pub fn is_reserved_root(name: &str) -> bool {
    [PRELUDE_ROOT, DEPS_ROOT, CORE_ROOT].contains(&name)
}

/// The result of parsing: the tree, and the errors found on the way.
#[derive(Clone, PartialEq, Eq)]
pub struct Parse {
    green: GreenNode,
    errors: Vec<SyntaxError>,
}

impl Parse {
    /// The root of the syntax tree (a `SOURCE_FILE` node).
    pub fn syntax(&self) -> SyntaxNode {
        SyntaxNode::new_root(self.green.clone())
    }

    /// The typed view of the root.
    pub fn tree(&self) -> ast::SourceFile {
        ast::SourceFile::cast(self.syntax()).expect("the root is a SOURCE_FILE")
    }

    /// Lexical and syntax errors, in source order.
    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    /// The green tree.
    pub fn green(&self) -> &GreenNode {
        &self.green
    }

    /// The parse of this text followed by `next`'s, made of the two: this one's items and
    /// errors, then `next`'s, where they are in the joined text. Each text is whole items, the
    /// first ending at a line's end and `next` starting with no attribute of the file
    /// (`#![…]`), so the joined text parses to the same; neither is parsed again.
    #[must_use]
    pub fn followed_by(&self, next: &Parse) -> Parse {
        let shift = self.green.text_len();
        let shifted = next.errors.iter().map(|e| SyntaxError {
            range: TextRange::new(e.range.start + shift, e.range.end + shift),
            message: e.message.clone(),
        });
        Parse {
            green: self.green.followed_by(&next.green),
            errors: self.errors.iter().cloned().chain(shifted).collect(),
        }
    }
}

/// Parses a whole source file.
pub fn parse(text: &str) -> Parse {
    let (tokens, mut errors) = lex(text);
    let mut p = parser::Parser::new(&tokens);
    grammar::source_file(&mut p);
    let (green, parse_errors) = p.finish(&tokens, text);
    errors.extend(parse_errors);
    errors.sort_by_key(|e| e.range.start);
    Parse { green, errors }
}
