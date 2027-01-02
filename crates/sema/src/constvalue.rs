//! The values of const arguments of types other than `int` (`generic.const.5`), folded from their
//! syntax as an `int` const's are ([`crate::constfold`]): literals, struct literals, variants, and
//! the const items that hold such values. A const item whose initialiser is code was run before
//! the program was collected ([`ran`]).

use crate::{AdtId, FnId, ModuleId};
use moddil_cast::Fit;
use std::sync::Arc;

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::target::ConfigValue;
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::constfold::Name;
use crate::items::{Def, ItemTree, Shape};
use crate::ty::{AdtValue, ConstValue, Ty};

/// What the names in a value stand for.
pub(crate) trait Consts {
    /// An `int` const item's value, or a call's, as [`crate::constfold::Names`] gives it.
    fn int(&mut self, name: Name<'_>) -> Option<Result<i64, String>>;
    /// The value of const item `f`, if it holds one of another type a const parameter may have.
    fn item(&mut self, f: FnId) -> Option<Result<ConstValue, String>>;
    /// The value of the call at `range`, if it was evaluated before the program was collected.
    fn call(&mut self, range: TextRange) -> Option<Result<crate::Evaluated, String>>;
}

/// `config.NAME` as `e` names it at `at` (`comptime.config.3`), if it is that.
fn configured(e: &ast::Expr, at: At<'_>) -> Option<Result<ConfigValue, String>> {
    let name = moddil_syntax::target::config(e)?;
    crate::resolve::config_value(at.tree, at.module, &name)
}

/// The type a call of function `f` gives, if it is a value's other than an `int`.
fn call_ty(tree: &ItemTree, f: FnId) -> Option<Ty> {
    let ret = &tree.fns[f].ret;
    (*ret != Ty::Int && valued(tree, ret, &mut Vec::new()).is_ok()).then(|| ret.clone())
}

/// Where a value is folded: the tree and the module its names are looked up in.
#[derive(Clone, Copy)]
pub(crate) struct At<'a> {
    pub tree: &'a ItemTree,
    pub module: ModuleId,
}

/// The type a const parameter's value may have (`generic.const.5`): `int` (as a field), `bool`,
/// `char`, `&str`, or a struct or enum without type parameters whose fields all are; else why
/// not. `seen` are the structs and enums being looked into.
pub(crate) fn valued(tree: &ItemTree, ty: &Ty, seen: &mut Vec<AdtId>) -> Result<(), String> {
    match ty {
        Ty::Int | Ty::Bool | Ty::Char | Ty::Error => Ok(()),
        Ty::Ref(false, t) if **t == Ty::Str => Ok(()),
        Ty::Adt(a, name, args) => {
            let def = &tree.adts[*a];
            if !args.is_empty() || !def.generics.params.is_empty() {
                return Err(format!("`{name}` has type parameters"));
            }
            if seen.contains(a) {
                return Ok(());
            }
            seen.push(*a);
            for (k, v) in def.variants.iter().enumerate() {
                for f in &v.fields {
                    valued(tree, &f.ty, seen).map_err(|why| {
                        format!(
                            "the field `{}` of `{}` is a `{}`: {why}",
                            f.name,
                            def.path(k.fit::<u32>()),
                            f.ty
                        )
                    })?;
                }
            }
            seen.pop();
            Ok(())
        }
        _ => Err(format!(
            "a `{ty}` is not an `int`, `bool`, `char`, `&str`, or a struct or enum made of them"
        )),
    }
}

/// Whether `e` is written as a value of a type other than `int` rather than as a length: a
/// string, character or `bool` literal, a struct literal, a variant or a struct named or called,
/// or a const item holding such a value.
pub(crate) fn is_value(e: &ast::Expr, at: At<'_>, c: &mut dyn Consts) -> bool {
    let node = e.syntax();
    match e {
        ast::Expr::Paren(_) => node
            .children()
            .find_map(ast::Expr::cast)
            .is_some_and(|e| is_value(&e, at, c)),
        ast::Expr::Block(_) => tail(node).is_ok_and(|e| is_value(&e, at, c)),
        ast::Expr::Literal(_) => node
            .child_tokens()
            .any(|t| matches!(t.kind(), K::STRING | K::CHAR | K::TRUE_KW | K::FALSE_KW)),
        ast::Expr::StructLit(_) => true,
        ast::Expr::Field(_) => {
            matches!(configured(e, at), Some(Ok(v)) if !matches!(v, ConfigValue::Int(_)))
        }
        ast::Expr::Call(_) => callee(node).is_some_and(|segs| match named(&segs, at) {
            Some(Named::Variant(..) | Named::Struct(_)) => true,
            // A function's call that was run for its value.
            Some(Named::Const(f)) => {
                call_ty(at.tree, f).is_some() && c.call(node.text_range()).is_some()
            }
            None => false,
        }),
        ast::Expr::Path(_) => match named(&expr_segments(node), at) {
            Some(Named::Variant(..) | Named::Struct(_)) => true,
            Some(Named::Const(f)) => c.item(f).is_some(),
            None => false,
        },
        _ => false,
    }
}

/// The value expression `e` gives, of type `want` if that is known (`generic.const.5`).
pub(crate) fn value(
    e: &ast::Expr,
    want: Option<&Ty>,
    at: At<'_>,
    c: &mut dyn Consts,
) -> Result<ConstValue, String> {
    let v = value_of(e, want, at, c)?;
    match want {
        Some(t) if *t != Ty::Error && v.ty() != *t => {
            Err(format!("`{v}` is of type `{}`, not `{t}`", v.ty()))
        }
        _ => Ok(v),
    }
}

fn value_of(
    e: &ast::Expr,
    want: Option<&Ty>,
    at: At<'_>,
    c: &mut dyn Consts,
) -> Result<ConstValue, String> {
    let node = e.syntax();
    let other_literal = matches!(e, ast::Expr::Literal(_))
        && node
            .child_tokens()
            .any(|t| matches!(t.kind(), K::STRING | K::CHAR | K::TRUE_KW | K::FALSE_KW));
    if want == Some(&Ty::Int) && !other_literal {
        return crate::constfold::fold(e, &mut |n| c.int(n)).map(ConstValue::Int);
    }
    match e {
        ast::Expr::Paren(_) => value(&only(node)?, want, at, c),
        ast::Expr::Block(_) => value(&tail(node)?, want, at, c),
        ast::Expr::Literal(_) => {
            let tok = node
                .child_tokens()
                .find(|t| matches!(t.kind(), K::STRING | K::CHAR | K::TRUE_KW | K::FALSE_KW))
                .ok_or("an integer here is a length, not a value")?;
            match tok.kind() {
                K::TRUE_KW => Ok(ConstValue::Bool(true)),
                K::FALSE_KW => Ok(ConstValue::Bool(false)),
                K::CHAR => crate::lower::text::char_value(tok.text()).map(ConstValue::Char),
                _ => {
                    crate::lower::text::string_value(tok.text()).map(|s| ConstValue::Str(s.into()))
                }
            }
        }
        ast::Expr::Path(_) => {
            let segs = expr_segments(node);
            match named(&segs, at) {
                Some(Named::Variant(a, v)) => build(at, a, v, Shape::Unit, Vec::new(), c),
                Some(Named::Struct(a)) => build(at, a, 0, Shape::Unit, Vec::new(), c),
                Some(Named::Const(f)) => c.item(f).unwrap_or_else(|| {
                    Err(format!(
                        "`{}` holds no value a const parameter may have",
                        segs.join("::")
                    ))
                }),
                None => Err(format!(
                    "`{}` is not a const, a variant or a struct",
                    segs.join("::")
                )),
            }
        }
        ast::Expr::Field(_) if let Some(v) = configured(e, at) => v.map(|v| match v {
            ConfigValue::Bool(b) => ConstValue::Bool(b),
            ConfigValue::Int(n) => ConstValue::Int(n),
            ConfigValue::Str(s) => ConstValue::Str(s.as_str().into()),
        }),
        ast::Expr::StructLit(_) => {
            let segs = node
                .child(K::PATH)
                .and_then(|p| crate::resolve::path_segments(&p))
                .map(|s| s.into_iter().map(|s| s.name).collect::<Vec<_>>())
                .unwrap_or_default();
            let (a, v) = match named(&segs, at) {
                Some(Named::Variant(a, v)) => (a, v),
                Some(Named::Struct(a)) => (a, 0),
                _ => {
                    return Err(format!(
                        "`{}` is not a struct or a variant",
                        segs.join("::")
                    ));
                }
            };
            let mut fields = Vec::new();
            for init in node.children() {
                match init.kind() {
                    K::FIELD_INIT => {
                        let name = ast::member_name(&init).ok_or("a field's name")?;
                        let value = init
                            .children()
                            .find_map(ast::Expr::cast)
                            .ok_or_else(|| format!("the field `{}` has no value", name.text()))?;
                        fields.push((name.text().to_string(), value));
                    }
                    K::SPREAD | K::REFLECTED_FIELD_INIT | K::INLINE_FOR_FIELDS => {
                        return Err("each field is written out".to_string());
                    }
                    _ => {}
                }
            }
            build(at, a, v, Shape::Named, fields, c)
        }
        ast::Expr::Call(_) => {
            let segs = callee(node).ok_or("only a variant or a struct is called here")?;
            let (a, v) = match named(&segs, at) {
                Some(Named::Variant(a, v)) => (a, v),
                Some(Named::Struct(a)) => (a, 0),
                Some(Named::Const(f)) => {
                    let (Some(ty), Some(v)) = (call_ty(at.tree, f), c.call(node.text_range()))
                    else {
                        return Err("a call that gives such a value is all of a const \
                                    argument (`at::<{ made() }>()`), or a const item's \
                                    initialiser (`const P: Point = made();`)"
                            .to_string());
                    };
                    return v
                        .and_then(|v| ran(at.tree, &ty, &v))
                        .map_err(|why| format!("`{}`: {why}", node.text().to_string().trim()));
                }
                None => {
                    return Err(format!(
                        "`{}` is not a struct or a variant",
                        segs.join("::")
                    ));
                }
            };
            let mut fields = Vec::new();
            for (k, arg) in node
                .child(K::ARG_LIST)
                .map(|l| {
                    l.children()
                        .filter(|a| a.kind() == K::ARG)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
                .into_iter()
                .enumerate()
            {
                if arg.token(K::COLON).is_some() {
                    return Err("a field is given by its position here".to_string());
                }
                fields.push((k.to_string(), only(&arg)?));
            }
            build(at, a, v, Shape::Tuple, fields, c)
        }
        _ => Err(
            "only literals, struct literals, variants and const items make a value here"
                .to_string(),
        ),
    }
}

/// A struct's or variant's value, `shape` as written, its fields' values from `fields`.
fn build(
    at: At<'_>,
    a: AdtId,
    v: u32,
    shape: Shape,
    fields: Vec<(String, ast::Expr)>,
    c: &mut dyn Consts,
) -> Result<ConstValue, String> {
    let def = &at.tree.adts[a];
    let variant = &def.variants[v as usize];
    let path = def.path(v);
    if !def.generics.params.is_empty() {
        return Err(format!("`{}` has type parameters", def.name));
    }
    if variant.shape != shape && !(shape == Shape::Unit && variant.fields.is_empty()) {
        return Err(match variant.shape {
            Shape::Named => format!("`{path}` is written with its fields' names: `{path} {{ … }}`"),
            Shape::Tuple => format!("`{path}` is written with its fields: `{path}(…)`"),
            Shape::Unit => format!("`{path}` has no fields"),
        });
    }
    let mut values: Vec<Option<ConstValue>> = vec![None; variant.fields.len()];
    for (name, e) in fields {
        let Some(k) = variant.fields.iter().position(|f| f.name == name) else {
            return Err(match shape {
                Shape::Tuple => format!("`{path}` has {} fields", variant.fields.len()),
                _ => format!("`{path}` has no field `{name}`"),
            });
        };
        if values[k].is_some() {
            return Err(format!("the field `{name}` is given twice"));
        }
        let ty = &variant.fields[k].ty;
        valued(at.tree, ty, &mut vec![a])
            .map_err(|why| format!("the field `{name}` of `{path}` is a `{ty}`: {why}"))?;
        values[k] = Some(value(&e, Some(ty), at, c).map_err(|why| format!("`{name}`: {why}"))?);
    }
    let mut out = Vec::new();
    for (f, v) in variant.fields.iter().zip(values) {
        let v = v.ok_or_else(|| format!("the field `{}` of `{path}` is not given", f.name))?;
        out.push((Arc::<str>::from(f.name.as_str()), v));
    }
    Ok(ConstValue::Adt(Arc::new(AdtValue {
        adt: a,
        name: def.name.as_str().into(),
        variant: v,
        variant_name: def.is_enum.then(|| variant.name.as_str().into()),
        positional: variant.shape == Shape::Tuple,
        fields: out,
    })))
}

/// The value of type `ty` that running a const item's code gave, `ran` (`generic.const.5`).
pub(crate) fn ran(tree: &ItemTree, ty: &Ty, ran: &crate::Evaluated) -> Result<ConstValue, String> {
    use crate::Evaluated as E;
    let not = || format!("its value is not a `{ty}`");
    match (ty, ran) {
        (Ty::Int, E::Int(n)) => Ok(ConstValue::Int(*n)),
        (Ty::Bool, E::Bool(b)) => Ok(ConstValue::Bool(*b)),
        (Ty::Char, E::Char(c)) => Ok(ConstValue::Char(*c)),
        (Ty::Ref(false, t), E::Str(s)) if **t == Ty::Str => Ok(ConstValue::Str(s.as_str().into())),
        (Ty::Adt(a, ..), E::Adt(v, fields)) => {
            let def = &tree.adts[*a];
            let variant = def.variants.get(*v as usize).ok_or_else(not)?;
            if variant.fields.len() != fields.len() {
                return Err(not());
            }
            let mut out = Vec::new();
            for (f, value) in variant.fields.iter().zip(fields) {
                out.push((
                    Arc::<str>::from(f.name.as_str()),
                    self::ran(tree, &f.ty, value)?,
                ));
            }
            Ok(ConstValue::Adt(Arc::new(AdtValue {
                adt: *a,
                name: def.name.as_str().into(),
                variant: *v,
                variant_name: def.is_enum.then(|| variant.name.as_str().into()),
                positional: variant.shape == Shape::Tuple,
                fields: out,
            })))
        }
        _ => Err(not()),
    }
}

/// What a path in a value names.
pub(crate) enum Named {
    /// An enum's variant.
    Variant(AdtId, u32),
    /// A struct.
    Struct(AdtId),
    /// A const item, by its function's index.
    Const(FnId),
}

/// What path `segs` names in a value, if it is something a value may name.
pub(crate) fn named(segs: &[String], at: At<'_>) -> Option<Named> {
    if segs.is_empty() {
        return None;
    }
    let names: Vec<&str> = segs.iter().map(String::as_str).collect();
    match at.tree.path(at.module, &names) {
        Ok((Def::Variant(a, v), n)) if n == segs.len() => Some(Named::Variant(a, v)),
        Ok((Def::Adt(a), n)) if n == segs.len() && !at.tree.adts[a].is_enum => {
            Some(Named::Struct(a))
        }
        Ok((Def::Adt(a), n)) if n + 1 == segs.len() => {
            let last = segs.last()?;
            let v = at.tree.adts[a]
                .variants
                .iter()
                .position(|x| x.name == *last)?;
            Some(Named::Variant(a, v.fit::<u32>()))
        }
        Ok((Def::Fn(f), n)) if n == segs.len() => Some(Named::Const(f)),
        _ => None,
    }
}

/// The names of a path expression's segments.
fn expr_segments(node: &SyntaxNode) -> Vec<String> {
    node.descendants()
        .into_iter()
        .filter(|n| n.kind() == K::PATH_SEGMENT)
        .filter_map(|s| s.token(K::IDENT).map(|t| t.text().to_string()))
        .collect()
}

/// The path a call's callee is, if it is one.
fn callee(call: &SyntaxNode) -> Option<Vec<String>> {
    match call.children().find_map(ast::Expr::cast)? {
        ast::Expr::Path(p) => Some(expr_segments(&p)),
        _ => None,
    }
}

/// The value of a block that is only its value.
fn tail(block: &SyntaxNode) -> Result<ast::Expr, String> {
    let stmts = ast::Block::cast(block.clone()).map_or(0, |b| b.stmts().len());
    match block.children().filter_map(ast::Expr::cast).last() {
        Some(e) if stmts == 0 => Ok(e),
        _ => Err("a block whose only part is its value".to_string()),
    }
}

fn only(node: &SyntaxNode) -> Result<ast::Expr, String> {
    node.children()
        .find_map(ast::Expr::cast)
        .ok_or_else(|| "an expression".to_string())
}
