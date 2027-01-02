//! The properties a mod with `contracts = "tested"` has without them written
//! (`test.property.8`): one for each of its functions with contracts that no property with an
//! empty block is for, and whose parameters values can be made for.

use crate::{FileId, FnId, ModId, ModuleId};
use moddil_syntax::ast;
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use super::node_at;
use crate::db::{Db, Program};
use crate::items::{Container, Def, FnSig, ItemTree, LangTrait, LangType, TestSig};
use crate::traits::{Answer, Solver};
use crate::ty::{TraitRef, Ty};

/// The most parameters a property has: the longest tuple `prop` makes.
const MOST: usize = 6;

/// The type a value is made of for a parameter of type `ty`: what it borrows, a `String` for
/// `str` and a `Vec` for a slice.
pub(crate) fn made_as(items: &ItemTree, ty: &Ty) -> Ty {
    let Ty::Ref(_, inner) = ty else {
        return ty.clone();
    };
    match &**inner {
        Ty::Str => items.string_ty(),
        Ty::Slice(item) => match items.lang(LangType::Vec) {
            Some(v) => Ty::Adt(v, "Vec".into(), [(**item).clone()].into()),
            None => Ty::Error,
        },
        t => t.clone(),
    }
}

/// The properties of `tree`'s own mod that are not written, given the parse of each of its
/// files.
pub(super) fn properties(
    tree: &ItemTree,
    file: &dyn Fn(FileId) -> Option<SyntaxNode>,
) -> Vec<TestSig> {
    let Some(root) = (tree.modules.iter()).position(|m| m.mod_ == ModId::ROOT) else {
        return Vec::new();
    };
    let prop = [moddil_syntax::DEPS_ROOT, "prop", "Arbitrary"];
    let Ok((Def::Trait(arbitrary), 3)) = tree.path(ModuleId::new(root), &prop) else {
        // The manifest says it needs `prop` (E0704).
        return Vec::new();
    };
    let wanted = [
        Some(arbitrary),
        tree.lang(LangTrait::Clone),
        tree.lang(LangTrait::Debug),
    ];
    let written: std::collections::HashSet<FnId> = (tree.tests.iter())
        .filter(|t| t.bare)
        .filter_map(|t| t.subject)
        .collect();
    let mut roots: std::collections::HashMap<FileId, Option<SyntaxNode>> =
        std::collections::HashMap::new();
    let mut solver = Solver::new(tree, &[]);
    let mut out = Vec::new();
    for (f, sig) in tree.fns.entries() {
        let Some(at) = sig.src.file() else { continue };
        if tree.mod_of(sig.module) != ModId::ROOT || written.contains(&f) || !plain(sig, tree) {
            continue;
        }
        let root = roots.entry(at).or_insert_with(|| file(at));
        let Some(node) = (root.as_ref()).and_then(|r| node_at(r, K::FN_ITEM, sig.node)) else {
            continue;
        };
        if !node.children().any(|c| c.kind() == K::CONTRACT) || left_out(&node) {
            continue;
        }
        let made = sig.params.iter().all(|p| {
            let ty = made_as(tree, &p.ty);
            wanted.iter().flatten().all(|&t| {
                let want = TraitRef {
                    trait_: t,
                    name: tree.traits[t].name.as_str().into(),
                    args: [].into(),
                };
                matches!(solver.implements(&ty, &want), Answer::Yes(_))
            })
        });
        if !made {
            continue;
        }
        out.push(TestSig {
            name: format!("`{}` keeps its contract", path(tree, sig)),
            name_range: sig.name_range,
            file: at,
            // It has no text of its own.
            node: TextRange::new(sig.name_range.start, sig.name_range.start),
            module: sig.module,
            subject: Some(f),
            doc: false,
            instance: None,
            caps: Vec::new(),
            property: true,
            bare: true,
            implied: true,
        });
    }
    out
}

/// Whether a test can call `sig` with values of its parameters, as far as its signature says:
/// one with a body, of the mod's own text, not generic, which needs no handler or `unsafe`.
fn plain(sig: &FnSig, tree: &ItemTree) -> bool {
    let own = match sig.container {
        Container::Free => true,
        Container::Impl(i) => tree.impls[i].trait_ref.is_none(),
        Container::Trait(_) => false,
    };
    own && sig.has_body
        && sig.generics.params.is_empty()
        && sig.params.len() <= MOST
        && sig.effects.is_empty()
        && sig.control == 0
        && sig.origin.is_none()
        && sig.refine().is_none()
        && sig.made().is_none()
        && sig.contract().is_none()
        && sig.select_part().is_none()
        && sig.deriver.is_none()
        && sig.part.is_none()
        && !(sig.is_const_item() || sig.is_default() || sig.is_intrinsic() || sig.is_c())
        && !(sig.unsafe_call || sig.is_kernel() || sig.tag)
}

/// Whether the function `node` is marked `#[prop(skip)]`.
fn left_out(node: &SyntaxNode) -> bool {
    ast::attrs(node).iter().any(is_skip)
}

/// Whether `attr` is `#[prop(skip)]`.
pub(super) fn is_skip(attr: &ast::Attr) -> bool {
    let input = attr.input().map(|i| i.text().to_string());
    attr.is("prop") && input.is_some_and(|i| i.split_whitespace().collect::<String>() == "(skip)")
}

/// `sig`'s name in its mod: `clamp`, `money::Amount::split`.
fn path(tree: &ItemTree, sig: &FnSig) -> String {
    let mut names = tree.modules[sig.module].path.clone();
    if let Container::Impl(i) = sig.container {
        names.push(tree.impls[i].self_ty.to_string());
    }
    names.push(sig.name.clone());
    names.join("::")
}

/// Whether test `t` is run: a property that is not written is not, if what its function needs,
/// worked out from its body (`eff.infer.1`), is more than a test has.
pub fn runs(db: &dyn Db, program: Program, t: &TestSig) -> bool {
    let (true, Some(f)) = (t.implied, t.subject) else {
        return true;
    };
    let needs = &crate::check::effects(db, program).fns[f];
    needs.needs.is_empty() && needs.control == 0
}
