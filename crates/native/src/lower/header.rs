//! The C header of a library's `#[export]` functions.

use moddil_sema::{AdtId, Db, FnId, ItemTree, Num, Program, Ty};

/// `ty` as C writes it, in a header.
fn c_type_name(items: &ItemTree, ty: &Ty) -> String {
    match ty {
        Ty::Unit => "void".to_string(),
        Ty::Bool => "bool".to_string(),
        Ty::Int => "int64_t".to_string(),
        Ty::Num(n) => match n {
            Num::I8 => "int8_t",
            Num::U8 => "uint8_t",
            Num::I16 => "int16_t",
            Num::U16 => "uint16_t",
            Num::I32 => "int32_t",
            Num::U32 => "uint32_t",
            Num::U64 => "uint64_t",
            Num::Usize => "size_t",
            Num::Isize => "ptrdiff_t",
            Num::F32 => "float",
            Num::F64 => "double",
            Num::I128 | Num::U128 => "__int128",
            Num::F16 => "_Float16",
            Num::Bf16 => "__bf16",
            // Not a C type: refused where C is called.
            Num::Odd { .. } => n.name(),
        }
        .to_string(),
        Ty::Ptr(m, inner) => {
            let t = c_type_name(items, inner);
            if *m {
                format!("{t} *")
            } else {
                format!("const {t} *")
            }
        }
        Ty::Adt(a, ..) => items.adts[*a].name.clone(),
        // A function pointer (`type.fnptr.1`): `int32_t (*)(const void *, const void *)`; a
        // declaration puts its name after the `*`.
        Ty::FnPtr(ps, r) => {
            let ps: Vec<String> = ps.iter().map(|p| c_type_name(items, p)).collect();
            let ps = if ps.is_empty() {
                "void".to_string()
            } else {
                ps.join(", ")
            };
            format!("{} (*)({ps})", c_type_name(items, r))
        }
        Ty::Refined(..) => c_type_name(items, &items.plain(ty)),
        t => format!("/* {t} */ void"),
    }
}

/// The structs `ty` names, behind its pointers: each once, in `out`.
fn structs_in(ty: &Ty, out: &mut Vec<AdtId>) {
    match ty {
        Ty::Ptr(_, inner) => structs_in(inner, out),
        Ty::FnPtr(ps, r) => {
            for p in ps.iter() {
                structs_in(p, out);
            }
            structs_in(r, out);
        }
        Ty::Adt(a, ..) if !out.contains(a) => out.push(*a),
        _ => {}
    }
}

/// As [`crate::header`].
pub(crate) fn header(db: &dyn Db, program: Program, exports: &[FnId], name: &str) -> String {
    let items = moddil_sema::item_tree(db, program);
    let guard: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    // A type and a name: `int64_t n`, `const Point *p`.
    let decl = |t: &Ty, n: &str| {
        let t = c_type_name(items, t);
        if t.contains("(*)") {
            t.replacen("(*)", &format!("(*{n})"), 1)
        } else if t.ends_with('*') {
            format!("{t}{n}")
        } else {
            format!("{t} {n}")
        }
    };
    let mut out = format!(
        "/* {name}.h: the C ABI of the Moddil mod `{name}`, written by `moddil build --lib`. */\n\
         #ifndef {guard}_H\n#define {guard}_H\n\n#include <stdbool.h>\n#include <stddef.h>\n#include <stdint.h>\n\n"
    );
    let mut structs = Vec::new();
    for &f in exports {
        let sig = &items.fns[f];
        for p in &sig.params {
            structs_in(&p.ty, &mut structs);
        }
        structs_in(&sig.ret, &mut structs);
    }
    for a in &structs {
        let adt = &items.adts[*a];
        if adt.repr_c {
            out.push_str(&format!("typedef struct {} {{\n", adt.name));
            for f in &adt.variants[0].fields {
                out.push_str(&format!("    {};\n", decl(&f.ty, &f.name)));
            }
            out.push_str(&format!("}} {};\n\n", adt.name));
        } else {
            out.push_str(&format!("typedef struct {0} {0};\n\n", adt.name));
        }
    }
    for &f in exports {
        let sig = &items.fns[f];
        let params: Vec<String> = sig
            .params
            .iter()
            .map(|p| decl(&p.ty, p.name.as_deref().unwrap_or("_")))
            .collect();
        let params = if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        };
        out.push_str(&format!("{}({params});\n", decl(&sig.ret, &sig.name)));
    }
    out.push_str(
        "\n/* 1 if the last call into this library on this thread trapped (it then gave C its \
         result\n * type's zero, or its `on_trap` value), else 0. */\nint32_t moddil_trapped(void);\n",
    );
    out.push_str(&format!("\n#endif /* {guard}_H */\n"));
    out
}
