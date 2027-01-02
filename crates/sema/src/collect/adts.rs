//! Structs and enums: their names and type parameters first, then their fields and variants.

use moddil_cast::Fit;
use moddil_project::Capability;
use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::derive;
use crate::items::{
    AdtDef, AttrUse, Def, FieldDef, FnKind, FnSig, Generics, LangType, ParamSig, Shape, Src,
    VariantDef, Vis,
};
use crate::resolve::{Scope, preds_of, resolve_type};
use crate::{AdtId, Code, Diagnostic, Ty};

use super::{Collector, name_of, vis_of};

impl Collector<'_> {
    pub(super) fn adt_skeleton(&mut self, src: Src, node: &SyntaxNode) {
        let (name, name_range) = name_of(node);
        let (params, _) = self.params(src, None, node.child(K::GENERIC_PARAMS), &[]);
        let bare = src == Src::Prelude && matches!(name.as_str(), "Option" | "Result");
        let vis = match src {
            Src::File(_) => vis_of(node),
            _ => Vis::Pub,
        };
        let index = self.tree.adts.next_id();
        self.declare(src, &name, Def::Adt(index), vis, name_range);
        if bare {
            // `Some`, `None`, `Ok` and `Err` are the prelude's names too.
            for (k, v) in node
                .child(K::VARIANT_LIST)
                .into_iter()
                .flat_map(|l| l.children().collect::<Vec<_>>())
                .filter(|v| v.kind() == K::VARIANT)
                .enumerate()
            {
                let (n, r) = name_of(&v);
                self.declare(src, &n, Def::Variant(index, k.fit::<u32>()), Vis::Pub, r);
            }
        }
        let placements = self.placement_attr(src, node);
        self.tree.adts.push(AdtDef {
            name,
            name_range,
            src,
            is_enum: node.kind() == K::ENUM_ITEM,
            is_view: node.kind() == K::VIEW_ITEM,
            copy: false,
            generics: Generics {
                params,
                parent: 0,
                preds: Vec::new(),
            },
            variants: Vec::new(),
            bare_variants: bare,
            vis,
            module: self.module,
            root: false,
            repr_c: false,
            packed: false,
            py_export: false,
            shown: None,
            placements,
            linear: node.token(K::LINEAR_KW).is_some(),
            attrs: Vec::new(),
            doc: super::attrs::doc_of(node),
            made: None,
        });
    }

    pub(super) fn adt_fields(&mut self, i: AdtId, src: Src, node: &SyntaxNode) {
        self.unsupported_parts(src, node, true);
        let mut ds = Vec::new();
        // Its const parameters' types, an enum declared after it among them (`generic.const.5`).
        let consts: Vec<SyntaxNode> = node
            .child(K::GENERIC_PARAMS)
            .map(|g| {
                g.children()
                    .filter(|p| p.kind() == K::CONST_PARAM)
                    .collect()
            })
            .unwrap_or_default();
        let mut k = 0;
        for j in 0..self.tree.adts[i].generics.params.len() {
            if !self.tree.adts[i].generics.params[j].konst {
                continue;
            }
            let Some(p) = consts.get(k) else { break };
            k += 1;
            if self.tree.adts[i].generics.params[j].const_ty.is_some() {
                continue;
            }
            let t = p.children().find_map(ast::Type::cast);
            match t.as_ref().and_then(|t| self.const_param_ty(t)) {
                Some(t) => self.tree.adts[i].generics.params[j].const_ty = Some(t),
                None => ds.push(Diagnostic::unsupported(
                    p.text_range(),
                    "a const parameter of a type other than `int`, `bool`, `char`, `&str`, or a \
                     struct or enum without type parameters",
                )),
            }
        }
        let params = self.tree.adts[i].generics.params.clone();
        // Its type parameters' defaults (`generic.default.1`).
        let mut with_defaults = params.clone();
        {
            let scope = Scope {
                params: &params,
                ..self.scope()
            };
            Self::param_defaults(node, 0, &mut with_defaults, &scope, &mut ds);
        }
        self.tree.adts[i].generics.params = with_defaults;
        // Its bounds (`generic.bound.2`), which its fields' types see: `T::Bits` through
        // `T: Variant`.
        let preds = {
            let scope = Scope {
                params: &params,
                ..self.scope()
            };
            preds_of(node, &bounded_params(node), &scope, &mut ds)
        };
        self.tree.adts[i].generics.preds = preds.clone();
        let scope = Scope {
            params: &params,
            preds: &preds,
            ..self.scope()
        };
        let variants = if matches!(node.kind(), K::STRUCT_ITEM | K::VIEW_ITEM) {
            let (name, name_range) = name_of(node);
            vec![variant_def(node, name, name_range, &scope, &mut ds)]
        } else {
            let mut variants: Vec<VariantDef> = Vec::new();
            for v in node
                .child(K::VARIANT_LIST)
                .into_iter()
                .flat_map(|l| l.children().collect::<Vec<_>>())
                .filter(|c| c.kind() == K::VARIANT)
            {
                for a in ast::attrs(&v) {
                    // `#[default]` marks the variant `#[derive(Default)]` gives; one with keys
                    // is for a derive to read, kept with the variant.
                    if !a.is("default") && a.input().is_none() {
                        ds.push(super::attrs::not_read(&a));
                    }
                }
                if v.token(K::EQ).is_some() {
                    ds.push(Diagnostic::unsupported(
                        v.text_range(),
                        "an explicit discriminant",
                    ));
                }
                let (name, name_range) = name_of(&v);
                if let Some(first) = variants.iter().find(|x| x.name == name && !name.is_empty()) {
                    ds.push(
                        Diagnostic::error(
                            Code::E0103,
                            name_range,
                            format!("the variant `{name}` is defined more than once"),
                        )
                        .with_label(first.name_range, "first defined here"),
                    );
                }
                variants.push(variant_def(&v, name, name_range, &scope, &mut ds));
            }
            variants
        };
        // Attributes: derives, and `#[root_capability]` on the struct of a stub mod or of one
        // with the `os` capability (`main.root.1`).
        let mut copy = false;
        let mut attrs: Vec<AttrUse> = Vec::new();
        let stub = src.is_file()
            && self
                .tree
                .mods
                .get(self.tree.mod_of(self.module))
                .is_some_and(|m| m.stub || m.capabilities.has(Capability::Os));
        for attr in ast::attrs(node) {
            let path = attr.path();
            let input = attr
                .input()
                .map(|t| t.text().replace(char::is_whitespace, ""));
            if path == ["root_capability"] && stub && node.kind() == K::STRUCT_ITEM {
                self.tree.adts[i].root = true;
            } else if path == ["repr"]
                && input.as_deref() == Some("(C)")
                && node.kind() == K::STRUCT_ITEM
            {
                // C's layout (`ffi.repr.1`).
                self.tree.adts[i].repr_c = true;
            } else if path == ["repr"]
                && input.as_deref() == Some("(packed)")
                && node.kind() == K::STRUCT_ITEM
            {
                // Its fields packed to their bits (`num.packed.1`).
                self.tree.adts[i].packed = true;
            } else if path == ["export"]
                && input.as_deref() == Some("(python)")
                && node.kind() == K::STRUCT_ITEM
            {
                // A Python class (`ffi.python.2`).
                self.tree.adts[i].py_export = true;
            } else if path == ["shown"]
                && self.tree.adts[i].name.starts_with("__Args_")
                && let Some(s) = input
                    .as_deref()
                    .and_then(|s| s.strip_prefix("(\""))
                    .and_then(|s| s.strip_suffix("\")"))
            {
                // How the expansion's hidden struct is shown (`attr.around.args.1`).
                self.tree.adts[i].shown = Some(s.to_string());
            } else if path != ["derive"] && path != ["placement"] {
                // `#[placement(…)]` is read with the struct (`dist.placement.1`). Another with
                // keys is for a derive to read (`comptime.derive.reads.2`), if it is none of
                // the compiler's own.
                let own = [
                    "repr",
                    "export",
                    "shown",
                    "root_capability",
                    "default",
                    "deprecated",
                ]
                .iter()
                .any(|n| attr.is(n));
                let read = if own || attr.input().is_none() {
                    None
                } else {
                    super::attrs::attr_use(&attr, &mut ds)
                };
                match read {
                    Some(a) if attrs.iter().any(|b: &AttrUse| b.name == a.name) => {
                        ds.push(Diagnostic::error(
                            Code::E1013,
                            a.range,
                            format!("`#[{}(…)]` is written twice: its keys go in one", a.name),
                        ));
                    }
                    Some(a) => attrs.push(a),
                    None => ds.push(Diagnostic::unsupported(
                        attr.syntax().text_range(),
                        "this attribute",
                    )),
                }
            }
        }
        self.tree.adts[i].attrs = attrs;
        for (range, names) in derive::derive_attrs(node) {
            for n in &names {
                if !derive::derivable(n) && !self.stub_trait(n) && self.derive_fn(n).is_none() {
                    ds.push(Diagnostic::unsupported(range, &format!("deriving `{n}`")));
                }
            }
            // An enum's default is one of its unit variants, marked `#[default]`.
            if names.iter().any(|n| n == "Default") && node.kind() == K::ENUM_ITEM {
                let marked: Vec<SyntaxNode> = node
                    .child(K::VARIANT_LIST)
                    .into_iter()
                    .flat_map(|l| l.children().collect::<Vec<_>>())
                    .filter(derive::is_default)
                    .collect();
                let unit = |v: &SyntaxNode| {
                    v.child(K::STRUCT_BODY).is_none() && v.child(K::TUPLE_FIELDS).is_none()
                };
                if marked.len() != 1 || !unit(&marked[0]) {
                    ds.push(Diagnostic::error(
                        Code::E0416,
                        range,
                        "an enum derives `Default` from one unit variant marked `#[default]`",
                    ));
                }
            }
            if names.iter().any(|n| n == "Copy") {
                copy = true;
                if !names.iter().any(|n| n == "Clone") {
                    ds.push(Diagnostic::error(
                        Code::E0311,
                        range,
                        "a `Copy` type is also `Clone`: write `#[derive(Copy, Clone)]`",
                    ));
                }
            }
        }
        self.reporter.report(src, None, ds);
        // A derived type's fields are everyone's; so are an enum's variants' fields, which
        // are reached by matching (`mod.vis.2`). The prelude's and `core`'s (`mod.vis.3`) are
        // private to them unless marked `pub`, as a file's are to its module.
        let mut variants = variants;
        if src == Src::Derived || node.kind() == K::ENUM_ITEM {
            for f in variants.iter_mut().flat_map(|v| v.fields.iter_mut()) {
                f.vis = Vis::Pub;
            }
        }
        let def = &mut self.tree.adts[i];
        def.variants = variants;
        def.copy = copy;
        if derive::invariants(node).next().is_some() {
            self.made_fn(i, src, node);
        }
    }

    /// The hidden function that makes the struct `i`, whose invariants `node` has, of its fields'
    /// values (`comptime.template.new.1`).
    fn made_fn(&mut self, i: AdtId, src: Src, node: &SyntaxNode) {
        let def = &self.tree.adts[i];
        let Some(result) = self.tree.lang(LangType::Result) else {
            return;
        };
        let of = vec![def.ty(i), Ty::reference(false, Ty::Str)];
        let ret = self.tree.adts[result].ty_with(result, of);
        let params = (def.variants.iter().flat_map(|v| &v.fields))
            .map(|f| ParamSig {
                name: Some(f.name.clone()),
                mutable: false,
                range: def.name_range,
                ty: f.ty.clone(),
                destructures: false,
                from: Vec::new(),
            })
            .collect();
        let made = FnSig {
            name_range: def.name_range,
            node: node.text_range(),
            params,
            ret,
            has_body: true,
            kind: FnKind::Made(i),
            generics: def.generics.clone(),
            ..FnSig::free("new".to_string(), src, def.module, def.vis)
        };
        let f = self.tree.fns.push(made);
        self.tree.adts[i].made = Some(f);
    }
}

/// A struct's or variant's fields, from its `STRUCT_BODY` or `TUPLE_FIELDS` child.
fn variant_def(
    node: &SyntaxNode,
    name: String,
    name_range: TextRange,
    scope: &Scope,
    diagnostics: &mut Vec<Diagnostic>,
) -> VariantDef {
    let mut fields: Vec<FieldDef> = Vec::new();
    let shape = if let Some(body) = node.child(K::STRUCT_BODY) {
        for m in body.children() {
            // An invariant is the derived `__Invariant`'s (`contract.invariant.1`).
            if m.kind() != K::FIELD {
                continue;
            }
            // `#[default]` and `#[deprecated]` (`dist.contract.2`); another is for a derive
            // to read (`comptime.derive.reads.1`).
            let named = |n: &str| {
                ast::attrs(&m)
                    .iter()
                    .any(|a| a.is(n) && a.input().is_none())
            };
            let (default, deprecated) = (named("default"), named("deprecated"));
            let attrs = super::attrs::attr_uses(&m, &["default", "deprecated"], diagnostics);
            // Its default value (`item.struct.default.1`): the expression after `=`.
            let default_value = m
                .children()
                .filter(|c| ast::Expr::can_cast(c.kind()))
                .last()
                .filter(|_| m.token(K::EQ).is_some())
                .map(|e| (e.text_range(), None));
            let (fname, range) = name_of(&m);
            let ty = match m.children().find_map(ast::Type::cast) {
                Some(t) => field_type(&t, scope, diagnostics),
                None => Ty::Error,
            };
            if let Some(first) = fields.iter().find(|f| f.name == fname) {
                diagnostics.push(
                    Diagnostic::error(
                        Code::E0103,
                        range,
                        format!("the field `{fname}` is declared more than once"),
                    )
                    .with_label(first.range, "first declared here"),
                );
            }
            fields.push(FieldDef {
                name: fname,
                range,
                ty,
                vis: vis_of(&m),
                default,
                deprecated,
                default_value,
                attrs,
                doc: super::attrs::doc_of(&m),
            });
        }
        Shape::Named
    } else if let Some(list) = node.child(K::TUPLE_FIELDS) {
        for (i, f) in list
            .children()
            .filter(|c| c.kind() == K::TUPLE_FIELD)
            .enumerate()
        {
            let attrs = super::attrs::attr_uses(&f, &[], diagnostics);
            let ty = match f.children().find_map(ast::Type::cast) {
                Some(t) => field_type(&t, scope, diagnostics),
                None => Ty::Error,
            };
            fields.push(FieldDef {
                name: i.to_string(),
                range: f.text_range(),
                ty,
                vis: vis_of(&f),
                default: false,
                deprecated: false,
                default_value: None,
                attrs,
                doc: super::attrs::doc_of(&f),
            });
        }
        Shape::Tuple
    } else {
        Shape::Unit
    };
    VariantDef {
        name,
        name_range,
        shape,
        fields,
        default: node.kind() == K::VARIANT && derive::is_default(node),
        attrs: if node.kind() == K::VARIANT {
            let mut found = Vec::new();
            for a in ast::attrs(node).iter().filter(|a| a.input().is_some()) {
                match super::attrs::attr_use(a, diagnostics) {
                    Some(a) => found.push(a),
                    None => diagnostics.push(super::attrs::not_read(a)),
                }
            }
            found
        } else {
            Vec::new()
        },
        doc: super::attrs::doc_of(node),
    }
}

/// A field's type: borrows and views are second-class, so only a view's field can hold one
/// (E0309). A field of a struct written beside this one is looked at where it is written, and
/// not again here.
fn field_type(t: &ast::Type, scope: &Scope, diagnostics: &mut Vec<Diagnostic>) -> Ty {
    let ty = resolve_type(t, scope, diagnostics);
    let in_view = t.syntax().ancestors().any(|a| a.kind() == K::VIEW_ITEM);
    if !in_view && scope.tree.shows_view(&ty, scope.collecting) {
        diagnostics.push(Diagnostic::error(
            Code::E0309,
            t.syntax().text_range(),
            "a field cannot hold a borrow or a view: borrows live only in parameters, locals \
             and views (`view Name { … }`)",
        ));
        return Ty::Error;
    }
    ty
}

/// An item's type parameters that may have bounds, each with its index among the item's
/// parameters (a const parameter has one too, and no bounds).
fn bounded_params(node: &SyntaxNode) -> Vec<(usize, SyntaxNode)> {
    node.child(K::GENERIC_PARAMS)
        .into_iter()
        .flat_map(|g| g.children().collect::<Vec<_>>())
        .filter(|p| matches!(p.kind(), K::TYPE_PARAM | K::CONST_PARAM))
        .enumerate()
        .filter(|(_, p)| p.kind() == K::TYPE_PARAM)
        .collect()
}
