//! Contracts (`dist.contract.1`): each component's schema, its operations with their arguments,
//! results and errors, and the fields or variants of the types those name, as the JSON that
//! `moddil contracts` records in `contracts/<component>.json`. A recorded contract is compared with
//! the code's: a change that code built against the recorded one could not work with is an error
//! (E0709) until the file is recorded again.

use serde_json::{Map, Value, json};

use crate::items::{Container, ItemTree, Placement, Vis};
use crate::{Code, Db, Diagnostic, Program, Ty};

/// A component's contract, as `moddil contracts` writes it.
pub struct Contract {
    /// Its mod.
    pub mod_: u32,
    /// Its name: its module's path, joined with `.` (`shop.api`), and its file's stem.
    pub name: String,
    /// Its schema, as the file's text.
    pub text: String,
}

/// A component whose operations other components call (`dist.remote.1`): its module, its file,
/// and where its `#![component(…)]` is.
struct Component {
    module: u32,
    file: u32,
    attr: moddil_syntax::TextRange,
}

/// The components of `program` that have operations: those other than `client`s, in a mod that
/// depends on `remote`.
fn components(db: &dyn Db, program: Program, items: &ItemTree) -> Vec<Component> {
    let mods = program.mods(db);
    let files = program.files(db);
    let mut out = Vec::new();
    for (m, module) in items.modules.iter().enumerate() {
        let (Some(placement), Some(file)) = (module.component, module.file) else {
            continue;
        };
        let remote = mods
            .get(module.mod_ as usize)
            .is_some_and(|i| i.deps.iter().any(|(n, _)| n == "remote"));
        if placement == Placement::Client || module.path.is_empty() || !remote {
            continue;
        }
        let root = crate::parse(db, files[file as usize].source).syntax();
        let Some(code) = moddil_syntax::component_code(&root, &module.path) else {
            continue;
        };
        out.push(Component {
            module: m as u32,
            file,
            attr: code.attr,
        });
    }
    out
}

/// The schema of component `c`.
fn schema(items: &ItemTree, c: &Component) -> Value {
    let module = &items.modules[c.module as usize];
    let mut operations = Map::new();
    let mut named: Vec<Ty> = Vec::new();
    for sig in &items.fns {
        if sig.module != c.module
            || !sig.src.is_file()
            || sig.vis != Vis::Pub
            || !sig.has_body
            || !matches!(sig.container, Container::Free)
            || sig
                .params
                .iter()
                .any(|p| p.destructures || p.name.is_none())
        {
            continue;
        }
        let params: Vec<Value> = sig
            .params
            .iter()
            .map(|p| {
                named.push(p.ty.clone());
                json!({ "name": p.name.clone().unwrap_or_default(), "type": p.ty.to_string() })
            })
            .collect();
        named.push(sig.ret.clone());
        let errors: Vec<Value> = sig
            .fails
            .members()
            .into_iter()
            .map(|e| {
                named.push(e.clone());
                Value::String(e.to_string())
            })
            .collect();
        operations.insert(
            sig.name.clone(),
            json!({ "params": params, "result": sig.ret.to_string(), "errors": errors }),
        );
    }
    // The types the operations name, and those their fields name, in turn.
    let mut types = Map::new();
    while let Some(t) = named.pop() {
        let mut parts = Vec::new();
        collect_adts(&t, &mut parts);
        for (a, t) in parts {
            let name = t.to_string();
            let adt = &items.adts[a as usize];
            if !adt.src.is_file() || types.contains_key(&name) {
                continue;
            }
            let shape = if adt.is_enum {
                let variants: Vec<Value> = adt
                    .variants
                    .iter()
                    .map(|v| Value::String(v.name.clone()))
                    .collect();
                json!({ "variants": variants })
            } else {
                let fields: Vec<Value> = adt
                    .variants
                    .first()
                    .map(|v| v.fields.as_slice())
                    .unwrap_or_default()
                    .iter()
                    .map(|f| {
                        named.push(f.ty.clone());
                        // Marked only where set, so a recorded contract stays as it was
                        // (`dist.contract.2`).
                        let mut v = json!({ "name": f.name, "type": f.ty.to_string() });
                        if f.default {
                            v["default"] = Value::Bool(true);
                        }
                        if f.deprecated {
                            v["deprecated"] = Value::Bool(true);
                        }
                        v
                    })
                    .collect();
                json!({ "fields": fields })
            };
            types.insert(name, shape);
        }
    }
    let placement = module.component.map_or("", Placement::name);
    json!({
        "component": module.path.join("::"),
        "placement": placement,
        "operations": operations,
        "types": types,
    })
}

/// The ADTs `t` names, itself and its type arguments, each with its type.
fn collect_adts(t: &Ty, out: &mut Vec<(u32, Ty)>) {
    match t {
        Ty::Adt(a, _, args) => {
            out.push((*a, t.clone()));
            for x in args.iter() {
                collect_adts(x, out);
            }
        }
        Ty::Tuple(ts) => ts.iter().for_each(|x| collect_adts(x, out)),
        Ty::Array(x, _) | Ty::Slice(x) | Ty::Ref(_, x) => collect_adts(x, out),
        _ => {}
    }
}

/// Each component's contract, as `moddil contracts` records it.
pub fn contracts(db: &dyn Db, program: Program) -> Vec<Contract> {
    let items = crate::item_tree(db, program);
    components(db, program, items)
        .iter()
        .map(|c| {
            let module = &items.modules[c.module as usize];
            let text = serde_json::to_string_pretty(&schema(items, c)).expect("a JSON value");
            Contract {
                mod_: module.mod_,
                name: module.path.join("."),
                text: text + "\n",
            }
        })
        .collect()
}

/// E0709 for each component whose code breaks its recorded contract.
pub(crate) fn diagnostics(db: &dyn Db, program: Program) -> Vec<Diagnostic> {
    let items = crate::item_tree(db, program);
    let mods = program.mods(db);
    if mods.iter().all(|m| m.contracts.is_empty()) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for c in components(db, program, items) {
        let module = &items.modules[c.module as usize];
        let name = module.path.join(".");
        let Some((_, text)) = mods
            .get(module.mod_ as usize)
            .and_then(|m| m.contracts.iter().find(|(n, _)| *n == name))
        else {
            continue;
        };
        let problems = match serde_json::from_str::<Value>(text) {
            Ok(old) => breaks(&old, &schema(items, &c)),
            Err(e) => vec![format!("`contracts/{name}.json` is not JSON ({e})")],
        };
        if problems.is_empty() {
            continue;
        }
        let d = Diagnostic::error(
            Code::E0709,
            c.attr,
            format!(
                "`{}` breaks its recorded contract, `contracts/{name}.json`: {}; if the change \
                 is deliberate, record it with `moddil contracts`",
                module.path.join("::"),
                problems.join("; ")
            ),
        );
        out.push(d.in_file(c.file));
    }
    out
}

/// A string member of `v`, or empty.
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The `name` and `type` of each entry of list `key` of `v`.
fn named_list(v: &Value, key: &str) -> Vec<(String, String)> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|xs| {
            xs.iter()
                .map(|x| (text(x, "name").to_string(), text(x, "type").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

/// The strings of list `key` of `v`.
fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|xs| {
            xs.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// How schema `new` breaks the recorded `old`: what a caller or a callee built against `old`
/// could not work with.
fn breaks(old: &Value, new: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let empty = Map::new();
    let ops = |v: &Value| v.get("operations").and_then(Value::as_object).cloned();
    let (old_ops, new_ops) = (ops(old).unwrap_or_default(), ops(new).unwrap_or_default());
    for (name, was) in &old_ops {
        let Some(now) = new_ops.get(name) else {
            out.push(format!("operation `{name}` is gone"));
            continue;
        };
        let was_params = named_list(was, "params");
        for (p, t) in named_list(now, "params") {
            match was_params.iter().find(|(q, _)| *q == p) {
                None => out.push(format!("`{name}` takes a new argument, `{p}`")),
                Some((_, u)) if *u != t => {
                    out.push(format!("`{name}`'s argument `{p}` is `{t}`, not `{u}`"));
                }
                Some(_) => {}
            }
        }
        let (r, s) = (text(was, "result"), text(now, "result"));
        if r != s {
            out.push(format!("`{name}` gives `{s}`, not `{r}`"));
        }
        let was_errors = strings(was, "errors");
        for e in strings(now, "errors") {
            if !was_errors.contains(&e) {
                out.push(format!("`{name}` can fail with a new error, `{e}`"));
            }
        }
    }
    let types = |v: &Value| v.get("types").and_then(Value::as_object).cloned();
    let new_types = types(new).unwrap_or_default();
    for (name, was) in types(old).as_ref().unwrap_or(&empty) {
        let Some(now) = new_types.get(name) else {
            continue;
        };
        match (was.get("fields"), now.get("fields")) {
            (Some(_), Some(_)) => {
                let was_fields = named_list(was, "fields");
                let now_fields = named_list(now, "fields");
                let marked = |v: &Value, f: &str, key: &str| {
                    v.get("fields").and_then(Value::as_array).is_some_and(|xs| {
                        xs.iter().any(|x| {
                            text(x, "name") == f
                                && x.get(key).and_then(Value::as_bool) == Some(true)
                        })
                    })
                };
                for (f, t) in &was_fields {
                    match now_fields.iter().find(|(g, _)| g == f) {
                        // A field the recorded contract marks deprecated may go
                        // (`dist.contract.2`).
                        None if marked(was, f, "deprecated") => {}
                        None => out.push(format!("`{name}`'s field `{f}` is gone")),
                        Some((_, u)) if u != t => {
                            out.push(format!("`{name}`'s field `{f}` is `{u}`, not `{t}`"));
                        }
                        Some(_) => {}
                    }
                }
                // A new field a value made without it can still have: an `Option`, or one
                // marked `#[default]` (`dist.contract.2`).
                for (f, t) in &now_fields {
                    if !was_fields.iter().any(|(g, _)| g == f)
                        && !t.starts_with("Option<")
                        && !marked(now, f, "default")
                    {
                        out.push(format!(
                            "`{name}` has a new field, `{f}`, which is neither an `Option` nor                              marked `#[default]`"
                        ));
                    }
                }
            }
            (None, None) => {
                let was_variants = strings(was, "variants");
                let now_variants = strings(now, "variants");
                for v in &was_variants {
                    if !now_variants.contains(v) {
                        out.push(format!("`{name}`'s variant `{v}` is gone"));
                    }
                }
                for v in &now_variants {
                    if !was_variants.contains(v) {
                        out.push(format!("`{name}` has a new variant, `{v}`"));
                    }
                }
            }
            _ => out.push(format!("`{name}` is no longer the same kind of type")),
        }
    }
    out
}
