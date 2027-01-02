//! Resolving the types written in source: paths, generic arguments, associated types and
//! bounds, against a [`Scope`] that says what the names in a type refer to.
//!
//! Collecting signatures and lowering bodies both use it.

use crate::items::{LangTrait, LangType};
use moddil_cast::Fit;
use std::sync::Arc;

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::target::ConfigValue;
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::items::{Def, GenericParam, ItemTree, Pred};
use crate::modules::PathError;
use crate::traits::elaborate;
use crate::ty::{AssocTy, ConstValue, TraitRef};
use crate::units::{UnitAtom, UnitTy};
use crate::{AdtId, Code, Diagnostic, FnId, ModuleId, ParamId, TraitId, Ty, TypeId};

/// One segment of a path: its name, where it is, and its generic arguments (`Vec::<int>`).
#[derive(Clone, Debug)]
pub(crate) struct Segment {
    pub name: String,
    pub range: TextRange,
    pub args: Option<SyntaxNode>,
}

/// The segments of the `PATH` node `path`, with the generic arguments written on each (inside the
/// segment in types, after `::` in expressions). `None` for a qualified path (`<T as Tr>::X`).
pub(crate) fn path_segments(path: &SyntaxNode) -> Option<Vec<Segment>> {
    let mut out: Vec<Segment> = Vec::new();
    for c in path.children() {
        match c.kind() {
            K::QUALIFIED_PATH => return None,
            K::PATH_SEGMENT => {
                // A keyword is a name here too (`Default::default`).
                let tok = c
                    .child_tokens()
                    .find(|t| t.kind() == K::IDENT || t.kind().is_keyword());
                out.push(Segment {
                    name: tok
                        .as_ref()
                        .map(|t| t.text().to_string())
                        .unwrap_or_default(),
                    range: tok.map_or_else(|| c.text_range(), |t| t.text_range()),
                    args: c.child(K::GENERIC_ARGS),
                });
            }
            K::GENERIC_ARGS => {
                if let Some(last) = out.last_mut() {
                    last.args = Some(c);
                }
            }
            _ => {}
        }
    }
    Some(out)
}

/// What the names in a type refer to.
#[derive(Clone)]
pub(crate) struct Scope<'a> {
    pub tree: &'a ItemTree,
    /// The type parameters in scope.
    pub params: &'a [GenericParam],
    /// The bounds in scope, for `T::Name`.
    pub preds: &'a [Pred],
    /// The `impl Trait` types written in a function's parameters, and the type parameter each
    /// stands for.
    pub impls: &'a [(TextRange, usize)],
    /// What `Self` is.
    pub self_ty: Option<Ty>,
    /// What `Self` is in a trait's default type argument (`generic.default.1`), if not
    /// `self_ty`: what a bound bounds (`T: Add` is `T: Add<T>`), or what an impl is for.
    pub default_self: Option<Ty>,
    /// Inside a trait: the trait, so `Self::Name` is its associated type.
    pub trait_ctx: Option<TraitId>,
    /// Inside an impl of a trait: the trait and the impl's associated types.
    pub impl_assoc: Option<(TraitRef, Vec<Option<Ty>>)>,
    /// Whether `_` and a generic struct or enum without arguments leave types to infer.
    pub holes: bool,
    /// The module whose names are in scope.
    pub module: ModuleId,
    /// Whether the text is derived source, not the module's file: its ranges are not the
    /// file's, so the calls in its lengths have no values (`generic.const.4`).
    pub derived: bool,
    /// In a template's method (`comptime.template.1`): the template's parameter's name, and the
    /// type it names.
    pub template: Option<(&'a str, &'a Ty)>,
    /// The types a template's block has named, each `const W: type = …;` in scope
    /// (`comptime.type.2`): the innermost last.
    pub named: Vec<(String, Ty)>,
    /// The first struct or enum of those being collected, while they are: each of their
    /// fields is checked where it is written ([`ItemTree::shows_view`]).
    pub collecting: usize,
}

impl<'a> Scope<'a> {
    /// Whether `cond`, an `if const` condition that chooses a type or items outside a
    /// template, holds for what the program is checked for: its target and its mod's
    /// configuration (`comptime.config.type.1`).
    fn setting_holds(&self, cond: &ast::Expr) -> Result<bool, (TextRange, String)> {
        setting_holds(self.tree, self.module, cond)
    }

    pub(crate) fn new(tree: &'a ItemTree) -> Self {
        Scope {
            tree,
            params: &[],
            preds: &[],
            impls: &[],
            self_ty: None,
            default_self: None,
            trait_ctx: None,
            impl_assoc: None,
            holes: false,
            module: ModuleId::PRELUDE,
            derived: false,
            template: None,
            named: Vec::new(),
            collecting: usize::MAX,
        }
    }

    /// The type `name` is bound to: one a template's block has named (`comptime.type.2`), or
    /// what the template's parameter names.
    pub(crate) fn bound(&self, name: &str) -> Option<&Ty> {
        self.named
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t)
            .or_else(|| self.template.filter(|(v, _)| *v == name).map(|(_, t)| t))
    }

    fn param(&self, name: &str) -> Option<Ty> {
        self.params
            .iter()
            .rposition(|p| p.name == name)
            .map(|i| Ty::Param(ParamId::new(i), name.into()))
    }
}

/// `base` with the unit `suffix` writes (`unit.type.1`): a number type, or a struct or enum, a
/// type parameter or a type to infer, may have one (E0229).
fn quantity_type(
    base: Ty,
    suffix: &SyntaxNode,
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Ty {
    let Some(unit) = resolve_unit(suffix, scope, diags) else {
        return Ty::Error;
    };
    match &base {
        Ty::Error => Ty::Error,
        Ty::Int | Ty::Num(_) | Ty::Adt(..) | Ty::Param(..) | Ty::Infer(_) | Ty::Quantity(..) => {
            Ty::quantity(base, unit)
        }
        t => {
            diags.push(Diagnostic::error(
                Code::E0229,
                range,
                format!("`{t}` is not a number, so it has no unit"),
            ));
            Ty::Error
        }
    }
}

/// The unit a unit expression writes (`m/s^2`, `U^2`; the `[…]` of a type or literal): its
/// units and unit parameters to their powers (`unit.type.2`).
pub(crate) fn resolve_unit(
    node: &SyntaxNode,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Option<UnitTy> {
    crate::collect::units::bad_exponents(node, diags);
    crate::collect::units::eval::<UnitTy>(node, &mut |a| {
        if a.kind() == K::LITERAL {
            diags.push(Diagnostic::error(
                Code::E0223,
                a.text_range(),
                "a unit's only number is `1`, as in `1/s`",
            ));
            return None;
        }
        let names = crate::collect::units::atom_path(a)?;
        if let [one] = names.as_slice()
            && let Some(i) = scope.params.iter().rposition(|p| p.name == *one)
        {
            if scope.params[i].unit {
                return Some(UnitTy::atom(UnitAtom::Param(
                    ParamId::new(i),
                    one.as_str().into(),
                )));
            }
            diags.push(Diagnostic::error(
                Code::E0223,
                a.text_range(),
                format!("`{one}` is a type parameter, not a unit"),
            ));
            return None;
        }
        let strs: Vec<&str> = names.iter().map(String::as_str).collect();
        let what = match scope.tree.path(scope.module, &strs) {
            Ok((Def::Unit(u), n)) if n == strs.len() => {
                let name = names.join("::");
                return Some(UnitTy::atom(UnitAtom::Named(u, name.as_str().into())));
            }
            Ok((Def::Dimension(_), n)) if n == strs.len() => format!(
                "`{}` is a dimension; a unit of it is written here",
                names.join("::")
            ),
            Err(PathError::Private(k, def)) => {
                let _ = k;
                diags.push(scope.tree.hidden(def, a.text_range()));
                return None;
            }
            _ => format!("there is no unit called `{}`", names.join("::")),
        };
        diags.push(Diagnostic::error(Code::E0223, a.text_range(), what));
        None
    })
}

pub(crate) fn hole() -> Ty {
    Ty::Infer(Ty::HOLE)
}

/// The types in `node`'s list of types (a `fn` type's parameters, a closure bound's), none if
/// it has no list.
fn type_list(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Vec<Ty> {
    node.child(K::TYPE_LIST)
        .map(|l| {
            l.children()
                .filter_map(ast::Type::cast)
                .map(|t| resolve_type(&t, scope, diags))
                .collect()
        })
        .unwrap_or_default()
}

/// The type written in `node` as its first: an array's element, what a borrow points to.
fn inner_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    match node.children().find_map(ast::Type::cast) {
        Some(t) => resolve_type(&t, scope, diags),
        None => Ty::Error,
    }
}

/// The type written as `t`.
pub(crate) fn resolve_type(t: &ast::Type, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let node = t.syntax();
    let range = node.text_range();
    match t {
        ast::Type::Path(_) => named_type(node, scope, diags),
        ast::Type::Array(_) => {
            let elem = inner_type(node, scope, diags);
            let len = match node.children().find_map(ast::Expr::cast) {
                Some(e) => array_len(&e, scope, diags),
                None => Ty::Error,
            };
            Ty::array(elem, len)
        }
        ast::Type::If(_) => chosen_type(node, scope, diags),
        ast::Type::Unit(_) => unit_argument(node, scope, diags),
        ast::Type::Slice(_) => slice_type(node, scope, diags),
        ast::Type::Tuple(_) => {
            let elements: Vec<Ty> = node
                .children()
                .filter_map(ast::Type::cast)
                .map(|t| resolve_type(&t, scope, diags))
                .collect();
            Ty::tuple(elements)
        }
        ast::Type::Ref(_) => borrow_type(node, scope, diags),
        // `*const T` and `*mut T` (`type.ptr.1`).
        ast::Type::Ptr(_) => {
            let mutable = node.token(K::MUT_KW).is_some();
            Ty::Ptr(mutable, Arc::new(inner_type(node, scope, diags)))
        }
        ast::Type::Fn(_) => fn_ptr_type(node, scope, diags),
        ast::Type::Paren(_) => inner_type(node, scope, diags),
        ast::Type::Never(_) => Ty::Never,
        ast::Type::ErrorSet(_) => error_set_type(node, scope, diags),
        ast::Type::TypeType(_) => {
            diags.push(Diagnostic::error(
                Code::E1006,
                range,
                "`type` is the type of a derive function's parameter only \
                 (`const fn f(t: type) -> Impl<Tr>`)",
            ));
            Ty::Error
        }
        // `impl Fn() with E` and `dyn Fn() with E`: the effects are its closure bound's
        // (`expr.closure.effects.2`), which `bounds` reads.
        ast::Type::Effect(_)
            if let Some(inner @ (ast::Type::Impl(_) | ast::Type::Dyn(_))) =
                node.children().find_map(ast::Type::cast) =>
        {
            resolve_type(&inner, scope, diags)
        }
        ast::Type::Impl(_) => match scope.impls.iter().find(|(r, _)| *r == range) {
            Some(&(_, i)) => Ty::Param(ParamId::new(i), scope.params[i].name.as_str().into()),
            None => {
                diags.push(Diagnostic::unsupported(
                    range,
                    "`impl Trait` other than as a parameter's type",
                ));
                Ty::Error
            }
        },
        ast::Type::Dyn(_) => {
            diags.push(Diagnostic::error(
                Code::E0605,
                range,
                "`dyn Trait` has no size of its own, so it is used behind a borrow: `&dyn Trait`",
            ));
            Ty::Error
        }
        // `(u32 where self >= 1)`: the hidden `type` item the expansion made of it
        // (`refine.inline.1`).
        ast::Type::Refined(_) => {
            if let Some((at, why)) = crate::derive::inline_refinement_refused(t.syntax()) {
                diags.push(Diagnostic::error(Code::E0102, at, why));
                return Ty::Error;
            }
            let name = crate::derive::inline_refinement_name(range);
            match scope.tree.lookup(scope.module, &name) {
                Some(Def::Type(t)) => type_of_item(scope.tree, t),
                _ => {
                    diags.push(Diagnostic::unsupported(range, "this refinement, here,"));
                    Ty::Error
                }
            }
        }
        ast::Type::Infer(_) if scope.holes => hole(),
        ast::Type::Infer(_) => {
            diags.push(Diagnostic::error(
                Code::E0102,
                range,
                "`_` stands for a type to infer, which a signature must write out",
            ));
            Ty::Error
        }
        _ => {
            diags.push(Diagnostic::unsupported(range, "this type"));
            Ty::Error
        }
    }
}

/// The type a path names, with its unit if it has one.
fn named_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let range = node.text_range();
    let Some(path) = node.child(K::PATH) else {
        return Ty::Error;
    };
    let t = match path_segments(&path) {
        Some(segs) => path_type(&segs, range, scope, diags),
        None => qualified_type(&path, scope, diags),
    };
    if t == Ty::Str && !behind_borrow(node) {
        diags.push(Diagnostic::error(
            Code::E0901,
            range,
            "`str` has no size of its own, so it is used behind a borrow: `&str`",
        ));
        return Ty::Error;
    }
    // A const parameter is a length, not a type, but for the argument of another one.
    if let Ty::Param(i, name) = &t
        && scope.params.get(i.index()).is_some_and(|p| p.konst)
        && node.parent().is_none_or(|p| p.kind() != K::TYPE_ARG)
    {
        diags.push(Diagnostic::error(
            Code::E0102,
            range,
            format!("`{name}` is a const parameter, a length, not a type"),
        ));
        return Ty::Error;
    }
    // A unit, or a unit parameter, is a unit parameter's argument, not a type
    // (`unit.param.1`).
    let unit_param = matches!(&t, Ty::Param(i, _)
        if scope.params.get(i.index()).is_some_and(|p| p.unit));
    // As an argument it is written in brackets, `::<[cm]>`, which parses as a slice
    // type of it.
    let bracketed = node.parent().is_some_and(|p| {
        p.kind() == K::SLICE_TYPE && p.parent().is_some_and(|q| q.kind() == K::TYPE_ARG)
    });
    if (unit_param || matches!(t, Ty::Units(_))) && !bracketed {
        let name = path.text().to_string();
        let name = name.trim();
        let why = if node.parent().is_some_and(|p| p.kind() == K::TYPE_ARG) {
            format!("a unit argument is written in brackets: `::<[{name}]>`")
        } else {
            format!("`{name}` is a unit, not a type: a type with it is `f64[{name}]`")
        };
        diags.push(Diagnostic::error(Code::E0102, range, why));
        return Ty::Error;
    }
    // A unit as an argument: as a `Ty::Units`.
    let t = match t {
        Ty::Param(i, n) if unit_param => Ty::Units(UnitTy::atom(UnitAtom::Param(i, n))),
        t => t,
    };
    // `f64[m/s]`: a quantity (`unit.type.1`).
    match node.child(K::UNIT_SUFFIX) {
        Some(suffix) => quantity_type(t, &suffix, range, scope, diags),
        None => t,
    }
}

/// `if const c { A } else { B }`: the type a template chooses (`comptime.template.type.1`), or,
/// outside one, the target and the mod's configuration (`comptime.config.type.1`). Only the
/// branch taken is resolved.
fn chosen_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let Some(cond) = node.children().find_map(ast::Expr::cast) else {
        return Ty::Error;
    };
    let taken = match scope.template {
        Some((var, ty)) => crate::reflect::Reflected {
            tree: scope.tree,
            var,
            ty,
        }
        .condition(&cond),
        None => scope.setting_holds(&cond),
    };
    let taken = match taken {
        Ok(b) => b,
        Err((at, why)) => {
            diags.push(Diagnostic::error(Code::E1007, at, why));
            return Ty::Error;
        }
    };
    let branches: Vec<SyntaxNode> = node
        .children()
        .filter(|c| matches!(c.kind(), K::TYPE_BLOCK | K::IF_TYPE))
        .collect();
    let chosen = if taken {
        branches.first()
    } else {
        branches.get(1)
    };
    let chosen = chosen.and_then(|b| match b.kind() {
        K::IF_TYPE => ast::Type::cast(b.clone()),
        _ => b.children().find_map(ast::Type::cast),
    });
    match chosen {
        Some(t) => resolve_type(&t, scope, diags),
        None => Ty::Error,
    }
}

/// `::<[m/s]>`: a compound unit, as a unit parameter's argument (`unit.param.2`).
fn unit_argument(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    if node.parent().is_none_or(|p| p.kind() != K::TYPE_ARG) {
        diags.push(Diagnostic::error(
            Code::E0102,
            node.text_range(),
            "a unit in brackets is a unit parameter's argument, not a type",
        ));
        return Ty::Error;
    }
    match resolve_unit(node, scope, diags) {
        Some(u) => Ty::Units(u),
        None => Ty::Error,
    }
}

/// `[T]`.
fn slice_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let elem = inner_type(node, scope, diags);
    // `::<[cm]>`: a unit argument (`unit.param.2`).
    if let Ty::Units(_) = elem {
        return elem;
    }
    if !behind_borrow(node) {
        diags.push(Diagnostic::error(
            Code::E0901,
            node.text_range(),
            "a slice has no size of its own, so it is used behind a borrow: `&[T]`",
        ));
        return Ty::Error;
    }
    Ty::slice(elem)
}

/// `&T` and `&mut T`.
fn borrow_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let mutable = node.token(K::MUT_KW).is_some();
    let inner = match node.children().find_map(ast::Type::cast) {
        Some(t @ ast::Type::Dyn(_)) => dyn_type(t.syntax(), scope, diags),
        Some(t) => resolve_type(&t, scope, diags),
        None => Ty::Error,
    };
    // A shared borrow may point to a borrow; a `&mut` may not, so that nothing writes a
    // borrow that lives less in its place (`borrow.type.1`).
    if mutable && matches!(inner, Ty::Ref(..)) {
        diags.push(Diagnostic::error(
            Code::E0309,
            node.text_range(),
            "a `&mut` cannot point to a borrow, only a shared `&` can",
        ));
        return Ty::Error;
    }
    Ty::reference(mutable, inner)
}

/// `fn(A, B) -> R`: a C function pointer (`type.fnptr.1`), of C's types: its structs are checked
/// where a value of the type is made or called, once their fields are known.
fn fn_ptr_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let params = type_list(node, scope, diags);
    let ret = node
        .children()
        .find_map(ast::Type::cast)
        .map_or(Ty::Unit, |t| resolve_type(&t, scope, diags));
    let scalar = |t: &Ty| match t {
        // A struct, and a refinement's base, is asked where a value of the type is made or called.
        Ty::Int
        | Ty::Bool
        | Ty::Ptr(..)
        | Ty::FnPtr(..)
        | Ty::Adt(..)
        | Ty::Refined(..)
        | Ty::Error => true,
        Ty::Num(n) => !matches!(
            n,
            crate::Num::I128
                | crate::Num::U128
                | crate::Num::F16
                | crate::Num::Bf16
                | crate::Num::Odd { .. }
        ),
        _ => false,
    };
    if !params.iter().all(scalar) || !(ret == Ty::Unit || scalar(&ret)) {
        diags.push(Diagnostic::error(
            Code::E0222,
            node.text_range(),
            "a `fn` type is a C function pointer: its parameters and result are C's \
             types (sized numbers, `int`, `bool`, raw pointers, `fn` types and \
             `#[repr(C)]` structs of those)",
        ));
        return Ty::Error;
    }
    Ty::FnPtr(params.into(), Arc::new(ret))
}

/// `A | B` (`err.set.2`): an error set, written where any type is.
fn error_set_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let mut members: Vec<Ty> = Vec::new();
    for m in node.children().filter_map(ast::Type::cast) {
        let ty = resolve_type(&m, scope, diags);
        // A set named here (an alias of one) is its members.
        for t in ty.members() {
            if crate::collect::error_type(&t, m.syntax().text_range(), &members, diags) {
                members.push(t);
            }
        }
    }
    Ty::errors(members)
}

/// The effect a type after `with` names: `dyn Time` for a trait `Time`, or the type itself
/// (context data).
pub(crate) fn effect_type(t: &ast::Type, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    if let ast::Type::Path(_) = t
        && let Some(path) = t.syntax().child(K::PATH)
        && let Some(segs) = path_segments(&path)
        && !(segs.len() == 1 && scope.param(&segs[0].name).is_some())
        && let names = segs.iter().map(|s| s.name.as_str()).collect::<Vec<_>>()
        && let Ok((Def::Trait(_), n)) = scope.tree.path(scope.module, &names)
        && n == names.len()
    {
        return match trait_path(&path, scope, diags) {
            Some((trait_ref, fixed)) if fixed.is_empty() => Ty::dyn_of(trait_ref),
            Some(_) => {
                diags.push(Diagnostic::unsupported(
                    t.syntax().text_range(),
                    "associated types fixed on an effect",
                ));
                Ty::Error
            }
            None => Ty::Error,
        };
    }
    resolve_type(t, scope, diags)
}

/// `dyn Trait`, the `DYN_TYPE` node `node`: one trait, with no associated types fixed, and
/// `+ Owned` after it if its values hold no borrow (`type.box.dyn.owned.1`).
pub(crate) fn dyn_type(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let bounds: Vec<SyntaxNode> = node.children().filter(|c| c.kind() == K::BOUND).collect();
    let owned = |b: &SyntaxNode| {
        b.child(K::FN_SUGAR).is_none()
            && b.child(K::PATH)
                .and_then(|p| trait_path(&p, scope, &mut Vec::new()))
                .is_some_and(|(t, _)| scope.tree.lang(LangTrait::Owned) == Some(t.trait_))
    };
    let (bound, says) = match bounds.as_slice() {
        [b] => (b, None),
        [b, o] if owned(o) && !owned(b) => (b, Some((crate::ty::DYN_OWNED, Ty::Unit))),
        _ => {
            diags.push(Diagnostic::error(
                Code::E0605,
                node.text_range(),
                "`dyn` takes exactly one trait, and `+ Owned` after it if its values hold no \
                 borrow",
            ));
            return Ty::Error;
        }
    };
    let Some(path) = bound.child(K::PATH) else {
        diags.push(Diagnostic::unsupported(bound.text_range(), "this bound"));
        return Ty::Error;
    };
    // `dyn Fn(A) -> R with …`: the closure trait, with `FnOnce`'s `Output` and `Fails` fixed, and
    // the needs and control effects a call has (`type.box.dyn.1`).
    if let Some(sugar) = bound.child(K::FN_SUGAR) {
        let effects = node
            .parent()
            .filter(|p| p.kind() == K::EFFECT_TYPE)
            .and_then(|p| p.child(K::TYPE_EFFECTS));
        let preds = closure_bound(
            ClosureBound {
                path: &path,
                sugar: &sugar,
                effects: effects.as_ref(),
                stored: true,
                range: bound.text_range(),
            },
            &Ty::Error,
            scope,
            diags,
        );
        let [p, once] = preds.as_slice() else {
            return Ty::Error;
        };
        let mut fixed = once.assoc.clone();
        if fixed.len() == 1 {
            fixed.push((1, Ty::Never));
        }
        if let Some(e) = &effects {
            let fx = bound_effects(e, scope, &mut Vec::new());
            if fx.control != 0 {
                fixed.push((crate::ty::DYN_CONTROL, Ty::Len(i64::from(fx.control))));
            }
        }
        fixed.extend(says);
        return Ty::Dyn(p.trait_ref.clone(), fixed.into());
    }
    match trait_path(&path, scope, diags) {
        Some((trait_ref, fixed)) if fixed.is_empty() => {
            Ty::Dyn(trait_ref, says.into_iter().collect())
        }
        Some(_) => {
            diags.push(Diagnostic::unsupported(
                bound.text_range(),
                "associated types fixed on a `dyn` type",
            ));
            Ty::Error
        }
        None => Ty::Error,
    }
}

/// The type a `type` item names: a refined type, or the type an alias stands for.
/// The type `type` item `t` names, written as `seg`: a generic alias's with `seg`'s arguments
/// for its parameters (`type.alias.generic.1`), or left to infer where types may be.
fn alias_type(
    t: TypeId,
    seg: &Segment,
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Ty {
    let def = &scope.tree.types[t];
    let want = def.params.len();
    if want == 0 {
        if let Some(a) = &seg.args {
            diags.push(Diagnostic::error(
                Code::E0404,
                a.text_range(),
                format!("`{}` takes no type arguments", def.name),
            ));
        }
        return type_of_item(scope.tree, t);
    }
    let args = match &seg.args {
        Some(a) => {
            let (types, _) = generic_args(a, scope, diags);
            if arity(&format!("`{}`", def.name), want, types.len(), range, diags) {
                types
            } else {
                vec![Ty::Error; want]
            }
        }
        None if scope.holes => vec![hole(); want],
        None => {
            arity(&format!("`{}`", def.name), want, 0, range, diags);
            vec![Ty::Error; want]
        }
    };
    alias_bounds(t, &args, range, scope, diags);
    match def.refinement {
        Some(_) => Ty::Refined(t, def.name.as_str().into(), args.into()),
        None => def.ty.subst(&args),
    }
}

/// `type` item `t`'s bounds on its parameters, met by `args` where they are known
/// (`type.alias.bound.1`): E0402 for one that is not.
fn alias_bounds(
    t: TypeId,
    args: &[Ty],
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) {
    let def = &scope.tree.types[t];
    for p in &def.preds {
        let ty = p.ty.subst(args);
        if ty.has_param() || ty.has_infer() || ty.has_error() {
            continue;
        }
        let tr = p.trait_ref.subst(args);
        if crate::traits::Solver::new(scope.tree, scope.preds).implements(&ty, &tr)
            == crate::traits::Answer::No
        {
            diags.push(Diagnostic::error(
                Code::E0402,
                range,
                format!("`{}` needs `{ty}: {tr}`", def.name),
            ));
        }
    }
}

/// `f::Args` (`Type::method::Args`), written as `seg`: the alias of wrapped function `f`'s
/// arguments, with `seg`'s arguments for the function's type parameters.
fn args_alias(
    f: FnId,
    seg: &Segment,
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Ty {
    match crate::wrap::args_items(scope.tree, f) {
        Some((_, Some(t))) => alias_type(t, seg, range, scope, diags),
        Some((_, None)) => {
            diags.push(Diagnostic::error(
                Code::E0102,
                range,
                format!(
                    "`{}::Args` has no type to name: a parameter's type is `impl Trait`",
                    scope.tree.fns[f].name
                ),
            ));
            Ty::Error
        }
        None => {
            diags.push(Diagnostic::error(
                Code::E0102,
                range,
                format!(
                    "`{}` has no `Args`: only a wrapped function has (`#[around(…)]`)",
                    scope.tree.fns[f].name
                ),
            ));
            Ty::Error
        }
    }
}

fn type_of_item(tree: &ItemTree, t: TypeId) -> Ty {
    let def = &tree.types[t];
    match def.refinement {
        Some(_) => Ty::Refined(t, def.name.as_str().into(), Vec::new().into()),
        None => def.ty.clone(),
    }
}

/// The length of an array type, `[T; n]`: an integer literal or a const parameter
/// (`type.array.1`).
pub(crate) fn array_len(e: &ast::Expr, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let node = e.syntax();
    let range = node.text_range();
    if let ast::Expr::Literal(_) = e
        && let Some(tok) = node.child_tokens().find(|t| t.kind() == K::INTEGER)
    {
        return match ast::int_value(tok.text()).and_then(|v| i64::try_from(v).ok()) {
            Some(v) => Ty::Len(v),
            None => {
                diags.push(Diagnostic::error(
                    Code::E0204,
                    range,
                    "this length does not fit in `int`",
                ));
                Ty::Error
            }
        };
    }
    if let ast::Expr::Path(_) = e
        && let Some(segs) = node.child(K::PATH).and_then(|p| path_segments(&p))
        && let [one] = segs.as_slice()
        && let Some(i) = scope.params.iter().rposition(|p| p.name == one.name)
    {
        if scope.params[i].konst {
            return Ty::Param(ParamId::new(i), one.name.as_str().into());
        }
        diags.push(Diagnostic::error(
            Code::E0201,
            range,
            format!("`{}` is a type, not a length", one.name),
        ));
        return Ty::Error;
    }
    // A const item, or arithmetic on literals, const items and const parameters
    // (`generic.const.3`).
    match crate::constfold::fold_len(e, &mut |n| const_name(scope, n), &|n| const_param(scope, n)) {
        Ok(t) => t,
        Err(why) => {
            diags.push(Diagnostic::error(
                Code::E0201,
                range,
                format!("an array's length is known when compiling: {why}"),
            ));
            Ty::Error
        }
    }
}

/// The const parameter of `scope` named `name`, if there is one (`generic.const.1`).
pub(crate) fn const_param(scope: &Scope, name: &str) -> Option<Ty> {
    let i = scope.params.iter().rposition(|p| p.name == name)?;
    scope.params[i]
        .konst
        .then(|| Ty::Param(ParamId::new(i), name.into()))
}

/// What a name or call in a const expression in `scope` stands for ([`crate::constfold::Names`]).
pub(crate) fn const_name(
    scope: &Scope,
    name: crate::constfold::Name,
) -> Option<Result<i64, String>> {
    match name {
        crate::constfold::Name::Path(segs) => const_named(scope, segs),
        crate::constfold::Name::Call(_) if scope.derived => None,
        crate::constfold::Name::Call(range) => scope.tree.call_length(scope.module, range),
        crate::constfold::Name::Config(name) => config_int(scope.tree, scope.module, name),
    }
}

/// The value of the `int` const item path `segs` names in `scope`, if it names one
/// (`generic.const.3`).
fn const_named(scope: &Scope, segs: &[String]) -> Option<Result<i64, String>> {
    let names: Vec<&str> = segs.iter().map(String::as_str).collect();
    match scope.tree.path(scope.module, &names) {
        Ok((Def::Fn(f), n)) if n == segs.len() => scope.tree.consts.int(f),
        _ => None,
    }
}

/// The names of path type `t`, if none of them has type arguments.
pub(crate) fn plain_path(t: &ast::Type) -> Option<Vec<String>> {
    let ast::Type::Path(_) = t else {
        return None;
    };
    t.syntax()
        .descendants_of(|k| k == K::PATH_SEGMENT)
        .into_iter()
        .map(|s| {
            s.token(K::IDENT)
                .map(|t| t.text().to_string())
                .filter(|_| s.child(K::GENERIC_ARGS).is_none())
        })
        .collect()
}

/// [`plain_path`], of a type that may name a const: not one of `scope`'s type parameters.
fn named_path(t: &ast::Type, scope: &Scope) -> Option<Vec<String>> {
    plain_path(t).filter(|segs| match segs.as_slice() {
        [one] => scope.params.iter().all(|p| p.name != *one),
        _ => true,
    })
}

/// The const item a type argument names (`f::<LIMIT>()`, `Grid<SIZE>`), as a length, if it is one
/// (`generic.const.3`).
fn const_type_arg(t: &ast::Type, scope: &Scope) -> Option<Result<i64, String>> {
    let segs = named_path(t, scope)?;
    const_named(scope, &segs)
}

/// The `bool`, `char` or string const argument `arg` is (`generic.const.5`), if it is one.
fn const_value_arg(arg: &SyntaxNode) -> Option<Result<ConstValue, String>> {
    let tok = arg
        .child_tokens()
        .find(|t| matches!(t.kind(), K::STRING | K::CHAR | K::TRUE_KW | K::FALSE_KW))?;
    Some(match tok.kind() {
        K::TRUE_KW => Ok(ConstValue::Bool(true)),
        K::FALSE_KW => Ok(ConstValue::Bool(false)),
        K::CHAR => crate::lower::text::char_value(tok.text()).map(ConstValue::Char),
        _ => crate::lower::text::string_value(tok.text()).map(|s| ConstValue::Str(s.into())),
    })
}

/// The names a const argument's value in `scope` may name (`generic.const.5`).
struct ScopeConsts<'a, 'b>(&'a Scope<'b>);

impl crate::constvalue::Consts for ScopeConsts<'_, '_> {
    fn int(&mut self, name: crate::constfold::Name<'_>) -> Option<Result<i64, String>> {
        const_name(self.0, name)
    }

    fn item(&mut self, f: FnId) -> Option<Result<ConstValue, String>> {
        self.0.tree.consts.other(f)
    }

    fn call(&mut self, range: TextRange) -> Option<Result<crate::Evaluated, String>> {
        if self.0.derived {
            return None;
        }
        self.0.tree.call_value(self.0.module, range)
    }
}

fn value_at<'a>(scope: &Scope<'a>) -> crate::constvalue::At<'a> {
    crate::constvalue::At {
        tree: scope.tree,
        module: scope.module,
    }
}

/// The value type argument `t` names as a const argument (`generic.const.5`), if it names one:
/// one of an enum's variants (`Mode::Fast`), or a const item holding a value of a type other
/// than `int` (`Format<UTF8>`). A struct named is a type.
fn value_arg(t: &ast::Type, scope: &Scope) -> Option<Result<ConstValue, String>> {
    use crate::constvalue::Named;
    let segs = named_path(t, scope)?;
    match crate::constvalue::named(&segs, value_at(scope))? {
        Named::Variant(..) if segs.len() < 2 => None,
        Named::Variant(a, v) => {
            let def = &scope.tree.adts[a];
            let variant = &def.variants[v as usize];
            Some(if !def.generics.params.is_empty() {
                Err(format!("`{}` has type parameters", def.name))
            } else if !variant.fields.is_empty() {
                Err(format!(
                    "`{}` has fields: its value is written in a block, `{{ … }}`",
                    def.path(v)
                ))
            } else {
                Ok(ConstValue::Adt(Arc::new(crate::ty::AdtValue {
                    adt: a,
                    name: def.name.as_str().into(),
                    variant: v,
                    variant_name: Some(variant.name.as_str().into()),
                    positional: false,
                    fields: Vec::new(),
                })))
            })
        }
        Named::Const(f) => scope.tree.consts.other(f),
        Named::Struct(_) => None,
    }
}

/// The value a const argument's block gives (`{Point { x: 1, y: 2 }}`), if it is written as one
/// rather than as a length (`generic.const.5`).
fn block_value(block: &SyntaxNode, scope: &Scope) -> Option<Result<ConstValue, String>> {
    let e = ast::Expr::cast(block.clone())?;
    let mut names = ScopeConsts(scope);
    crate::constvalue::is_value(&e, value_at(scope), &mut names)
        .then(|| crate::constvalue::value(&e, None, value_at(scope), &mut names))
}

/// Whether the type node `node` is what a borrow (`&T`) points to, or the type an impl is for:
/// the places a type without a size of its own may be named.
fn behind_borrow(node: &SyntaxNode) -> bool {
    node.parent()
        .is_some_and(|p| matches!(p.kind(), K::REF_TYPE | K::IMPL_ITEM))
}

/// Whether struct or enum `adt` is the prelude's `Box`, `Rc` or `Weak`, whose argument may be a
/// `dyn` type (`type.box.dyn.1`, `rc.dyn.1`).
fn holds_dyn(tree: &ItemTree, adt: AdtId) -> bool {
    [LangType::Box, LangType::Rc, LangType::Weak]
        .into_iter()
        .any(|key| tree.lang(key) == Some(adt))
}

/// The type arguments and associated-type bindings (`Item = int`) of a `GENERIC_ARGS` node.
pub(crate) fn generic_args(
    node: &SyntaxNode,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> (Vec<Ty>, Vec<(String, TextRange, Ty)>) {
    generic_args_of(node, false, scope, diags)
}

/// [`generic_args`], of something whose argument may be a `dyn` type if `dyn_ok`.
fn generic_args_of(
    node: &SyntaxNode,
    dyn_ok: bool,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> (Vec<Ty>, Vec<(String, TextRange, Ty)>) {
    let mut types = Vec::new();
    let mut assoc = Vec::new();
    for c in node.children() {
        match c.kind() {
            K::TYPE_ARG => match c.children().find_map(ast::Type::cast) {
                // A `Box` owns a value of any type that implements the trait
                // (`type.box.dyn.1`): `Box<dyn Trait>`, `Box<dyn Fn() with E>`; an `Rc` or a
                // `Weak` shares one (`rc.dyn.1`).
                Some(t)
                    if dyn_ok
                        && let Some(d) = match &t {
                            ast::Type::Dyn(_) => Some(t.clone()),
                            ast::Type::Effect(_) => t
                                .syntax()
                                .children()
                                .find_map(ast::Type::cast)
                                .filter(|d| matches!(d, ast::Type::Dyn(_))),
                            _ => None,
                        } =>
                {
                    types.push(dyn_type(d.syntax(), scope, diags));
                }
                // An enum's variant, or a const item's value, as a const argument
                // (`generic.const.5`).
                Some(t) if let Some(v) = value_arg(&t, scope) => match v {
                    Ok(v) => types.push(Ty::Value(Arc::new(v))),
                    Err(why) => {
                        diags.push(Diagnostic::error(
                            Code::E0201,
                            c.text_range(),
                            format!("a const argument is known when compiling: {why}"),
                        ));
                        types.push(Ty::Error);
                    }
                },
                // A const item's name as a const argument (`generic.const.3`).
                Some(t) if let Some(v) = const_type_arg(&t, scope) => match v {
                    Ok(v) => types.push(Ty::Len(v)),
                    Err(why) => {
                        diags.push(Diagnostic::error(
                            Code::E0201,
                            c.text_range(),
                            format!("a const argument is known when compiling: {why}"),
                        ));
                        types.push(Ty::Error);
                    }
                },
                Some(t) => types.push(resolve_type(&t, scope, diags)),
                None => {
                    diags.push(Diagnostic::unsupported(c.text_range(), "a const argument"));
                    types.push(Ty::Error);
                }
            },
            K::ASSOC_ARG => {
                let name = c.token(K::IDENT);
                let t = match c.children().find_map(ast::Type::cast) {
                    Some(t) => resolve_type(&t, scope, diags),
                    None => Ty::Error,
                };
                if let Some(n) = name {
                    assoc.push((n.text().to_string(), n.text_range(), t));
                }
            }
            // A `bool`, `char` or string (`generic.const.5`).
            K::CONST_ARG if let Some(v) = const_value_arg(&c) => match v {
                Ok(v) => types.push(Ty::Value(Arc::new(v))),
                Err(why) => {
                    diags.push(Diagnostic::error(Code::E0201, c.text_range(), why));
                    types.push(Ty::Error);
                }
            },
            K::CONST_ARG => {
                let lit = c.child_tokens().find(|t| t.kind() == K::INTEGER);
                let neg = c.token(K::MINUS).is_some();
                match lit.and_then(|t| ast::int_value(t.text())) {
                    Some(v) => match i64::try_from(if neg { -v } else { v }) {
                        Ok(v) => types.push(Ty::Len(v)),
                        Err(_) => {
                            diags.push(Diagnostic::error(
                                Code::E0204,
                                c.text_range(),
                                "this length does not fit in `int`",
                            ));
                            types.push(Ty::Error);
                        }
                    },
                    // A value with fields, `{Point { x: 1, y: 2 }}` (`generic.const.5`).
                    None if let Some(v) =
                        c.child(K::BLOCK).and_then(|b| block_value(&b, scope)) =>
                    {
                        match v {
                            Ok(v) => types.push(Ty::Value(Arc::new(v))),
                            Err(why) => {
                                diags.push(Diagnostic::error(
                                    Code::E0201,
                                    c.text_range(),
                                    format!("a const argument is known when compiling: {why}"),
                                ));
                                types.push(Ty::Error);
                            }
                        }
                    }
                    // `{N * 2}`, `{S + T}` (`generic.const.3`).
                    None if let Some(b) = c.child(K::BLOCK) => {
                        match crate::constfold::fold_len_block(
                            &b,
                            &mut |n| const_name(scope, n),
                            &|n| const_param(scope, n),
                        ) {
                            Ok(t) => types.push(t),
                            Err(why) => {
                                diags.push(Diagnostic::error(
                                    Code::E0201,
                                    c.text_range(),
                                    format!("a const argument is known when compiling: {why}"),
                                ));
                                types.push(Ty::Error);
                            }
                        }
                    }
                    None => {
                        diags.push(Diagnostic::unsupported(
                            c.text_range(),
                            "a const argument other than an integer",
                        ));
                        types.push(Ty::Error);
                    }
                }
            }
            _ => {}
        }
    }
    (types, assoc)
}

/// Checks that `n` arguments were given for `want` parameters (E0404).
pub(crate) fn arity(
    what: &str,
    want: usize,
    n: usize,
    range: TextRange,
    diags: &mut Vec<Diagnostic>,
) -> bool {
    if want == n {
        return true;
    }
    diags.push(Diagnostic::error(
        Code::E0404,
        range,
        format!(
            "{what} takes {want} type argument{}, but {n} {} given",
            if want == 1 { "" } else { "s" },
            if n == 1 { "was" } else { "were" },
        ),
    ));
    false
}

/// `args` with the arguments left out after them filled from `params`' defaults
/// (`generic.default.1`), each with the parameters before it as `before` and the arguments so
/// far: `None` if one left out has none.
pub(crate) fn with_defaults(
    params: &[GenericParam],
    before: &[Ty],
    args: Vec<Ty>,
) -> Option<Vec<Ty>> {
    let mut all: Vec<Ty> = before.iter().cloned().chain(args).collect();
    for p in &params[all.len()..] {
        all.push(p.default.as_ref()?.subst(&all));
    }
    Some(all.split_off(before.len()))
}

/// The arguments of a struct or enum written with `args` (or without any).
/// Checks the arguments `args` given for `params`, from the first of them, by their kinds
/// (`generic.const.5`): one for a const parameter of a type other than `int` is a value of that
/// type, one for an `int` const parameter is not such a value, and neither is one for a type
/// parameter (E0201). A wrong one becomes [`Ty::Error`].
pub(crate) fn const_args(
    params: &[GenericParam],
    args: &mut [Ty],
    range: TextRange,
    diags: &mut Vec<Diagnostic>,
) {
    for (p, a) in params.iter().zip(args.iter_mut()) {
        let why = match (&p.const_ty, &*a) {
            (_, Ty::Error | Ty::Infer(_) | Ty::Param(..)) => None,
            (Some(Ty::Int), Ty::Value(v)) => Some(format!(
                "`{}` is a length, an `int`, not the value `{v}`",
                p.name
            )),
            (Some(Ty::Int) | None, _) if p.konst => None,
            (Some(t), Ty::Value(v)) if v.ty() == *t => None,
            (Some(t), a) => Some(format!("`{}` is a value of type `{t}`, not `{a}`", p.name)),
            (None, Ty::Value(v)) => Some(format!("`{}` is a type, not the value `{v}`", p.name)),
            (None, _) => None,
        };
        if let Some(why) = why {
            diags.push(Diagnostic::error(Code::E0201, range, why));
            *a = Ty::Error;
        }
    }
}

pub(crate) fn adt_args(
    adt: AdtId,
    args: Option<&SyntaxNode>,
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Vec<Ty> {
    let def = &scope.tree.adts[adt];
    let want = def.generics.params.len();
    match args {
        Some(a) => {
            let (types, assoc) = generic_args_of(a, holds_dyn(scope.tree, adt), scope, diags);
            for (_, r, _) in assoc {
                diags.push(Diagnostic::error(
                    Code::E0413,
                    r,
                    format!("`{}` has no associated types", def.name),
                ));
            }
            let types = if types.len() < want {
                with_defaults(&def.generics.params, &[], types.clone()).unwrap_or(types)
            } else {
                types
            };
            if arity(&format!("`{}`", def.name), want, types.len(), range, diags) {
                let mut types = types;
                const_args(&def.generics.params, &mut types, range, diags);
                if [
                    scope.tree.lang(LangType::Simd),
                    scope.tree.lang(LangType::Mask),
                ]
                .contains(&Some(adt))
                    && !simd_args(&types, range, diags)
                {
                    return vec![Ty::Error; want];
                }
                types
            } else {
                vec![Ty::Error; want]
            }
        }
        None if want == 0 => Vec::new(),
        None if scope.holes => vec![hole(); want],
        None => {
            arity(&format!("`{}`", def.name), want, 0, range, diags);
            vec![Ty::Error; want]
        }
    }
}

/// Whether `Simd<T, N>`'s or `Mask<N>`'s arguments are ones it may have (`simd.type.1`): `T`
/// a number type of at most 64 bits but a 16-bit float, and from 1 to 64 lanes (E0230). Of a
/// type parameter the `SimdLane` bound of `Simd` asks it, and of a lane count each instance is
/// asked ([`ItemTree::lanes_unfit`]).
fn simd_args(types: &[Ty], range: TextRange, diags: &mut Vec<Diagnostic>) -> bool {
    let bad: Vec<String> = types.iter().filter_map(lanes_unfit).collect();
    let ok = bad.is_empty();
    diags.extend((bad.into_iter()).map(|why| Diagnostic::error(Code::E0230, range, why)));
    ok
}

/// Why `t`, a `Simd`'s lane type or the lane count of a `Simd` or a `Mask`, is none it may have.
pub(crate) fn lanes_unfit(t: &Ty) -> Option<String> {
    match t {
        Ty::Len(n) if !(1..=64).contains(n) => Some(format!(
            "a `Simd` or `Mask` has from 1 to 64 lanes, not {n}"
        )),
        Ty::Num(crate::ty::Num::I128 | crate::ty::Num::U128) => Some(format!(
            "a `Simd`'s lanes are numbers of at most 64 bits, not `{t}`"
        )),
        Ty::Num(crate::ty::Num::F16 | crate::ty::Num::Bf16) => Some(format!(
            "a `Simd`'s lanes are not 16-bit floats: widen `{t}` to `f32` lanes"
        )),
        Ty::Num(n) if n.is_odd() => Some(format!(
            "a `Simd`'s lanes are of a standard width, not `{t}`"
        )),
        Ty::Len(_)
        | Ty::LenSum(_)
        | Ty::LenOp(_)
        | Ty::Int
        | Ty::Num(_)
        | Ty::Param(..)
        | Ty::Infer(_)
        | Ty::Error => None,
        t => Some(format!("a `Simd`'s lanes are numbers, not `{t}`")),
    }
}

pub(crate) fn path_type(
    segs: &[Segment],
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Ty {
    let tree = scope.tree;
    let no_args = |s: &Segment, diags: &mut Vec<Diagnostic>| {
        if let Some(a) = &s.args {
            diags.push(Diagnostic::error(
                Code::E0404,
                a.text_range(),
                format!("`{}` takes no type arguments", s.name),
            ));
        }
    };
    match segs {
        [one] if scope.bound(&one.name).is_some() => {
            no_args(one, diags);
            scope.bound(&one.name).cloned().unwrap_or(Ty::Error)
        }
        [one] => {
            let name = one.name.as_str();
            if let Some(t) = Ty::primitive(name) {
                no_args(one, diags);
                return t;
            }
            match name {
                // The prelude's buffer, for the code that builds collections on it.
                "Buf" if scope.param("Buf").is_none() => {
                    let args = match &one.args {
                        Some(a) => generic_args(a, scope, diags).0,
                        None if scope.holes => vec![hole()],
                        None => Vec::new(),
                    };
                    return match args.as_slice() {
                        [t] => Ty::Buf(t.clone().into()),
                        _ => {
                            diags.push(Diagnostic::error(
                                Code::E0404,
                                range,
                                "`Buf` takes one type argument: `Buf<T>`",
                            ));
                            Ty::Error
                        }
                    };
                }
                "Self" => {
                    no_args(one, diags);
                    return match &scope.self_ty {
                        Some(t) => t.clone(),
                        None => {
                            diags.push(Diagnostic::error(
                                Code::E0102,
                                range,
                                "`Self` is the type of an impl or trait, and there is none here",
                            ));
                            Ty::Error
                        }
                    };
                }
                _ => {}
            }
            if let Some(p) = scope.param(name) {
                no_args(one, diags);
                return p;
            }
            let what = match tree.lookup(scope.module, name) {
                Some(Def::Adt(a)) => {
                    let args = adt_args(a, one.args.as_ref(), range, scope, diags);
                    return tree.adts[a].ty_with(a, args);
                }
                Some(Def::Type(t)) => {
                    return alias_type(t, one, range, scope, diags);
                }
                // A unit, as a unit parameter's argument (`to_unit::<[cm]>`, `unit.param.2`).
                Some(Def::Unit(u)) => {
                    no_args(one, diags);
                    return Ty::Units(UnitTy::atom(UnitAtom::Named(u, (*name).into())));
                }
                Some(Def::Trait(_)) => format!("`{name}` is a trait, not a type"),
                Some(Def::Module(_)) => format!("`{name}` is a module, not a type"),
                Some(_) => format!("`{name}` is not a type"),
                None => format!("there is no type called `{name}`"),
            };
            diags.push(Diagnostic::error(Code::E0102, range, what));
            Ty::Error
        }
        // `T::Name` and `Self::Name`: an associated type.
        [base, assoc]
            if base.name == "Self"
                || scope.param(&base.name).is_some()
                || scope.named.iter().any(|(n, _)| *n == base.name) =>
        {
            let b = path_type(std::slice::from_ref(base), base.range, scope, diags);
            if b == Ty::Error {
                return Ty::Error;
            }
            no_args(assoc, diags);
            // `W::Name` of a type a template's block named (`comptime.type.2`): the associated
            // type of the one trait that type implements which has one so called.
            if scope.named.iter().any(|(n, _)| *n == base.name)
                && let Some(t) = named_assoc(&b, &assoc.name, scope)
            {
                return t;
            }
            assoc_type(&b, base.name == "Self", &assoc.name, range, scope, diags)
        }
        _ => {
            // A path through modules: `mod::shapes::Point`.
            let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
            let last = segs.last().expect("two or more segments");
            match tree.path(scope.module, &names) {
                // `f::Args`: a wrapped function's arguments (`attr.around.args.1`), the alias
                // its expansion has beside it, taking the function's type parameters
                // (`f::Args<T>`); `Type::method::Args` for a method (`attr.around.method.1`).
                Ok((Def::Fn(f), n)) if n + 1 == segs.len() && last.name == "Args" => {
                    args_alias(f, last, range, scope, diags)
                }
                // `DATE::Fields`: what the tagged literal const `DATE` holds reads a text into
                // (`comptime.tag.fields.3`).
                Ok((Def::Fn(f), n)) if n + 1 == segs.len() && last.name == "Fields" => {
                    no_args(last, diags);
                    match tree.fns[f].tag_fields {
                        Some(a) => tree.adts[a].ty_with(a, Vec::new()),
                        None => {
                            diags.push(Diagnostic::error(
                                Code::E0102,
                                range,
                                format!(
                                    "`{}` has no `Fields`: only a const holding a tagged literal \
                                     with fields has",
                                    tree.fns[f].name
                                ),
                            ));
                            Ty::Error
                        }
                    }
                }
                Ok((Def::Adt(a), n))
                    if n + 2 == segs.len()
                        && last.name == "Args"
                        && !crate::wrap::methods_named(tree, a, &segs[n].name).is_empty() =>
                {
                    match crate::wrap::args_method(tree, a, &segs[n].name, range) {
                        Ok(f) => args_alias(f, last, range, scope, diags),
                        Err(d) => {
                            diags.push(d);
                            Ty::Error
                        }
                    }
                }
                // A trait's own wrapped method's arguments (`attr.around.method.3`).
                Ok((Def::Trait(t), n))
                    if n + 2 == segs.len()
                        && last.name == "Args"
                        && let Some(f) = tree.fns.iter().position(|g| {
                            g.name == segs[n].name && g.container == crate::Container::Trait(t)
                        }) =>
                {
                    args_alias(FnId::new(f), last, range, scope, diags)
                }
                Ok((Def::Adt(a), n)) if n == segs.len() => {
                    let args = adt_args(a, last.args.as_ref(), range, scope, diags);
                    tree.adts[a].ty_with(a, args)
                }
                Ok((Def::Type(t), n)) if n == segs.len() => {
                    alias_type(t, last, range, scope, diags)
                }
                Ok((Def::Unit(u), n)) if n == segs.len() => {
                    no_args(last, diags);
                    let name = names.join("::");
                    Ty::Units(UnitTy::atom(UnitAtom::Named(u, name.as_str().into())))
                }
                Ok((Def::Adt(a), n)) if n + 1 == segs.len() => {
                    let base = &segs[n - 1];
                    let args = adt_args(a, base.args.as_ref(), base.range, scope, diags);
                    let b = tree.adts[a].ty_with(a, args);
                    no_args(last, diags);
                    assoc_type(&b, false, &last.name, range, scope, diags)
                }
                Ok((def, n)) => {
                    let what = if n == segs.len() {
                        format!("`{}` is not a type", names.join("::"))
                    } else {
                        format!("`{}` has nothing called `{}`", tree.def_name(def), names[n])
                    };
                    diags.push(Diagnostic::error(Code::E0102, range, what));
                    Ty::Error
                }
                Err(PathError::Private(k, def)) => {
                    diags.push(tree.hidden(def, segs[k].range));
                    Ty::Error
                }
                Err(PathError::Unresolved(k)) => {
                    let what = if k == 0 {
                        format!("there is no type or module called `{}`", names[0])
                    } else {
                        format!(
                            "there is nothing called `{}` in `{}`",
                            names[k],
                            names[..k].join("::")
                        )
                    };
                    diags.push(Diagnostic::error(Code::E0102, segs[k].range, what));
                    Ty::Error
                }
            }
        }
    }
}

/// `base::name`: an associated type of a trait `base` implements.
pub(crate) fn assoc_type(
    base: &Ty,
    is_self: bool,
    name: &str,
    range: TextRange,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Ty {
    let tree = scope.tree;
    if is_self && let Some((tr, assoc)) = &scope.impl_assoc {
        let def = &tree.traits[tr.trait_];
        if let Some(i) = def.assoc.iter().position(|(n, _)| n == name) {
            return assoc.get(i).cloned().flatten().unwrap_or(Ty::Error);
        }
    }
    if is_self && let Some(t) = scope.trait_ctx {
        let def = &tree.traits[t];
        if let Some(i) = def.assoc.iter().position(|(n, _)| n == name) {
            let args: Vec<Ty> = def.generics.identity().into_iter().skip(1).collect();
            return Ty::Assoc(Arc::new(AssocTy {
                self_ty: base.clone(),
                trait_ref: TraitRef {
                    trait_: t,
                    name: def.name.as_str().into(),
                    args: args.into(),
                },
                index: i.fit::<u32>(),
                name: name.into(),
            }));
        }
    }
    for p in elaborate(tree, scope.preds) {
        if p.ty != *base {
            continue;
        }
        let def = &tree.traits[p.trait_ref.trait_];
        if let Some(i) = def.assoc.iter().position(|(n, _)| n == name) {
            if let Some((_, t)) = p.assoc.iter().find(|(k, _)| *k == i.fit::<u32>()) {
                return t.clone();
            }
            return Ty::Assoc(Arc::new(AssocTy {
                self_ty: base.clone(),
                trait_ref: p.trait_ref.clone(),
                index: i.fit::<u32>(),
                name: name.into(),
            }));
        }
    }
    diags.push(Diagnostic::error(
        Code::E0413,
        range,
        format!("`{base}` has no associated type `{name}` through the bounds in scope"),
    ));
    Ty::Error
}

/// `name` of `base`, a type a template's block named, as an associated type: that of the one
/// trait without type parameters that has one so called and that `base` implements; `None` if
/// there is not exactly one.
fn named_assoc(base: &Ty, name: &str, scope: &Scope) -> Option<Ty> {
    let tree = scope.tree;
    let mut solver = crate::traits::Solver::new(tree, scope.preds);
    let mut found = None;
    for (t, def) in tree.traits.entries() {
        let Some(i) = def.assoc.iter().position(|(n, _)| n == name) else {
            continue;
        };
        if def.generics.params.len() != 1 {
            continue;
        }
        let trait_ref = TraitRef {
            trait_: t,
            name: def.name.as_str().into(),
            args: Vec::new().into(),
        };
        if solver.implements(base, &trait_ref) == crate::traits::Answer::No {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(Ty::Assoc(Arc::new(AssocTy {
            self_ty: base.clone(),
            trait_ref,
            index: i.fit::<u32>(),
            name: name.into(),
        })));
    }
    found
}

/// `<Type as Trait>::method::Args` in the `PATH` `path`: the wrapped method of `Type`'s impl of
/// `Trait`, and the `Args` segment (`attr.around.method.2`). `None` if the path is not of that
/// shape; `Some(None)` after reporting that it names nothing.
pub(crate) fn qualified_args(
    path: &SyntaxNode,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Option<Option<(FnId, Segment)>> {
    let after: Vec<SyntaxNode> = path
        .children()
        .filter(|c| c.kind() == K::PATH_SEGMENT)
        .collect();
    let [method, args] = after.as_slice() else {
        return None;
    };
    let name = |s: &SyntaxNode| {
        s.child_tokens()
            .find(|t| t.kind() == K::IDENT)
            .map(|t| t.text().to_string())
            .unwrap_or_default()
    };
    if name(args) != "Args" {
        return None;
    }
    let range = path.text_range();
    let q = path.child(K::QUALIFIED_PATH)?;
    let base = resolve_type(&q.children().find_map(ast::Type::cast)?, scope, diags);
    let Some((trait_ref, _)) = q.child(K::PATH).and_then(|t| trait_path(&t, scope, diags)) else {
        return Some(None);
    };
    let method = name(method);
    let f = match &base {
        Ty::Adt(a, ..) => crate::wrap::trait_method(scope.tree, *a, trait_ref.trait_, &method),
        _ => None,
    };
    let Some(f) = f else {
        if base != Ty::Error {
            diags.push(Diagnostic::error(
                Code::E0102,
                range,
                format!("`{base}` has no method `{method}` of `{}`", trait_ref.name),
            ));
        }
        return Some(None);
    };
    let seg = Segment {
        name: "Args".to_string(),
        range: args.text_range(),
        args: args.child(K::GENERIC_ARGS),
    };
    Some(Some((f, seg)))
}

/// `<T as Trait>::Name`.
fn qualified_type(path: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> Ty {
    let range = path.text_range();
    if let Some(found) = qualified_args(path, scope, diags) {
        return match found {
            Some((f, seg)) => args_alias(f, &seg, range, scope, diags),
            None => Ty::Error,
        };
    }
    let Some(q) = path.child(K::QUALIFIED_PATH) else {
        return Ty::Error;
    };
    let base = match q.children().find_map(ast::Type::cast) {
        Some(t) => resolve_type(&t, scope, diags),
        None => return Ty::Error,
    };
    let Some(tpath) = q.child(K::PATH) else {
        diags.push(Diagnostic::unsupported(range, "this path"));
        return Ty::Error;
    };
    let Some((trait_ref, _)) = trait_path(&tpath, scope, diags) else {
        return Ty::Error;
    };
    let name = path
        .children()
        .filter(|c| c.kind() == K::PATH_SEGMENT)
        .last()
        .map(|s| s.text().trim().to_string());
    let Some(name) = name else {
        return Ty::Error;
    };
    let def = &scope.tree.traits[trait_ref.trait_];
    match def.assoc.iter().position(|(n, _)| *n == name) {
        Some(i) => Ty::Assoc(Arc::new(AssocTy {
            self_ty: base,
            trait_ref,
            index: i.fit::<u32>(),
            name: name.as_str().into(),
        })),
        None => {
            diags.push(Diagnostic::error(
                Code::E0413,
                range,
                format!("`{}` has no associated type `{name}`", def.name),
            ));
            Ty::Error
        }
    }
}

/// The trait named by the `PATH` `path` (`Clone`, `Add<Output = int>`), with the associated
/// types it fixes.
pub(crate) fn trait_path(
    path: &SyntaxNode,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Option<(TraitRef, Vec<(u32, Ty)>)> {
    let range = path.text_range();
    let segs = path_segments(path)?;
    let seg = segs.last()?;
    let names: Vec<&str> = segs.iter().map(|s| s.name.as_str()).collect();
    let found = if segs.len() == 1 && scope.param(&seg.name).is_some() {
        None
    } else {
        match scope.tree.path(scope.module, &names) {
            Ok((def, n)) if n == names.len() => Some(def),
            Err(PathError::Private(k, def)) => {
                diags.push(scope.tree.hidden(def, segs[k].range));
                return None;
            }
            Ok(_) | Err(PathError::Unresolved(_)) => None,
        }
    };
    let Some(Def::Trait(t)) = found else {
        let what = if matches!(found, Some(Def::Adt(_)))
            || (segs.len() == 1 && scope.param(&seg.name).is_some())
            || Ty::primitive(&seg.name).is_some()
        {
            format!("`{}` is a type, not a trait", seg.name)
        } else {
            format!("there is no trait called `{}`", names.join("::"))
        };
        diags.push(Diagnostic::error(Code::E0401, range, what));
        return None;
    };
    let def = &scope.tree.traits[t];
    let want = def.generics.params.len() - 1;
    let (args, assoc) = match &seg.args {
        Some(a) => generic_args(a, scope, diags),
        None => (Vec::new(), Vec::new()),
    };
    // Arguments left out take their defaults, `Self` being what the bound or impl is for
    // (`generic.default.1`): `Add` is `Add<Self>`.
    let args = if args.len() < want {
        let this = scope
            .default_self
            .clone()
            .or_else(|| scope.self_ty.clone())
            .unwrap_or(Ty::Error);
        with_defaults(&def.generics.params, &[this], args.clone()).unwrap_or(args)
    } else {
        args
    };
    let args = if arity(&format!("`{}`", def.name), want, args.len(), range, diags) {
        args
    } else {
        vec![Ty::Error; want]
    };
    let mut fixed = Vec::new();
    for (name, r, ty) in assoc {
        match def.assoc.iter().position(|(n, _)| *n == name) {
            Some(i) => fixed.push((i.fit::<u32>(), ty)),
            None => diags.push(Diagnostic::error(
                Code::E0413,
                r,
                format!("`{}` has no associated type `{name}`", def.name),
            )),
        }
    }
    Some((
        TraitRef {
            trait_: t,
            name: def.name.as_str().into(),
            args: args.into(),
        },
        fixed,
    ))
}

/// The bounds of `bounded` parameters and of the `where` clause of `item`.
/// Whether `node`, bounding `ty`, is a function's unit parameter's declaration (`unit.param.3`).
fn fn_unit_param(node: &SyntaxNode, ty: &Ty, scope: &Scope) -> bool {
    matches!(ty, Ty::Param(i, _) if scope.params.get(i.index()).is_some_and(|p| p.unit))
        && node.kind() == K::TYPE_PARAM
        && node
            .parent()
            .and_then(|g| g.parent())
            .is_some_and(|f| f.kind() == K::FN_ITEM)
}

/// The dimensions bounding a function's unit parameters (`fn f<U: Length>`, `unit.param.3`),
/// by the parameter's index.
pub(crate) fn dim_bounds(
    bounded: &[(usize, SyntaxNode)],
    scope: &Scope,
) -> Vec<(usize, crate::units::Dim)> {
    let mut out = Vec::new();
    for (i, node) in bounded {
        let ty = Ty::Param(ParamId::new(*i), scope.params[*i].name.as_str().into());
        if !fn_unit_param(node, &ty, scope) {
            continue;
        }
        for b in node.children().filter(|c| c.kind() == K::BOUND) {
            let Some(path) = b.child(K::PATH) else {
                continue;
            };
            let names: Vec<String> = path_segments(&path)
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.name)
                .collect();
            let segs: Vec<&str> = names.iter().map(String::as_str).collect();
            if let Ok((Def::Dimension(d), n)) = scope.tree.path(scope.module, &segs)
                && n == segs.len()
            {
                out.push((*i, scope.tree.dimensions[d].dim.clone()));
            }
        }
    }
    out
}

pub(crate) fn preds_of(
    item: &SyntaxNode,
    bounded: &[(usize, SyntaxNode)],
    scope: &Scope,
    ds: &mut Vec<Diagnostic>,
) -> Vec<Pred> {
    let mut out: Vec<Pred> = Vec::new();
    for (i, node) in bounded {
        let ty = Ty::Param(ParamId::new(*i), scope.params[*i].name.as_str().into());
        // Each parameter's bounds see those of the parameters before it:
        // `impl<I: Iterator, F: FnMut(I::Item) -> B>`.
        let mut seen = scope.preds.to_vec();
        seen.extend(out.iter().cloned());
        let inner = Scope {
            preds: &seen,
            ..scope.clone()
        };
        let found = bounds(node, &ty, &inner, ds);
        out.extend(found);
    }
    if let Some(w) = item.child(K::WHERE_CLAUSE) {
        // The `where` clause sees the parameters' own bounds: `F::Fails` through `F: Fn(…)`.
        let mut seen = scope.preds.to_vec();
        seen.extend(out.iter().cloned());
        let inner = Scope {
            preds: &seen,
            ..scope.clone()
        };
        for p in w.children().filter(|c| c.kind() == K::WHERE_PRED) {
            let Some(t) = p.children().find_map(ast::Type::cast) else {
                continue;
            };
            let ty = resolve_type(&t, &inner, ds);
            out.extend(bounds(&p, &ty, &inner, ds));
        }
    }
    out
}

/// A closure trait written with its parameters, `Fn(A, B) -> R`.
struct ClosureBound<'a> {
    /// The trait's path.
    path: &'a SyntaxNode,
    /// Its parameters and its result.
    sugar: &'a SyntaxNode,
    /// The effects after it, if it names any.
    effects: Option<&'a SyntaxNode>,
    /// Whether the closure is stored: not a parameter of a function.
    stored: bool,
    range: TextRange,
}

/// `Fn(A, B) -> R` (or `FnMut`, `FnOnce`) as a bound on `ty` (`expr.closure.param.1`): the trait
/// for the parameters' tuple, and `FnOnce` with its `Output` fixed (`()` if not written), and its
/// `Fails` too if the bound names its effects (`expr.closure.effects.2`).
fn closure_bound(
    ClosureBound {
        path,
        sugar,
        effects,
        stored,
        range,
    }: ClosureBound<'_>,
    ty: &Ty,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Vec<Pred> {
    let tree = scope.tree;
    let segs: Vec<String> = path_segments(path)
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let names: Vec<&str> = segs.iter().map(String::as_str).collect();
    let found = match tree.path(scope.module, &names) {
        Ok((Def::Trait(t), n)) if n == names.len() => Some(t),
        _ => None,
    };
    let closure_trait = |name| tree.lang(name);
    let Some(t) = found.filter(|t| {
        [
            closure_trait(LangTrait::Fn),
            closure_trait(LangTrait::FnMut),
            closure_trait(LangTrait::FnOnce),
        ]
        .contains(&Some(*t))
    }) else {
        diags.push(Diagnostic::error(
            Code::E0401,
            range,
            "only the closure traits `Fn`, `FnMut` and `FnOnce` are written with `(…) -> …`",
        ));
        return Vec::new();
    };
    let args = type_list(sugar, scope, diags);
    let output = sugar
        .children()
        .filter(|c| c.kind() != K::TYPE_LIST)
        .find_map(ast::Type::cast)
        .map_or(Ty::Unit, |t| resolve_type(&t, scope, diags));
    let from = bound_sources(sugar, &args, tree, diags);
    let args: Arc<[Ty]> = vec![Ty::tuple(args)].into();
    let trait_ref = |t: TraitId| TraitRef {
        trait_: t,
        name: tree.traits[t].name.as_str().into(),
        args: args.clone(),
    };
    let once = closure_trait(LangTrait::FnOnce).expect("the prelude's `FnOnce`");
    // The control effects the bound lists (`expr.closure.control.1`).
    let control = effects.map_or(0, |e| bound_effects(e, scope, &mut Vec::new()).control);
    vec![
        Pred {
            ty: ty.clone(),
            trait_ref: trait_ref(t),
            assoc: Vec::new(),
            control,
            from: from.clone(),
            range,
        },
        Pred {
            ty: ty.clone(),
            trait_ref: trait_ref(once),
            assoc: match effects.map(|e| bound_effects(e, scope, diags)) {
                Some(fx) => {
                    // A closure's needs are met where it is written, so neither a bound nor a
                    // stored closure's type lists them (`expr.closure.effects.1`,
                    // `expr.closure.stored.1`).
                    for (need, at) in &fx.needs {
                        let what = if stored {
                            "a stored closure owns what it captures, so it uses no handler: \
                             its type lists"
                        } else {
                            "a closure parameter's needs are met where the closure is \
                             written, so its bound lists"
                        };
                        diags.push(Diagnostic::error(
                            Code::E0609,
                            *at,
                            format!(
                                "{what} only `fail` and the control effects, not `{}`",
                                crate::check::show_effect(need)
                            ),
                        ));
                    }
                    vec![(0, output), (1, fx.fails)]
                }
                None => vec![(0, output)],
            },
            control,
            from,
            range,
        },
    ]
}

/// The `from` clauses of the closure bound whose parameters and result are `sugar`: of each
/// argument with one, its place among `args` and the parameters it names, of the function the
/// bound is on (`view.borrow.6`). The names are checked with the function's parameters.
fn bound_sources(
    sugar: &SyntaxNode,
    args: &[Ty],
    tree: &ItemTree,
    diags: &mut Vec<Diagnostic>,
) -> Vec<(u32, Vec<u32>)> {
    let mut out = Vec::new();
    let mut at = 0;
    for c in (sugar.child(K::TYPE_LIST).iter()).flat_map(|l| l.children().collect::<Vec<_>>()) {
        if ast::Type::can_cast(c.kind()) {
            at += 1;
        }
        if c.kind() != K::FROM_CLAUSE || at == 0 {
            continue;
        }
        // The function whose own bound it is: not a type's, an impl's or a result's.
        let function = (sugar.ancestors().skip(1))
            .find(|a| {
                !matches!(
                    a.kind(),
                    K::BOUND
                        | K::TYPE_PARAM
                        | K::GENERIC_PARAMS
                        | K::WHERE_PRED
                        | K::WHERE_CLAUSE
                        | K::IMPL_TYPE
                        | K::EFFECT_TYPE
                        | K::PARAM
                        | K::PARAM_LIST
                )
            })
            .and_then(ast::FnItem::cast);
        let Some(function) = function else {
            diags.push(Diagnostic::error(
                Code::E0310,
                c.text_range(),
                "a closure's argument is `from` a parameter only in a bound of a function's own: \
                 of its type parameter, or its `impl Fn…` parameter",
            ));
            continue;
        };
        let arg = &args[at - 1];
        if !tree.is_view(arg) && !arg.has_error() {
            diags.push(Diagnostic::error(
                Code::E0310,
                c.text_range(),
                format!(
                    "`{arg}` is not declared a borrow or a view, so it is `from` no parameter (a \
                     closure keeps what it is given for a type parameter as it is)"
                ),
            ));
            continue;
        }
        let names = crate::collect::param_names(&function);
        let from = (crate::collect::sources(&c))
            .filter_map(|t| names.iter().position(|n| n.as_deref() == Some(t.text())))
            .map(|i| i.fit::<u32>())
            .collect();
        out.push((at.fit::<u32>() - 1, from));
    }
    out
}

/// The effects a closure's bound or type names (`expr.closure.effects.2`).
pub(crate) struct BoundEffects {
    /// Its errors: those of `fail(…)`, and the effect variables (`with E`), which stand for
    /// error sets.
    pub fails: Ty,
    /// The control effects.
    pub control: crate::items::Control,
    /// The handlers' effects it names, which are errors (E0609).
    pub needs: Vec<(Ty, TextRange)>,
}

/// The effects of `with …` (a `TYPE_EFFECTS` node) on a closure's bound or type.
fn bound_effects(node: &SyntaxNode, scope: &Scope, diags: &mut Vec<Diagnostic>) -> BoundEffects {
    let mut members: Vec<Ty> = Vec::new();
    let mut control = 0;
    let mut needs = Vec::new();
    for e in node.children().filter(|c| c.kind() == K::EFFECT) {
        let bit = if e.token(K::SUSPEND_KW).is_some() {
            crate::items::SUSPEND
        } else if e.token(K::SPAWN_KW).is_some() {
            crate::items::SPAWN
        } else {
            0
        };
        if bit != 0 {
            if control & bit != 0 {
                diags.push(Diagnostic::error(
                    Code::E0606,
                    e.text_range(),
                    "an effect is listed once",
                ));
            }
            control |= bit;
            continue;
        }
        if e.token(K::FAIL_KW).is_some() {
            for t in e.child(K::ERROR_TYPES).into_iter().flat_map(|ts| {
                ts.children()
                    .filter_map(ast::Type::cast)
                    .collect::<Vec<_>>()
            }) {
                // A set named here is its members.
                for ty in resolve_type(&t, scope, diags).members() {
                    if crate::collect::error_type(&ty, t.syntax().text_range(), &members, diags) {
                        members.push(ty);
                    }
                }
            }
            continue;
        }
        let Some(t) = e.children().find_map(ast::Type::cast) else {
            diags.push(Diagnostic::unsupported(e.text_range(), "this effect"));
            continue;
        };
        // An effect variable: a type parameter standing for the closure's errors.
        if let ast::Type::Path(_) = &t
            && let Some(path) = t.syntax().child(K::PATH)
            && let Some(segs) = path_segments(&path)
            && segs.len() == 1
            && let Some(p) = scope.param(&segs[0].name)
        {
            members.push(p);
            continue;
        }
        needs.push((effect_type(&t, scope, diags), e.text_range()));
    }
    BoundEffects {
        fails: Ty::errors(members),
        control,
        needs,
    }
}

/// The bounds `node` (a `TYPE_PARAM`, `WHERE_PRED` or trait item) puts on `ty`: its `BOUND`
/// children.
pub(crate) fn bounds(
    node: &SyntaxNode,
    ty: &Ty,
    scope: &Scope,
    diags: &mut Vec<Diagnostic>,
) -> Vec<Pred> {
    let mut out = Vec::new();
    for b in node.children().filter(|c| c.kind() == K::BOUND) {
        let Some(path) = b.child(K::PATH) else {
            continue;
        };
        if let Some(sugar) = b.child(K::FN_SUGAR) {
            // Its effects: in a parameter's or a `where` clause's bound, after the sugar; in
            // `impl Fn() with E` and `dyn Fn() with E`, the type's.
            let effects = sugar.child(K::TYPE_EFFECTS).or_else(|| {
                matches!(node.kind(), K::IMPL_TYPE | K::DYN_TYPE)
                    .then(|| node.parent())
                    .flatten()
                    .filter(|p| p.kind() == K::EFFECT_TYPE)
                    .and_then(|p| p.child(K::TYPE_EFFECTS))
            });
            // A returned closure is a stored one: its type lists no handler
            // (`expr.closure.result.1`).
            let returned =
                node.kind() == K::IMPL_TYPE && node.ancestors().any(|a| a.kind() == K::RET_TYPE);
            out.extend(closure_bound(
                ClosureBound {
                    path: &path,
                    sugar: &sugar,
                    effects: effects.as_ref(),
                    stored: returned,
                    range: b.text_range(),
                },
                ty,
                scope,
                diags,
            ));
            continue;
        }
        // A dimension bounds a function's unit parameter (`unit.param.3`), as `dim_bounds`
        // reads it; nothing else.
        let names: Vec<String> = path_segments(&path)
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.name)
            .collect();
        let segs: Vec<&str> = names.iter().map(String::as_str).collect();
        if let Ok((Def::Dimension(_), n)) = scope.tree.path(scope.module, &segs)
            && n == segs.len()
        {
            if !fn_unit_param(node, ty, scope) {
                diags.push(Diagnostic::error(
                    Code::E0401,
                    b.text_range(),
                    format!(
                        "`{}` is a dimension, which bounds only a function's unit parameter: \
                         `fn f<U: {0}>(x: f64[U])`",
                        names.join("::")
                    ),
                ));
            }
            continue;
        }
        // A default argument naming `Self` names what is bounded (`T: Add` is `T: Add<T>`).
        let bounded = Scope {
            default_self: Some(ty.clone()),
            ..scope.clone()
        };
        if let Some((trait_ref, assoc)) = trait_path(&path, &bounded, diags) {
            out.push(Pred {
                ty: ty.clone(),
                trait_ref,
                assoc,
                control: 0,
                from: Vec::new(),
                range: b.text_range(),
            });
        }
    }
    out
}

/// What `config.NAME` is as a value in `module` (`comptime.config.3`): its mod's, or why it has
/// none. `None` where `config` is an item of the module's that has a value.
pub(crate) fn config_value(
    tree: &ItemTree,
    module: ModuleId,
    name: &str,
) -> Option<Result<ConfigValue, String>> {
    if let Ok((Def::Fn(_), _)) = tree.path(module, &["config"]) {
        return None;
    }
    let config = tree
        .mods
        .get(tree.modules[module].mod_)
        .map_or(&[][..], |m| &m.config[..]);
    let found = config.iter().find(|(n, _)| n == name);
    Some(found.map(|(_, v)| v.clone()).ok_or_else(|| {
        format!(
            "the mod's configuration has no `{name}`: its manifest's `[config]` declares its \
             values"
        )
    }))
}

/// [`config_value`], of a number.
pub(crate) fn config_int(
    tree: &ItemTree,
    module: ModuleId,
    name: &str,
) -> Option<Result<i64, String>> {
    Some(config_value(tree, module, name)?.and_then(|v| match v {
        ConfigValue::Int(n) => Ok(n),
        v => Err(format!(
            "`config.{name}` is of type `{}`, not `int`",
            v.type_name()
        )),
    }))
}

/// Whether `cond`, an `if const` condition that chooses a type or items of `module` outside a
/// template, holds for what `tree`'s program is checked for (`comptime.config.type.1`).
fn setting_holds(
    tree: &ItemTree,
    module: ModuleId,
    cond: &ast::Expr,
) -> Result<bool, (TextRange, String)> {
    let config = tree
        .mods
        .get(tree.modules[module].mod_)
        .map_or(&[][..], |m| &m.config[..]);
    let target = tree
        .target
        .unwrap_or_else(moddil_syntax::target::Target::host);
    decide(cond, &target, config)
}

/// Whether `cond`, an `if const` condition that chooses a type or items outside a template,
/// holds for `target` and the values `config` of its mod's configuration.
pub(crate) fn decide(
    cond: &ast::Expr,
    target: &moddil_syntax::target::Target,
    config: &[(String, ConfigValue)],
) -> Result<bool, (TextRange, String)> {
    let at = cond.syntax().text_range();
    let pred = moddil_syntax::target::Pred::from_expr(cond)?;
    if pred.has_debug() {
        return Err((
            at,
            "`target.debug` decides code, not a type or an item: a debug build has the types \
             and the items a release build has"
                .to_string(),
        ));
    }
    let pred = pred.configured(config).map_err(|why| (at, why))?;
    Ok(pred.eval(target))
}

/// The items among `parent`'s children that a build has (`comptime.config.item.1`): each as it
/// is, but an `if const` among them, which is the items of the branch `holds` takes, if any.
/// A condition `holds` cannot decide takes neither branch.
pub(crate) fn chosen_items(
    parent: &SyntaxNode,
    holds: &mut dyn FnMut(&ast::Expr) -> Option<bool>,
) -> Vec<SyntaxNode> {
    let mut out = Vec::new();
    for c in parent.children() {
        if c.kind() == K::ITEM_IF {
            chosen_branch(&c, holds, &mut out);
        } else {
            out.push(c);
        }
    }
    out
}

/// The items of the branch of `item_if` that `holds` takes, onto `out`.
fn chosen_branch(
    item_if: &SyntaxNode,
    holds: &mut dyn FnMut(&ast::Expr) -> Option<bool>,
    out: &mut Vec<SyntaxNode>,
) {
    let Some(taken) = item_if
        .children()
        .find_map(ast::Expr::cast)
        .and_then(|c| holds(&c))
    else {
        return;
    };
    let mut branches = item_if
        .children()
        .filter(|c| matches!(c.kind(), K::ITEM_BLOCK | K::ITEM_IF));
    let branch = if taken {
        branches.next()
    } else {
        branches.nth(1)
    };
    match branch {
        Some(b) if b.kind() == K::ITEM_IF => chosen_branch(&b, holds, out),
        Some(b) => out.extend(chosen_items(&b, holds)),
        None => {}
    }
}
