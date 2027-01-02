//! Const expressions in types (`generic.const.3`): an array's length or a const argument
//! written as an `int` const item's name, or as arithmetic on literals and such names, folded
//! from the syntax when the program is collected, before any body is checked. A call in one
//! (`generic.const.4`) was evaluated before that, and has its value.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode};

use moddil_syntax::target::config;

use crate::{LenOpKind, Ty};

/// What folds, for a message about an expression that does not.
const ONLY: &str = "only literals, `int` consts, `const fn` calls, the configuration's numbers \
                    and arithmetic fold in a type";

/// A name in a const expression, or a call, by its range in its file.
#[derive(Clone, Copy)]
pub(crate) enum Name<'a> {
    Path(&'a [String]),
    Call(moddil_syntax::TextRange),
    /// `config.NAME` (`comptime.config.3`).
    Config(&'a str),
}

/// What a name in a const expression stands for: a const item's value, if it is one whose
/// value folds, `None` if it is not; and a call's value, if it was evaluated.
pub(crate) type Names<'a> = dyn FnMut(Name<'_>) -> Option<Result<i64, String>> + 'a;

/// The value of const expression `e`, or why it has none: a literal, a const item's name,
/// `-e`, `(e)`, `{ e }`, and `+ - * / % << >> & | ^` on them, without overflow; and a call of a
/// `const fn` (`generic.const.4`).
pub(crate) fn fold(e: &ast::Expr, names: &mut Names<'_>) -> Result<i64, String> {
    let node = e.syntax();
    match e {
        ast::Expr::Literal(_) => {
            let tok = node
                .child_tokens()
                .find(|t| t.kind() == K::INTEGER)
                .ok_or("only an integer is a length")?;
            ast::int_value(tok.text())
                .and_then(|v| i64::try_from(v).ok())
                .ok_or_else(|| "this does not fit in `int`".to_string())
        }
        ast::Expr::Paren(_) => fold(&only(node)?, names),
        ast::Expr::Block(_) => fold_block(node, names),
        ast::Expr::Path(_) => {
            let segs: Vec<String> = node
                .descendants_of(|k| k == K::PATH_SEGMENT)
                .into_iter()
                .filter_map(|s| s.token(K::IDENT).map(|t| t.text().to_string()))
                .collect();
            names(Name::Path(&segs))
                .unwrap_or_else(|| Err(format!("`{}` is not an `int` const", segs.join("::"))))
        }
        ast::Expr::Field(_) if let Some(name) = config(e) => {
            names(Name::Config(&name)).unwrap_or_else(|| Err(ONLY.to_string()))
        }
        // A call, evaluated before the program was collected (`generic.const.4`).
        ast::Expr::Call(_) | ast::Expr::MethodCall(_) => names(Name::Call(node.text_range()))
            .unwrap_or_else(|| Err("a call here is not evaluated when compiling".to_string()))
            .map_err(|why| format!("`{}`: {why}", node.text().to_string().trim())),
        ast::Expr::Prefix(_) if ast::operator(node).is_some_and(|t| t.kind() == K::MINUS) => {
            fold(&only(node)?, names)?
                .checked_neg()
                .ok_or_else(overflow)
        }
        ast::Expr::Bin(_) => {
            let parts = e.sub_exprs();
            let [l, r] = parts.as_slice() else {
                return Err("an operation of two values".to_string());
            };
            let op = ast::operator(node).map(|t| t.kind()).ok_or("an operator")?;
            let (a, b) = (fold(l, names)?, fold(r, names)?);
            let v = match op {
                K::PLUS => a.checked_add(b),
                K::MINUS => a.checked_sub(b),
                K::STAR => a.checked_mul(b),
                K::SLASH => a.checked_div(b),
                K::PERCENT => a.checked_rem(b),
                K::LT_LT => LenOpKind::Shl.apply(a, b),
                K::GT_GT => u32::try_from(b).ok().and_then(|b| a.checked_shr(b)),
                K::AMP => Some(a & b),
                K::PIPE => Some(a | b),
                K::CARET => Some(a ^ b),
                _ => return Err("only `+ - * / % << >> & | ^` fold in a type".to_string()),
            };
            v.ok_or_else(overflow)
        }
        _ => Err(ONLY.to_string()),
    }
}

/// `{ e }`, a block whose only part is its value.
fn fold_block(block: &SyntaxNode, names: &mut Names<'_>) -> Result<i64, String> {
    let b = if block.kind() == K::BLOCK {
        block.clone()
    } else {
        block.child(K::BLOCK).unwrap_or_else(|| block.clone())
    };
    let stmts = ast::Block::cast(b.clone()).map_or(0, |b| b.stmts().len());
    match b.children().filter_map(ast::Expr::cast).last() {
        Some(e) if stmts == 0 => fold(&e, names),
        _ => Err("a block whose only part is its value".to_string()),
    }
}

fn overflow() -> String {
    "this overflows `int`, or divides by zero".to_string()
}

fn only(node: &SyntaxNode) -> Result<ast::Expr, String> {
    node.children()
        .find_map(ast::Expr::cast)
        .ok_or_else(|| "an expression".to_string())
}

/// What a name in a length stands for, if it is a const parameter: its [`Ty::Param`].
pub(crate) type Params<'a> = dyn Fn(&str) -> Option<Ty> + 'a;

/// The length const expression `e` gives, where it may name const parameters
/// (`generic.const.3`): a [`Ty::Len`] if it names none, else a normal form of `+`, `-` and an
/// integer times them ([`Ty::len_sum`]), with the other operations on a parameter kept as
/// they are written ([`Ty::len_op`]).
pub(crate) fn fold_len(
    e: &ast::Expr,
    names: &mut Names<'_>,
    params: &Params<'_>,
) -> Result<Ty, String> {
    let node = e.syntax();
    let sum = |terms: Vec<(Ty, i64)>| match Ty::len_sum(0, terms) {
        Ty::Error => Err(overflow()),
        t => Ok(t),
    };
    match e {
        ast::Expr::Paren(_) => fold_len(&only(node)?, names, params),
        ast::Expr::Block(_) => fold_len_block(node, names, params),
        ast::Expr::Path(_) => {
            let segs: Vec<String> = node
                .descendants_of(|k| k == K::PATH_SEGMENT)
                .into_iter()
                .filter_map(|s| s.token(K::IDENT).map(|t| t.text().to_string()))
                .collect();
            if let [one] = segs.as_slice()
                && let Some(p) = params(one)
            {
                return Ok(p);
            }
            fold(e, names).map(Ty::Len)
        }
        ast::Expr::Prefix(_) if ast::operator(node).is_some_and(|t| t.kind() == K::MINUS) => {
            sum(vec![(fold_len(&only(node)?, names, params)?, -1)])
        }
        ast::Expr::Bin(_) => {
            let parts = e.sub_exprs();
            let [l, r] = parts.as_slice() else {
                return Err("an operation of two values".to_string());
            };
            let op = ast::operator(node).map(|t| t.kind()).ok_or("an operator")?;
            let (a, b) = (fold_len(l, names, params)?, fold_len(r, names, params)?);
            match (op, &a, &b) {
                (_, Ty::Len(_), Ty::Len(_)) => fold(e, names).map(Ty::Len),
                (K::PLUS, ..) => sum(vec![(a, 1), (b, 1)]),
                (K::MINUS, ..) => sum(vec![(a, 1), (b, -1)]),
                _ => {
                    let op = match op {
                        K::STAR => LenOpKind::Mul,
                        K::SLASH => LenOpKind::Div,
                        K::PERCENT => LenOpKind::Rem,
                        K::LT_LT => LenOpKind::Shl,
                        K::GT_GT => LenOpKind::Shr,
                        K::AMP => LenOpKind::And,
                        K::PIPE => LenOpKind::Or,
                        K::CARET => LenOpKind::Xor,
                        _ => {
                            return Err("only `+ - * / % << >> & | ^` fold in a type".to_string());
                        }
                    };
                    match Ty::len_op(op, a, b) {
                        Ty::Error => Err(overflow()),
                        t => Ok(t),
                    }
                }
            }
        }
        _ => fold(e, names).map(Ty::Len),
    }
}

/// As [`fold_block`], for [`fold_len`].
pub(crate) fn fold_len_block(
    block: &SyntaxNode,
    names: &mut Names<'_>,
    params: &Params<'_>,
) -> Result<Ty, String> {
    let b = if block.kind() == K::BLOCK {
        block.clone()
    } else {
        block.child(K::BLOCK).unwrap_or_else(|| block.clone())
    };
    let stmts = ast::Block::cast(b.clone()).map_or(0, |b| b.stmts().len());
    match b.children().filter_map(ast::Expr::cast).last() {
        Some(e) if stmts == 0 => fold_len(&e, names, params),
        _ => Err("a block whose only part is its value".to_string()),
    }
}
