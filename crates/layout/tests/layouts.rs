//! The layouts of a program's types, on each word size.

use moddil_layout::{Layouts, NATIVE_WORD, Scalar, WASM32_WORD};
use moddil_sema::{Database, Item, Program};

/// The layouts of the types `main`'s locals have, by type name.
fn sizes(text: &str, tys: &[&str]) -> Vec<(u32, u32)> {
    sizes_for(text, tys, NATIVE_WORD)
}

/// As [`sizes`], on a target whose pointers are `word`s.
fn sizes_for(text: &str, tys: &[&str], word: Scalar) -> Vec<(u32, u32)> {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let owner = moddil_sema::Owner::new(&db, file, Item::Fn(main));
    let body = moddil_mir::mir(&db, owner).as_ref().expect("checked");
    let mut layouts = Layouts::new(items, word);
    tys.iter()
        .map(|name| {
            let ty = body
                .locals
                .iter()
                .map(|l| &l.ty)
                .find(|t| t.to_string() == *name)
                .unwrap_or_else(|| panic!("no local of type {name}"));
            let l = layouts.of(ty).expect("a layout");
            (l.size, l.align)
        })
        .collect()
}

#[test]
fn layouts_reorder_fields_and_use_niches() {
    let text = "struct P { a: u8, b: int, c: u8 }
        enum E { A, B(int), C }
        fn main() {
            let p = P { a: 1, b: 2, c: 3 };
            let o: Option<bool> = None;
            let oo: Option<Option<bool>> = None;
            let r = 5;
            let or: Option<&int> = Some(&r);
            let e = E::A;
            let c: Option<char> = None;
        }";
    let got = sizes(
        text,
        &[
            "P",
            "Option<bool>",
            "Option<Option<bool>>",
            "Option<&int>",
            "E",
            "Option<char>",
        ],
    );
    assert_eq!(
        got,
        vec![(16, 8), (1, 1), (1, 1), (8, 8), (16, 8), (4, 4)],
        "fields largest first, niches in bool, borrows and char, a tag for E"
    );
}

#[test]
fn wasm32_layouts_have_4_byte_words() {
    let text = "fn main() {
            let r = 5;
            let b: &int = &r;
            let o: Option<&int> = Some(&r);
            let s: &str = \"hi\";
            let n: usize = 3;
            let d: isize = -3;
            let v: Vec<int> = Vec::new();
            let t: (u8, &int) = (1, &r);
        }";
    let tys = [
        "&int",
        "Option<&int>",
        "&str",
        "usize",
        "isize",
        "Vec<int>",
        "(u8, &int)",
    ];
    assert_eq!(
        sizes_for(text, &tys, WASM32_WORD),
        vec![(4, 4), (4, 4), (8, 4), (4, 4), (4, 4), (12, 4), (8, 4)],
        "a pointer, a `usize` and each word of a wide borrow or a `Buf` are 32 bits"
    );
    assert_eq!(
        sizes(text, &tys),
        vec![(8, 8), (8, 8), (16, 8), (8, 8), (8, 8), (24, 8), (16, 8)],
        "and 64 natively"
    );
}

/// A type whose parts add up to more bytes than a `u32` counts is refused, by name, and not
/// laid out with a size that wrapped.
#[test]
fn a_type_of_more_bytes_than_are_counted_is_refused() {
    let text = "struct Pair { a: [u8; 3000000000], b: [u8; 3000000000] }
        enum Either { A([u8; 4294967295]), B([u8; 4294967295]) }
        struct Padded { a: [u8; 4294967295], b: int }
        fn main() {
            let p: Option<&Pair> = None;
            let e: Option<&Either> = None;
            let d: Option<&Padded> = None;
            let t: Option<&([u8; 3000000000], [u8; 3000000000])> = None;
            let a: Option<&[[u8; 65536]; 65536]> = None;
            let fits: Option<&[u8; 4294967295]> = None;
        }";
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let owner = moddil_sema::Owner::new(&db, file, Item::Fn(main));
    let body = moddil_mir::mir(&db, owner).as_ref().expect("checked");
    for word in [NATIVE_WORD, WASM32_WORD] {
        let mut layouts = Layouts::new(items, word);
        let mut refused = Vec::new();
        for l in &body.locals {
            let text = l.ty.to_string();
            let Some(inner) = text
                .strip_prefix("Option<&")
                .and_then(|t| t.strip_suffix('>'))
            else {
                continue;
            };
            let moddil_sema::Ty::Adt(_, _, args) = &l.ty else {
                panic!("an `Option`");
            };
            let moddil_sema::Ty::Ref(_, ty) = &args[0] else {
                panic!("a borrow");
            };
            match layouts.of(ty) {
                Ok(l) => assert_eq!((inner, l.size), ("[u8; 4294967295]", u32::MAX)),
                Err(why) => {
                    assert_eq!(
                        why,
                        format!("a `{inner}`, of more bytes than a `u32` counts")
                    );
                    refused.push(inner.to_string());
                }
            }
        }
        refused.sort();
        // A local and the temporary it is made from have the type.
        refused.dedup();
        assert_eq!(
            refused,
            [
                "([u8; 3000000000], [u8; 3000000000])",
                "Either",
                "Padded",
                "Pair",
                "[[u8; 65536]; 65536]"
            ]
        );
    }
}

/// The parts of the type named `name` among `main`'s locals, on a target whose pointers are
/// `word`s.
fn parts_for(text: &str, name: &str, word: Scalar) -> Option<Vec<u64>> {
    let db = Database::default();
    let file = Program::single(&db, "t.moddil".to_string(), text.to_string());
    let items = moddil_sema::item_tree(&db, file);
    let main = items.main_fn().expect("a main");
    let owner = moddil_sema::Owner::new(&db, file, Item::Fn(main));
    let body = moddil_mir::mir(&db, owner).as_ref().expect("checked");
    let ty = (body.locals.iter().map(|l| &l.ty))
        .find(|t| t.to_string() == name)
        .unwrap_or_else(|| panic!("no local of type {name}"));
    // A borrow, as what it borrows.
    let ty = match ty {
        moddil_sema::Ty::Ref(_, inner) => inner,
        ty => ty,
    };
    Layouts::new(items, word).parts(ty)
}

#[test]
fn a_type_s_parts_are_where_a_kernel_reads_them() {
    let text = "struct Mark { on: bool, x: int, level: f32 }
struct P { gain: f32, marks: Vec<Mark>, greys: [f32; 3] }
fn main() {
    let p = P { gain: 1.0, marks: Vec::new(), greys: [0.0; 3] };
    let buf: Buf<Mark> = Buf::with_capacity(0);
    let greys = p.greys;
    let some: &[f32] = &greys[1..];
    let name: &str = \"a\";
    let n = 1;
}
";
    // A struct's fields by declared index, wherever the layout puts them; an array's elements.
    let fields = parts_for(text, "P", NATIVE_WORD).expect("a struct's");
    assert_eq!(fields.len(), 3);
    assert_eq!(
        fields[1], 0,
        "the `Vec` first, by its alignment: {fields:?}"
    );
    assert_eq!(
        parts_for(text, "[f32; 3]", NATIVE_WORD),
        Some(vec![0, 4, 8])
    );
    // A `Buf`: its address and its length, a word each, then its elements' stride.
    assert_eq!(
        parts_for(text, "Buf<Mark>", NATIVE_WORD),
        Some(vec![0, 8, 16])
    );
    assert_eq!(
        parts_for(text, "Buf<Mark>", WASM32_WORD),
        Some(vec![0, 4, 16])
    );
    // A borrowed slice is its address and its length too.
    assert_eq!(parts_for(text, "&[f32]", WASM32_WORD), Some(vec![0, 4, 4]));
    // And so is borrowed text, its bytes one apart.
    assert_eq!(parts_for(text, "&str", NATIVE_WORD), Some(vec![0, 8, 1]));
    assert_eq!(parts_for(text, "&str", WASM32_WORD), Some(vec![0, 4, 1]));
    assert_eq!(parts_for(text, "int", NATIVE_WORD), None);
}
