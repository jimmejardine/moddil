//! A part of a template (`comptime.template.part.1`): a `const fn` with a parameter that is
//! reflected, a `type`, a `field` or a `variant`. Its signature is read here; its body is
//! lowered where a template calls it (`crate::lower`).

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode};

use crate::items::{FnSig, Part, PartParam, Src};
use crate::resolve::{Scope, resolve_type};
use crate::{Code, Diagnostic, Ty};

use super::{Collector, name_of};

/// What a parameter written with type `t` stands for, if it is reflected.
fn reflected(t: &ast::Type) -> Option<PartParam> {
    if t.syntax().kind() == K::TYPE_TYPE {
        return Some(PartParam::Type);
    }
    match t.syntax().text().to_string().trim() {
        "field" => Some(PartParam::Field),
        "variant" => Some(PartParam::Variant),
        _ => None,
    }
}

/// The type `f`'s result is written as, if it has one.
pub(crate) fn result_type(f: &ast::FnItem) -> Option<ast::Type> {
    (f.ret_type()?.syntax().children()).find_map(ast::Type::cast)
}

/// Whether `node` is written as a part of a template: a `const fn` with a reflected parameter
/// that is no derive function, whose result is an `Impl`.
pub(super) fn is_part(node: &SyntaxNode) -> bool {
    let Some(f) = ast::FnItem::cast(node.clone()) else {
        return false;
    };
    node.child_tokens()
        .take_while(|t| t.kind() != K::FN_KW)
        .any(|t| t.kind() == K::CONST_KW)
        && crate::derive::impl_trait(node).is_none()
        && f.params()
            .into_iter()
            .flat_map(|l| l.params().collect::<Vec<_>>())
            .any(|p| p.ty().is_some_and(|t| reflected(&t).is_some()))
}

impl Collector<'_> {
    /// The signature of `node`, a part of a template (`comptime.template.part.1`): each
    /// parameter a name, reflected or a value of a type, with no type parameters, effects or
    /// contracts (E1006).
    pub(super) fn part_sig(&mut self, node: &SyntaxNode, src: Src) -> FnSig {
        let (name, name_range) = name_of(node);
        let mut ds = Vec::new();
        let f = ast::FnItem::cast(node.clone());
        let nodes: Vec<ast::Param> = f
            .as_ref()
            .and_then(ast::FnItem::params)
            .map(|l| l.params().collect())
            .unwrap_or_default();
        // The types it names are resolved for each type it is called for, where it is called:
        // here only to report what is wrong with them for any.
        let var = nodes
            .iter()
            .find(|p| p.ty().and_then(|t| reflected(&t)) == Some(PartParam::Type))
            .and_then(ast::Param::pat)
            .map(|p| p.syntax().text().to_string().trim().to_string())
            .unwrap_or_default();
        let any = Ty::Error;
        let scope = Scope {
            template: Some((&var, &any)),
            ..self.scope()
        };
        let mut params = Vec::new();
        for p in nodes {
            let named = p.pat().filter(|p| {
                matches!(p.syntax().kind(), K::IDENT_PAT | K::PATH_PAT)
                    && !p
                        .syntax()
                        .text()
                        .to_string()
                        .trim()
                        .contains([' ', ':', '('])
            });
            let (Some(pat), Some(ty)) = (named, p.ty()) else {
                ds.push(Diagnostic::error(
                    Code::E1006,
                    p.syntax().text_range(),
                    "a parameter of a part of a template is a name and its type",
                ));
                continue;
            };
            let what = reflected(&ty).unwrap_or_else(|| {
                resolve_type(&ty, &scope, &mut ds);
                PartParam::Value
            });
            params.push((pat.syntax().text().trim().to_string(), what));
        }
        let plain = !node.children().any(|c| {
            matches!(
                c.kind(),
                K::GENERIC_PARAMS | K::WHERE_CLAUSE | K::EFFECT_CLAUSE | K::CONTRACT
            )
        });
        if !plain || f.as_ref().and_then(ast::FnItem::body).is_none() {
            ds.push(Diagnostic::error(
                Code::E1006,
                name_range,
                "a part of a template has a body, and no type parameters, effects or contracts: \
                 its body is the method's that calls it",
            ));
        }
        if let Some(t) = f.as_ref().and_then(result_type) {
            resolve_type(&t, &scope, &mut ds);
        }
        self.reporter.report(src, None, ds);
        let mut sig = FnSig::free(name, src, self.module, super::vis_of(node));
        sig.name_range = name_range;
        sig.node = node.text_range();
        sig.is_const = true;
        sig.part = Some(Part { params });
        sig
    }
}
