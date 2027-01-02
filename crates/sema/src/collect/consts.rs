//! The values of the const items collected, folded from their initialisers, which the types of the
//! program may name.

use std::collections::{BTreeMap, HashMap};

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use crate::constfold::{self, Name};
use crate::items::{Def, ItemTree};
use crate::ty::ConstValue;
use crate::{Evaluated, FnId, ModuleId, Ty, constvalue};

use super::{Collector, Site};

impl Collector<'_> {
    /// The value of each free `int` const item whose initialiser folds from its syntax
    /// (`generic.const.3`), the first of `fns` being function `first`.
    pub(super) fn const_values(&mut self, first: usize, fns: &[Site]) {
        let consts: HashMap<FnId, (ModuleId, SyntaxNode)> = fns
            .iter()
            .enumerate()
            .filter(|(_, (src, _, node))| {
                node.kind() == K::CONST_ITEM
                    && src.is_file()
                    && node
                        .children()
                        .find_map(ast::Type::cast)
                        .is_some_and(|t| t.syntax().text() == "int")
            })
            .map(|(k, (_, module, node))| (FnId::new(first + k), (*module, node.clone())))
            .collect();
        let mut items = IntConsts {
            tree: &self.tree,
            consts: &consts,
            done: BTreeMap::new(),
            seen: Vec::new(),
        };
        for &f in consts.keys() {
            let _ = items.fold(f);
        }
        for (f, value) in items.done {
            self.tree.consts.found_int(f, value);
        }
    }

    /// The value of each free const item of a type a const parameter may have other than `int`
    /// (`bool`, `char`, `&str`, a struct or an enum), folded from its initialiser
    /// (`generic.const.5`), the first of `fns` being function `first`.
    pub(super) fn const_data(&mut self, first: usize, fns: &[Site]) {
        let mut consts = HashMap::new();
        for (k, (src, module, node)) in fns.iter().enumerate() {
            if node.kind() != K::CONST_ITEM || !src.is_file() {
                continue;
            }
            self.enter(*src, *module);
            if let Some(ty) = node
                .children()
                .find_map(ast::Type::cast)
                .and_then(|t| self.const_param_ty(&t))
                .filter(|t| *t != Ty::Int)
            {
                consts.insert(FnId::new(first + k), (*module, node.clone(), ty));
            }
        }
        let mut items = ItemConsts {
            tree: &self.tree,
            consts: &consts,
            done: BTreeMap::new(),
            seen: Vec::new(),
            module: ModuleId::new(0),
        };
        let mut keys: Vec<FnId> = consts.keys().copied().collect();
        keys.sort_unstable();
        for f in keys {
            let _ = items.fold(f);
        }
        for (f, value) in items.done {
            self.tree.consts.found_other(f, value);
        }
    }
}

/// The free `int` const items, folded as they are needed (`generic.const.3`).
struct IntConsts<'a> {
    tree: &'a ItemTree,
    /// Each such item's module and node, by its function's index.
    consts: &'a HashMap<FnId, (ModuleId, SyntaxNode)>,
    /// Those folded, beside those of the tree this is collected on.
    done: BTreeMap<FnId, Result<i64, String>>,
    /// Those being folded, so one naming itself is not followed forever.
    seen: Vec<FnId>,
}

impl IntConsts<'_> {
    /// What is known of `f` already.
    fn known(&self, f: FnId) -> Option<Result<i64, String>> {
        self.done
            .get(&f)
            .cloned()
            .or_else(|| self.tree.consts.int(f))
    }

    /// Const item `f`'s value, folded from its initialiser, with the others it names first.
    fn fold(&mut self, f: FnId) -> Result<i64, String> {
        if let Some(v) = self.known(f) {
            return v;
        }
        if self.seen.contains(&f) {
            return Err("it is defined by itself".to_string());
        }
        let Some((module, node)) = self.consts.get(&f) else {
            return Err("it is not an `int` const".to_string());
        };
        let Some(init) = node.children().find_map(ast::Expr::cast) else {
            return Err("it has no value".to_string());
        };
        self.seen.push(f);
        let v = constfold::fold(&init, &mut |name| match name {
            Name::Path(segs) => {
                let names: Vec<&str> = segs.iter().map(String::as_str).collect();
                match self.tree.path(*module, &names) {
                    Ok((Def::Fn(g), n))
                        if n == segs.len()
                            && (self.consts.contains_key(&g) || self.known(g).is_some()) =>
                    {
                        Some(self.fold(g))
                    }
                    _ => None,
                }
            }
            Name::Call(range) => self.tree.call_length(*module, range),
            Name::Config(name) => crate::resolve::config_int(self.tree, *module, name),
        });
        self.seen.pop();
        self.done.insert(f, v.clone());
        v
    }
}

/// The const items whose values const arguments of types other than `int` may name, folded as
/// they are needed (`generic.const.5`).
struct ItemConsts<'a> {
    tree: &'a ItemTree,
    /// Each such item's module, node and type, by its function's index.
    consts: &'a HashMap<FnId, (ModuleId, SyntaxNode, Ty)>,
    /// Those folded, beside those of the tree this is collected on.
    done: BTreeMap<FnId, Result<ConstValue, String>>,
    /// Those being folded, so one naming itself is not followed forever.
    seen: Vec<FnId>,
    /// The module of the item being folded.
    module: ModuleId,
}

impl ItemConsts<'_> {
    /// What is known of `f` already.
    fn known(&self, f: FnId) -> Option<Result<ConstValue, String>> {
        (self.done.get(&f).cloned()).or_else(|| self.tree.consts.other(f))
    }

    fn fold(&mut self, f: FnId) -> Result<ConstValue, String> {
        if let Some(v) = self.known(f) {
            return v;
        }
        if self.seen.contains(&f) {
            return Err("it is defined by itself".to_string());
        }
        let Some((module, node, ty)) = self.consts.get(&f).cloned() else {
            return Err("it holds no value a const parameter may have".to_string());
        };
        let Some(init) = node.children().find_map(ast::Expr::cast) else {
            return Err("it has no value".to_string());
        };
        if let Err(why) = constvalue::valued(self.tree, &ty, &mut Vec::new()) {
            self.done.insert(f, Err(why.clone()));
            return Err(why);
        }
        self.seen.push(f);
        let outer = std::mem::replace(&mut self.module, module);
        let at = constvalue::At {
            tree: self.tree,
            module,
        };
        let mut v = constvalue::value(&init, Some(&ty), at, self);
        // One whose initialiser is code was run before the program was collected.
        if v.is_err()
            && let Some(file) = self.tree.modules[module].file
            && let Some(ran) = self.tree.consts.ran(file, &self.tree.fns[f].name)
        {
            v = ran
                .clone()
                .and_then(|ran| constvalue::ran(self.tree, &ty, &ran));
        }
        self.module = outer;
        self.seen.pop();
        self.done.insert(f, v.clone());
        v
    }
}

impl constvalue::Consts for ItemConsts<'_> {
    fn int(&mut self, name: Name<'_>) -> Option<Result<i64, String>> {
        match name {
            Name::Path(segs) => {
                let names: Vec<&str> = segs.iter().map(String::as_str).collect();
                match self.tree.path(self.module, &names) {
                    Ok((Def::Fn(g), n)) if n == segs.len() => self.tree.consts.int(g),
                    _ => None,
                }
            }
            Name::Call(range) => self.tree.call_length(self.module, range),
            Name::Config(name) => crate::resolve::config_int(self.tree, self.module, name),
        }
    }

    fn call(&mut self, range: TextRange) -> Option<Result<Evaluated, String>> {
        self.tree.call_value(self.module, range)
    }

    fn item(&mut self, f: FnId) -> Option<Result<ConstValue, String>> {
        (self.consts.contains_key(&f) || self.known(f).is_some()).then(|| self.fold(f))
    }
}
