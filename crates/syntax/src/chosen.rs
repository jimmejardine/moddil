//! The tree of a file as a build has it: each `if const` among a module's items, a type's
//! fields or variants, a trait's or an impl's members or a `match`'s arms is the branch taken
//! (`comptime.config.item.1`), so what reads the tree finds no other.

use crate::ast;
use crate::tree::{GreenElement, GreenNode, GreenToken};
use crate::{Parse, SyntaxElement, SyntaxKind as K, SyntaxNode, TextRange};

impl Parse {
    /// This parse with what `holds` takes of each such `if const` in its place: the branch's
    /// parts, where they are written, and blanks for the rest, so every position is the
    /// source's. One whose condition `holds` cannot decide has neither branch.
    #[must_use]
    pub fn chosen(&self, holds: &mut dyn FnMut(&ast::Expr) -> Option<bool>) -> Parse {
        Parse {
            green: node(&self.syntax(), holds).unwrap_or_else(|| self.green.clone()),
            errors: self.errors.clone(),
        }
    }
}

/// `n` with its branches chosen, if it has any.
fn node(n: &SyntaxNode, holds: &mut dyn FnMut(&ast::Expr) -> Option<bool>) -> Option<GreenNode> {
    let mut out = Vec::new();
    let mut changed = false;
    elements(n.children_with_tokens(), &mut out, &mut changed, holds);
    changed.then(|| GreenNode::new(n.kind(), out))
}

/// `of`, onto `out`, with their branches chosen; `changed` if there are any.
fn elements(
    of: impl Iterator<Item = SyntaxElement>,
    out: &mut Vec<GreenElement>,
    changed: &mut bool,
    holds: &mut dyn FnMut(&ast::Expr) -> Option<bool>,
) {
    for e in of {
        match e {
            SyntaxElement::Token(t) => out.push(GreenElement::Token(t.green().clone())),
            SyntaxElement::Node(c) => {
                if c.kind() == K::ITEM_IF {
                    *changed = true;
                    let (text, all) = (c.text(), c.text_range());
                    let blank = |from: u32, to: u32| {
                        let part = TextRange::new(from - all.start, to - all.start);
                        let text = &text.as_bytes()[part.start as usize..part.end as usize];
                        let keeps = |b: &u8| if matches!(b, b'\n' | b'\r') { *b } else { b' ' };
                        let text = text
                            .iter()
                            .map(|b| char::from(keeps(b)))
                            .collect::<String>();
                        GreenElement::Token(GreenToken::new(K::WHITESPACE, &text))
                    };
                    let Some(block) = taken(&c, holds) else {
                        out.push(blank(all.start, all.end));
                        continue;
                    };
                    let inner: Vec<SyntaxElement> = block
                        .children_with_tokens()
                        .filter(|e| !matches!(e.kind(), K::L_CURLY | K::R_CURLY))
                        .collect();
                    let ends = (inner.first().zip(inner.last()))
                        .map(|(a, b)| (range(a).start, range(b).end));
                    let (start, end) = ends.unwrap_or((all.end, all.end));
                    out.push(blank(all.start, start));
                    elements(inner.into_iter(), out, changed, holds);
                    out.push(blank(end, all.end));
                    continue;
                }
                let chosen = node(&c, holds);
                *changed |= chosen.is_some();
                out.push(GreenElement::Node(
                    chosen.unwrap_or_else(|| c.green().clone()),
                ));
            }
        }
    }
}

fn range(e: &SyntaxElement) -> TextRange {
    match e {
        SyntaxElement::Node(n) => n.text_range(),
        SyntaxElement::Token(t) => t.text_range(),
    }
}

/// The branch of `item_if` that is taken, if any is.
fn taken(
    item_if: &SyntaxNode,
    holds: &mut dyn FnMut(&ast::Expr) -> Option<bool>,
) -> Option<SyntaxNode> {
    let first = holds(&item_if.children().find_map(ast::Expr::cast)?)?;
    let mut branches = item_if
        .children()
        .filter(|c| matches!(c.kind(), K::ITEM_BLOCK | K::ITEM_IF));
    let branch = if first {
        branches.next()
    } else {
        branches.nth(1)
    }?;
    match branch.kind() {
        K::ITEM_IF => taken(&branch, holds),
        _ => Some(branch),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::AstNode;

    /// The names of the nodes of `kind` in `text` where `A` holds, and nothing else does.
    fn names(text: &str, kind: K) -> Vec<String> {
        let parse = crate::parse(text);
        assert!(parse.errors().is_empty(), "{:?}", parse.errors());
        let chosen = parse.chosen(&mut |c| match c.syntax().text().trim() {
            "a" => Some(true),
            "b" => Some(false),
            _ => None,
        });
        let root = chosen.syntax();
        assert_eq!(root.text().len(), text.len());
        // Each token that is left is where it was.
        for t in root.tokens() {
            let r = t.text_range();
            let was = &text[r.start as usize..r.end as usize];
            assert!(t.kind() == K::WHITESPACE || was == t.text());
        }
        let named = root.descendants_of(|k| k == kind);
        let named = named.iter().map(|n| n.text().trim().to_string());
        named.collect()
    }

    #[test]
    fn a_tree_has_the_branches_taken() {
        let fields = "struct S {\n    x: int,\n    if const b { y: int } else if const a {\n        \
                      z: int, w: int\n    } else { v: int }\n    if const b { u: int }\n    t: int,\n}\n";
        assert_eq!(
            names(fields, K::FIELD),
            ["x: int", "z: int", "w: int", "t: int"]
        );
        let variants = "enum E { A, if const a { B(int), if const b { C } D } E }";
        assert_eq!(names(variants, K::VARIANT), ["A", "B(int)", "D", "E"]);
        let arms = "fn f() { match x { A => 1, if const a { B => 2, } else { C => 3 } D => {} } }";
        assert_eq!(names(arms, K::MATCH_ARM), ["A => 1,", "B => 2,", "D => {}"]);
        let members = "impl S { fn f() {} if const b { fn g() {} } else { fn h() {} } }";
        assert_eq!(names(members, K::FN_ITEM), ["fn f() {}", "fn h() {}"]);
    }

    #[test]
    fn what_is_not_decided_has_neither_branch() {
        let text = "trait T { if const c { fn f(); } else { fn g(); } }";
        assert_eq!(names(text, K::ITEM_IF).len(), 0);
        assert_eq!(names(text, K::FN_ITEM).len(), 0);
    }
}
