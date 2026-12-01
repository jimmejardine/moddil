//! The components' generated code (`dist.remote.1`), added to the derived source: each
//! component's client and `__serve`, and the `serve` of the root module of each mod with
//! components, as [`moddil_syntax::component_code`] writes them. Only a mod that depends on
//! `moddil/remote` (as `remote`) gets it: the code names it.

use moddil_syntax::{SyntaxNode, TextRange};

use crate::derive::Expansion;
use crate::items::Src;

/// A file of the program: its index, its mod, its module's path, its syntax, and whether its mod
/// depends on `remote`.
pub(crate) struct File<'a> {
    pub(crate) index: u32,
    pub(crate) mod_: u32,
    pub(crate) module: &'a [String],
    pub(crate) root: SyntaxNode,
    pub(crate) remote: bool,
}

/// Appends `item` to `out`, from `src` at `at`; `named`, if its name is declared.
fn push(out: &mut Expansion, item: &str, src: Src, at: TextRange, named: bool) {
    let start = out.text.len() as u32;
    out.text.push_str(item);
    let end = out.text.len() as u32;
    out.text.push('\n');
    out.origins.push((TextRange::new(start, end), src, at));
    out.components.push(TextRange::new(start, end));
    if named {
        out.named.push(TextRange::new(start, end));
    }
}

/// The code of the components among `files`, appended to `out`.
pub(crate) fn expand(files: &[File<'_>], out: &mut Expansion) {
    let mut by_mod: Vec<(u32, String)> = Vec::new();
    for file in files.iter().filter(|f| f.remote) {
        let Some(code) = moddil_syntax::component_code(&file.root, file.module) else {
            continue;
        };
        let src = Src::File(file.index);
        for (item, named) in &code.items {
            push(out, item, src, code.attr, *named);
        }
        by_mod.push((file.mod_, file.module.join("::")));
    }
    // Each mod's `serve`, in its root module.
    for root in files.iter().filter(|f| f.module.is_empty() && f.remote) {
        let components: Vec<String> = by_mod
            .iter()
            .filter(|(m, _)| *m == root.mod_)
            .map(|(_, c)| c.clone())
            .collect();
        if components.is_empty() {
            continue;
        }
        let at = root
            .root
            .children()
            .next()
            .map_or(TextRange::new(0, 0), |n| n.text_range());
        let item = moddil_syntax::serve_code(&components);
        push(out, &item, Src::File(root.index), at, true);
    }
}
