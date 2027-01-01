//! The fields of tagged literals (`comptime.tag.fields.1`): for each literal whose tag's value
//! implements `TagFields`, the hidden items that give it a `read` into a struct of its fields.
//! Their names are the tag's to say, so the tag runs while the program is collected
//! (`comptime.tag.fields.2`), through the database's [`Evaluator`](crate::Evaluator), on a
//! program of the tag's mod and its dependencies, collected without any literal's fields: so a
//! tag of the literal's own mod runs in that mod as it is before its literals have fields.

use crate::items::LangTrait;
use moddil_cast::Fit;
use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{CORE_ROOT, PRELUDE_ROOT as P, SyntaxKind as K, SyntaxNode, TextRange};

use super::{item_tree_base, parse};
use crate::db::{Program, TagAnswer, TagRequest};
use crate::items::{Def, Src};
use crate::traits::{Answer, Solver};
use crate::{Code, Db, Diagnostic, FileId, ModId, ModuleId, Ty};

/// The hidden items of a program's tagged literals with fields: each line, and the file and
/// range of the literal it is for; and the errors in finding their fields.
#[derive(Clone, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct TagItems {
    pub(crate) lines: Vec<(String, FileId, TextRange)>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

/// The name of the wrapper type a tagged literal at `range` of its file is
/// (`comptime.tag.fields.1`), and of the function that makes one.
pub(crate) fn wrapper_names(range: TextRange) -> (String, String) {
    (
        format!("__Tag_{}_{}", range.start, range.end),
        format!("__tag_{}_{}", range.start, range.end),
    )
}

/// Whether derived impl `node` is a tagged literal's wrapper's (`impl Deref for __Tag_…`, or its
/// own methods): kept although its trait is not one a derive makes.
pub(crate) fn is_wrapper_impl(node: &SyntaxNode) -> bool {
    node.children()
        .any(|t| ast::Type::cast(t.clone()).is_some() && t.text().to_string().starts_with("__Tag_"))
}

/// The hidden items of `program`'s tagged literals with fields.
#[salsa::tracked(returns(ref))]
pub(crate) fn tag_items(db: &dyn Db, program: Program) -> TagItems {
    if let Some(beneath) = super::kept_beneath(db, program) {
        return beneath.tags.clone();
    }
    // Those of the mods a program is collected on: its own mod has none.
    if let Some(under) = super::layer(db, program) {
        return tag_items(db, under).clone();
    }
    let mut out = TagItems::default();
    let files = program.files(db);
    // The literals, found before anything is collected twice: most programs have none.
    let mut literals = Vec::new();
    for (f, file) in files.iter().enumerate() {
        for tok in parse(db, file.source).syntax().tokens() {
            if tok.kind() == K::TAGGED_STRING && !tok.text().starts_with("fmt\"") {
                literals.push((FileId::new(f), tok.text().to_string(), tok.text_range()));
            }
        }
    }
    if literals.is_empty() || db.evaluator().is_none_or(|e| !e.evaluates_tags()) {
        return out;
    }
    let Some(evaluator) = db.evaluator() else {
        return out;
    };
    let tree = item_tree_base(db, program);
    let Some(fields_trait) = tree.lang_ref(LangTrait::TagFields) else {
        return out;
    };
    let mods = program.mods(db);
    for (f, text, range) in literals {
        let Some(module) = tree.modules.iter().position(|m| m.file == Some(f)) else {
            continue;
        };
        let tagged = moddil_syntax::Tagged::of(&text);
        let (tag, lit) = (tagged.tag, tagged.lit);
        let Some(Def::Fn(t)) = tree.lookup(ModuleId::new(module), tag) else {
            continue;
        };
        let sig = &tree.fns[t];
        let str_ref = |t: &Ty| matches!(t, Ty::Ref(false, s) if **s == Ty::Str);
        let takes_text = matches!(sig.params.as_slice(), [p] if str_ref(&p.ty));
        let takes_parts = matches!(sig.params.as_slice(),
            [p] if matches!(&p.ty, Ty::Ref(false, s) if matches!(&**s, Ty::Slice(e) if str_ref(e))));
        if !sig.tag || !sig.is_const || !(takes_text || takes_parts) {
            continue;
        }
        // A tag taking `&[&str]` is called with the literal's parts (`comptime.tag.2`), as
        // written but for its braces: a block's of its lines, dedented, each ending in `\n`, as
        // the literal's lowering gives them.
        let parts = if takes_parts {
            let parts = if !tagged.raw && lit.starts_with("\"\"\"") {
                block_parts(lit)
            } else {
                split_parts(tagged.body().0)
            };
            match parts {
                Some(p) => Some(p),
                None => continue,
            }
        } else {
            None
        };
        if !matches!(
            Solver::new(tree, &[]).implements(&sig.ret, &fields_trait),
            Answer::Yes(_)
        ) {
            continue;
        }
        let Src::File(tf) = sig.src else { continue };
        let home = files[tf.index()].mod_;
        // A tag of the literal's own mod is evaluated in that mod, collected without the fields
        // of its literals (`comptime.tag.fields.2`).
        let own = home == files[f.index()].mod_;
        let value = if parts.is_some() {
            String::new()
        } else {
            match crate::lower::text::string_value(&format!("r{lit}")) {
                Ok(v) => v,
                Err(_) => continue,
            }
        };
        // The tag's mod first, then what it depends on, directly or not.
        let mut order = vec![home];
        let mut i = 0;
        while i < order.len() {
            for &(_, d) in &mods[order[i].index()].deps {
                if !order.contains(&d) {
                    order.push(d);
                }
            }
            i += 1;
        }
        let new = |m: ModId| order.iter().position(|&o| o == m).unwrap_or(0);
        let new = |m: ModId| ModId::new(new(m));
        let request = TagRequest {
            files: files
                .iter()
                .filter(|file| order.contains(&file.mod_))
                .map(|file| {
                    (
                        file.source.path(db).clone(),
                        file.source.text(db).clone(),
                        new(file.mod_),
                        file.module.clone(),
                    )
                })
                .collect(),
            mods: order
                .iter()
                .map(|&m| {
                    let mut info = mods[m.index()].clone();
                    info.deps = info
                        .deps
                        .iter()
                        .map(|(n, d)| (n.clone(), new(*d)))
                        .collect();
                    info
                })
                .collect(),
            module: tree.modules[sig.module].path.clone(),
            tag: tag.to_string(),
            text: value,
            parts,
            own,
        };
        // Where the text starts in the literal: after the tag and its opening quotes.
        let from = range.start + tagged.body().1.fit::<u32>();
        let fields = match evaluator.tag_fields(&request) {
            TagAnswer::Fields(fields) => fields,
            TagAnswer::CompileError(message, s, e) => {
                let clamp = |v: i64| {
                    u32::try_from(v.max(0))
                        .unwrap_or(0)
                        .saturating_add(from)
                        .min(range.end)
                };
                let at = TextRange::new(clamp(s), clamp(e.max(s)));
                out.diagnostics
                    .push(Diagnostic::error(Code::E1010, at, message));
                continue;
            }
            TagAnswer::Failed(why) => {
                out.diagnostics.push(Diagnostic::error(
                    Code::E1004,
                    range,
                    format!("evaluating `{tag}` for this literal's fields failed: {why}"),
                ));
                continue;
            }
        };
        // A field of a type of the tag's module (`comptime.tag.fields.3`), named by a path the
        // literal's module reaches it by: `mod::…` in the tag's own mod, else through the
        // dependency's name.
        let tag_mod_path = if own {
            Some("mod".to_string())
        } else {
            mods[files[f.index()].mod_.index()]
                .deps
                .iter()
                .find(|(_, d)| *d == home)
                .map(|(n, _)| n.clone())
        };
        let local = |ty: &str| -> Option<String> {
            if FIELD_TYPES.contains(&ty) {
                return None;
            }
            // Declared in the tag's module, not imported.
            let declared = match tree.lookup(sig.module, ty) {
                Some(Def::Adt(a)) => tree.adts[a].module,
                Some(Def::Type(t)) => tree.types[t].module,
                _ => return None,
            };
            if declared != sig.module {
                return None;
            }
            let mut path = vec![tag_mod_path.clone()?];
            path.extend(tree.modules[sig.module].path.iter().cloned());
            path.push(ty.to_string());
            Some(path.join("::"))
        };
        if let Some(bad) = bad_names(&fields, &|ty| local(ty).is_some()) {
            out.diagnostics
                .push(Diagnostic::error(Code::E1012, range, bad));
            continue;
        }
        let fields: Vec<(String, bool, String)> = fields
            .into_iter()
            .map(|(n, every, ty)| {
                let ty = local(&ty).unwrap_or(ty);
                (n, every, ty)
            })
            .collect();
        if fields.is_empty() {
            continue;
        }
        for line in items(range, &fields) {
            out.lines.push((line, f, range));
        }
    }
    out
}

/// The parts of a `"""` block literal `lit` for a tag taking `&[&str]`: its lines dedented
/// (`lower::text::block_lines`), each split as `split_parts` splits a line and ending in `\n`, a
/// hole ending a part; `None` if the block or a brace is bad.
fn block_parts(lit: &str) -> Option<Vec<String>> {
    let lines = crate::lower::text::block_lines(lit).ok()?;
    let mut parts = vec![String::new()];
    for line in lines {
        if let Some((_, text)) = line {
            let mut more = split_parts(text)?.into_iter();
            let first = more.next().unwrap_or_default();
            parts.last_mut()?.push_str(&first);
            parts.extend(more);
        }
        parts.last_mut()?.push('\n');
    }
    Some(parts)
}

/// The parts of a literal's text for a tag taking `&[&str]`: split at its holes, `{{` and `}}`
/// braces; `None` if a brace is unmatched (an error the literal reports when lowered).
fn split_parts(inner: &str) -> Option<Vec<String>> {
    let cs: Vec<char> = inner.chars().collect();
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '{' if cs.get(i + 1) == Some(&'{') => {
                cur.push('{');
                i += 2;
            }
            '}' if cs.get(i + 1) == Some(&'}') => {
                cur.push('}');
                i += 2;
            }
            '{' => {
                let mut depth = 1;
                i += 1;
                while i < cs.len() && depth > 0 {
                    match cs[i] {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                if depth != 0 {
                    return None;
                }
                parts.push(std::mem::take(&mut cur));
            }
            '}' => return None,
            c => {
                cur.push(c);
                i += 1;
            }
        }
    }
    parts.push(cur);
    Some(parts)
}

/// The types a tag may give its literal's fields (`comptime.tag.fields.3`): text, where it is,
/// and what the prelude's `FromStr` reads; and a type of the tag's module.
const FIELD_TYPES: &[&str] = &[
    "String", "Match", "int", "i8", "i16", "i32", "i128", "u8", "u16", "u32", "u64", "u128",
    "isize", "usize", "f32", "f64", "bool", "char",
];

/// Why the field names `fields` cannot be a struct's, or their types its fields', if they
/// cannot: `local` says whether a type is one of the tag's module.
fn bad_names(fields: &[(String, bool, String)], local: &dyn Fn(&str) -> bool) -> Option<String> {
    for (i, (name, _, ty)) in fields.iter().enumerate() {
        if !FIELD_TYPES.contains(&ty.as_str()) && !local(ty) {
            return Some(format!(
                "this literal's field `{name}` is of type `{ty}`, which a field is not: \
                 `String`, `Match`, an integer or float type, `bool`, `char`, or a type of the \
                 tag's module"
            ));
        }
        let (tokens, errors) = moddil_syntax::lex(name);
        let one_name = errors.is_empty()
            && tokens.len() == 1
            && tokens[0].kind == K::IDENT
            && !name.starts_with("__");
        if !one_name {
            return Some(format!(
                "this literal's field `{name}` is not a name a field can have"
            ));
        }
        if fields[..i].iter().any(|(n, _, _)| n == name) {
            return Some(format!("this literal has two fields named `{name}`"));
        }
    }
    None
}

/// The range of the tagged literal const `node` holds, if its value is one written as it is
/// (`const DATE: Regex = re"…";`).
pub(crate) fn const_literal(node: &SyntaxNode) -> Option<TextRange> {
    if node.kind() != K::CONST_ITEM {
        return None;
    }
    let init = node.children().find(|c| ast::Expr::can_cast(c.kind()))?;
    let tokens = init.tokens();
    let [tok] = tokens.as_slice() else {
        return None;
    };
    (tok.kind() == K::TAGGED_STRING && !tok.text().starts_with("fmt\"")).then(|| tok.text_range())
}

/// The name of the struct a literal at `range` reads its fields into (`DATE::Fields`).
pub(crate) fn fields_name(range: TextRange) -> String {
    format!("__TagFields_{}_{}", range.start, range.end)
}

/// The hidden items of the literal at `range`, whose fields are `fields`: a wrapper of its
/// value that dereferences to it and reads a text into a struct of the fields, each of its type
/// (`comptime.tag.fields.3`): a `String` as it is, a `Match` from where it is, and another type
/// with `FromStr`, a text it does not read making `read` give `None`.
fn items(range: TextRange, fields: &[(String, bool, String)]) -> Vec<String> {
    let (wrapper, make) = wrapper_names(range);
    let read = fields_name(range);
    let every_has = format!("{P}::unreachable(\"a field every reading has\")");
    // Each field's type as the items name it: the prelude's `String` from the prelude's module,
    // `core`'s `Match` from the built-in `core` mod, a type of the tag's module by its path, and a
    // number by its name, which is no item's.
    let types: Vec<String> = fields
        .iter()
        .map(|(_, _, ty)| match ty.as_str() {
            "Match" => format!("{CORE_ROOT}::text::Match"),
            "String" => format!("{P}::String"),
            ty => ty.to_string(),
        })
        .collect();
    let decls: Vec<String> = fields
        .iter()
        .zip(&types)
        .map(|((n, every, _), ty)| {
            if *every {
                format!("pub {n}: {ty}")
            } else {
                format!("pub {n}: {P}::Option<{ty}>")
            }
        })
        .collect();
    let (some, none) = (format!("{P}::Some"), format!("{P}::None"));
    let inits: Vec<String> = fields
        .iter()
        .zip(&types)
        .enumerate()
        .map(|(i, ((n, every, ty), named))| match (ty.as_str(), *every) {
            ("String", true) => {
                format!("{n}: match parts[{i}].clone() {{ {some}(t) => t, {none} => {every_has} }}")
            }
            ("String", false) => format!("{n}: parts[{i}].clone()"),
            ("Match", true) => format!(
                "{n}: match spans[{i}] {{ {some}((s, e)) => {named}::new(s, e), {none} => \
                 {every_has} }}"
            ),
            ("Match", false) => format!(
                "{n}: match spans[{i}] {{ {some}((s, e)) => {some}({named}::new(s, e)), {none} \
                 => {none} }}"
            ),
            (_, true) => format!(
                "{n}: match parts[{i}].clone() {{ {some}(t) => {{ let r: {P}::Option<{named}> = \
                 {P}::FromStr::from_str(t.as_str()); match r {{ {some}(v) => v, {none} => return \
                 {none} }} }}, {none} => {every_has} }}"
            ),
            (_, false) => format!(
                "{n}: match parts[{i}].clone() {{ {some}(t) => {{ let r: {P}::Option<{named}> = \
                 {P}::FromStr::from_str(t.as_str()); match r {{ {some}(v) => {some}(v), {none} => \
                 return {none} }} }}, {none} => {none} }}"
            ),
        })
        .collect();
    // Where the fields are, for a `Match` field.
    let spans = if fields.iter().any(|(_, _, t)| t == "Match") {
        format!(
            "let spans = match self.value.field_spans(text) {{ {some}(s) => s, {none} => return \
             {none} }}; "
        )
    } else {
        String::new()
    };
    vec![
        format!("pub struct {wrapper}<V> {{ value: V }}"),
        format!("fn {make}<V>(value: V) -> {wrapper}<V> {{ {wrapper} {{ value: value }} }}"),
        format!(
            "impl<V> {P}::Deref for {wrapper}<V> {{ type Output = V; fn deref(&self) -> &V {{ \
             &self.value }} }}"
        ),
        format!(
            "impl<V: {P}::TagFields> {wrapper}<V> {{ pub fn read(&self, text: &str) -> \
             {P}::Option<{read}> {{ match self.value.field_values(text) {{ {some}(parts) => {{ \
             {spans}{some}({read} {{ {} }}) }}, {none} => {none} }} }} }}",
            inits.join(", ")
        ),
        format!("pub struct {read} {{ {} }}", decls.join(", ")),
        format!("impl {P}::Clone for {read} {{ }}"),
        format!(
            "impl {P}::Debug for {read} {{ fn fmt(&self, out: &mut dyn {P}::TextWrite) {{ \
             out.write_str(\"{{ \"); {} out.write_str(\" }}\"); }} }}",
            fields
                .iter()
                .enumerate()
                .map(|(i, (n, _, _))| {
                    let sep = if i == 0 { "" } else { ", " };
                    format!("out.write_str(\"{sep}{n}: \"); {P}::Debug::fmt(&self.{n}, out);")
                })
                .collect::<Vec<_>>()
                .join(" ")
        ),
        format!("impl {P}::PartialEq for {read} {{ }}"),
    ]
}
