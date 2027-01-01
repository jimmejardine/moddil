//! Reflection on the type a template is instantiated for (`comptime.template.if.1`): what an
//! `if const` decides by when it asks only about that type, in a template's types
//! (`comptime.template.type.1`) and its bodies.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, TextRange};

use crate::Ty;
use crate::items::{ItemTree, Shape};

/// The type a template is instantiated for, as its parameter (`t`) names it.
pub(crate) struct Reflected<'a> {
    pub tree: &'a ItemTree,
    /// The parameter's name.
    pub var: &'a str,
    /// The type.
    pub ty: &'a Ty,
}

/// What an `if const` asks a predicate of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Subject {
    /// The template's type `t`.
    Type,
    /// A variant `v` of `variants(t)`.
    Variant,
    /// A field `f` of `fields(t)` or `fields(v)`.
    Field,
    /// A type a block named, `const W: type = …;` (`comptime.type.2`).
    Named,
}

/// The predicates: each one's variant, its name, how it is written, and what it is asked of.
macro_rules! predicates {
    ($($(#[$about:meta])* $what:ident = $name:literal, $written:literal: $($of:ident)+;)+) => {
        /// A method a template's `if const` decides by (`comptime.template.if.1`).
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub(crate) enum Predicate {
            $($(#[$about])* $what,)+
        }

        impl Predicate {
            /// Each: its name, how it is written, and what it is asked of.
            const TABLE: &[(Predicate, &str, &str, &[Subject])] =
                &[$((Predicate::$what, $name, $written, &[$(Subject::$of),+]),)+];
        }
    };
}

predicates! {
    /// Whether it is an enum.
    IsEnum = "is_enum", "is_enum()": Type;
    /// Whether it has no fields.
    IsUnit = "is_unit", "is_unit()": Type Variant;
    /// Whether its fields have no names.
    IsPositional = "is_positional", "is_positional()": Type Variant;
    /// Whether a key of an attribute its derive reads is written on it
    /// (`comptime.template.attrs.1`, `comptime.template.field.4`).
    HasAttr = "has_attr", "has_attr(\"k\")": Type Variant Field;
    /// Whether it is marked `#[default]` (`attr.derive.default.1`, `comptime.template.field.3`).
    IsDefault = "is_default", "is_default()": Variant Field;
    /// Whether its type is a refinement.
    IsRefined = "is_refined", "is_refined()": Field Named;
    /// Whether it is public.
    IsPub = "is_pub", "is_pub()": Field;
    /// Whether its type is the prelude's `Option` (`comptime.template.field.3`).
    IsOption = "is_option", "is_option()": Field Named;
    /// Whether it has a default value (`item.struct.default.1`).
    HasDefault = "has_default", "has_default()": Field;
    /// Whether its type, as declared, implements the trait (`comptime.template.if.1`).
    Implements = "implements", "implements(Trait)": Field Named;
    /// Whether its type is a refinement that has the trait from its base, by no impl of its own
    /// (`refine.own.1`).
    Inherits = "inherits", "inherits(Trait)": Field Named;
}

impl Predicate {
    /// The one called `name`, asked of `of`.
    pub(crate) fn named(name: &str, of: Subject) -> Option<Predicate> {
        (Predicate::TABLE.iter())
            .find(|(_, n, _, on)| *n == name && on.contains(&of))
            .map(|(p, ..)| *p)
    }

    /// Those asked of `of`, as a diagnostic lists them on `var`.
    pub(crate) fn listed(var: &str, of: Subject) -> String {
        let of: Vec<String> = (Predicate::TABLE.iter())
            .filter(|(.., on)| on.contains(&of))
            .map(|(_, _, written, _)| format!("`{var}.{written}`"))
            .collect();
        of.join(", ")
    }
}

/// Why a condition decides nothing: where, and what it should be.
pub(crate) type NotDecided = (TextRange, String);

impl Reflected<'_> {
    /// The value of condition `e`: `true`, `false`, `!`, `&&`, `||` and parentheses over
    /// `t.is_enum()`, `t.is_unit()`, `t.is_positional()`, and `t.variant_count()` or
    /// `t.field_count()` compared with an integer.
    pub(crate) fn condition(&self, e: &ast::Expr) -> Result<bool, NotDecided> {
        let node = e.syntax();
        let subs = e.sub_exprs();
        let op = ast::operator(node).map(|t| t.kind());
        let not = || {
            (
                node.text_range(),
                "an `if const` type decides by the template's type: `t.variant_count()` \
                 or `t.field_count()` compared with an integer, `t.is_enum()`, `t.is_unit()` and \
                 `t.is_positional()`, `true` and `false`, with `!`, `&&` and `||`"
                    .to_string(),
            )
        };
        if let Some(r) = self.count_compare(e) {
            return r;
        }
        match e {
            ast::Expr::Paren(_) => self.condition(subs.first().ok_or_else(not)?),
            ast::Expr::Literal(_) => match node.tokens().first().map(|t| t.kind()) {
                Some(K::TRUE_KW) => Ok(true),
                Some(K::FALSE_KW) => Ok(false),
                _ => Err(not()),
            },
            ast::Expr::Prefix(_) if op == Some(K::BANG) => {
                Ok(!self.condition(subs.first().ok_or_else(not)?)?)
            }
            ast::Expr::Bin(_) if matches!(op, Some(K::AMP_AMP | K::PIPE_PIPE)) => {
                let [a, b] = subs.as_slice() else {
                    return Err(not());
                };
                let (a, b) = (self.condition(a)?, self.condition(b)?);
                Ok(if op == Some(K::AMP_AMP) {
                    a && b
                } else {
                    a || b
                })
            }
            ast::Expr::MethodCall(_) => self.shape(e).unwrap_or_else(|| Err(not())),
            _ => Err(not()),
        }
    }

    /// `t.is_enum()`, `t.is_unit()` or `t.is_positional()`: `None` if `e` is none of them.
    pub(crate) fn shape(&self, e: &ast::Expr) -> Option<Result<bool, NotDecided>> {
        let method = self.method_of_t(e)?;
        let adt = match self.ty {
            Ty::Adt(a, ..) => Some(&self.tree.adts[*a as usize]),
            _ => None,
        };
        let is_enum = adt.is_some_and(|a| a.is_enum);
        let fields = adt.filter(|a| !a.is_enum).map(|a| &a.variants[0]);
        Some(Ok(match Predicate::named(&method, Subject::Type)? {
            Predicate::IsEnum => is_enum,
            Predicate::IsUnit => fields.is_some_and(|v| v.fields.is_empty()),
            Predicate::IsPositional => {
                fields.is_some_and(|v| !v.fields.is_empty() && v.shape != Shape::Named)
            }
            _ => return None,
        }))
    }

    /// `t.variant_count()` or `t.field_count()` compared with an integer by `==`, `!=`, `<`,
    /// `<=`, `>` or `>=`, on either side: `None` if `e` is not such a comparison. An error for
    /// a type that has no such number.
    pub(crate) fn count_compare(&self, e: &ast::Expr) -> Option<Result<bool, NotDecided>> {
        compare_count(e, |x| {
            let method = self.method_of_t(x)?;
            let adt = match self.ty {
                Ty::Adt(a, ..) => Some(&self.tree.adts[*a as usize]),
                _ => None,
            };
            let count = match (method.as_str(), adt, self.ty) {
                ("variant_count", Some(a), _) if a.is_enum => Ok(a.variants.len()),
                ("field_count", Some(a), _) if !a.is_enum => Ok(a.variants[0].fields.len()),
                ("field_count", None, Ty::Tuple(elems)) => Ok(elems.len()),
                ("variant_count", ..) => Err(format!(
                    "`{}.variant_count()` is an enum's number of variants, and `{}` is no enum",
                    self.var, self.ty
                )),
                ("field_count", ..) => Err(format!(
                    "`{}.field_count()` is a struct's number of fields, or a tuple's of \
                     elements, and `{}` is neither: a variant `v` of an enum has \
                     `v.field_count()`",
                    self.var, self.ty
                )),
                _ => return None,
            };
            Some(count.map(|n| n as i128))
        })
    }

    /// The name of the method `e` calls on `t` with no arguments, if it is such a call.
    fn method_of_t(&self, e: &ast::Expr) -> Option<String> {
        let ast::Expr::MethodCall(_) = e else {
            return None;
        };
        let receiver = e.sub_exprs().into_iter().next()?;
        if receiver.syntax().kind() != K::PATH_EXPR || receiver.syntax().text().trim() != self.var {
            return None;
        }
        let args = e.syntax().child(K::ARG_LIST)?;
        if args.children().next().is_some() {
            return None;
        }
        Some(ast::member_name(e.syntax())?.text().to_string())
    }
}

/// A count compared with an integer literal by `==`, `!=`, `<`, `<=`, `>` or `>=`, on either
/// side, for `count` what says whether an expression is a count, and which: `None` if `e` is
/// not such a comparison, and an error where the count is of something that has none.
pub(crate) fn compare_count(
    e: &ast::Expr,
    count: impl Fn(&ast::Expr) -> Option<Result<i128, String>>,
) -> Option<Result<bool, NotDecided>> {
    if !matches!(e, ast::Expr::Bin(_) | ast::Expr::CompareChain(_)) {
        return None;
    }
    let op = ast::operator(e.syntax())?.kind();
    if !matches!(
        op,
        K::EQ_EQ | K::BANG_EQ | K::LT | K::LT_EQ | K::GT | K::GT_EQ
    ) {
        return None;
    }
    let [a, b] = e.sub_exprs().try_into().ok()?;
    let (count_left, found, n) = match (count(&a), count(&b)) {
        (Some(c), None) => (true, c, integer(&b)?),
        (None, Some(c)) => (false, c, integer(&a)?),
        _ => return None,
    };
    let found = match found {
        Ok(c) => c,
        Err(why) => return Some(Err((e.syntax().text_range(), why))),
    };
    let (x, y) = if count_left { (found, n) } else { (n, found) };
    Some(Ok(match op {
        K::EQ_EQ => x == y,
        K::BANG_EQ => x != y,
        K::LT => x < y,
        K::LT_EQ => x <= y,
        K::GT => x > y,
        _ => x >= y,
    }))
}

/// The value of integer literal `e` (`8`, `1_000`, `-1`).
fn integer(e: &ast::Expr) -> Option<i128> {
    let text: String = e
        .syntax()
        .text()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    match e {
        ast::Expr::Literal(_) | ast::Expr::Prefix(_) => text.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Predicate, Subject};

    /// A predicate is found by its name only on what it is asked of, and a diagnostic lists
    /// those of one subject.
    #[test]
    fn a_predicate_is_of_what_it_is_asked_of() {
        assert_eq!(
            Predicate::named("is_pub", Subject::Field),
            Some(Predicate::IsPub)
        );
        assert_eq!(Predicate::named("is_pub", Subject::Type), None);
        assert_eq!(
            Predicate::listed("v", Subject::Variant),
            "`v.is_unit()`, `v.is_positional()`, `v.has_attr(\"k\")`, `v.is_default()`"
        );
    }
}
