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
