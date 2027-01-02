use moddil_cast::Fit;
use moddil_sema::{Database, Program};

use super::*;

/// The tile a kernel draws, as a program names it.
const TILE: &str = "type Tile = core::gpu::Tile<core::gpu::Rgba8, 8, 8>;\n";

/// The WGSL of the one kernel in `text`, with its checks.
fn lowered(text: &str) -> (String, Vec<Site>) {
    let db = Database::default();
    let text = format!("{TILE}{text}");
    let program = Program::checked(&db, &text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let kernel = (items.fns)
        .id_of(|f| f.is_kernel() && f.src.is_file())
        .expect("a kernel");
    let mut layouts = Layouts::new(items, Scalar::I64);
    wgsl_sites(&db, program, kernel, &mut layouts).unwrap_or_else(|e| panic!("{e}"))
}

/// The WGSL of the one kernel in `text`.
fn shader(text: &str) -> String {
    lowered(text).0
}

/// What [`check`] says of `text`'s kernels: each message, and the source it is at.
fn refused(text: &str) -> Vec<(String, String)> {
    let db = Database::default();
    let text = format!("{TILE}{text}");
    let program = Program::checked(&db, &text, moddil_sema::diagnostics);
    (check(&db, program).into_iter())
        .map(|d| {
            assert_eq!(d.code, Code::E0221);
            (
                d.message.to_string(),
                text[d.range.start as usize..d.range.end as usize].to_string(),
            )
        })
        .collect()
}

/// The whole module of a small kernel: its buffers, its entry point and the kernel itself. Any
/// change to what is written shows here.
#[test]
fn a_kernel_is_an_entry_point_over_the_hosts_buffers() {
    insta::assert_snapshot!(shader(
        "struct P { scale: f32, bright: bool }
#[kernel]
fn k(p: &P, out: &mut Tile) {
    let v = if p.bright { p.scale * 2.0 } else { p.scale };
    out.each(|_x, _y| core::gpu::Rgba8::grey(v));
}
"
    ));
}

#[test]
fn a_loop_and_its_branches_keep_their_shape() {
    let text = shader(
        "struct P { n: i32 }
#[kernel]
fn k(p: &P, out: &mut Tile) {
    let mut i: i32 = 0;
    let mut v: f32 = 0.0;
    while i < p.n {
        if i == 7 {
            break;
        }
        v = v + 0.5;
        i = i + 1;
    }
    out.each(|_x, _y| core::gpu::Rgba8::grey(v));
}
",
    );
    assert!(text.contains("loop {") && text.contains("break;"), "{text}");
    assert!(!text.contains("switch"), "no dispatcher: {text}");
}

/// A check says which it is by its number: one more than its place among the sites.
#[test]
fn each_check_of_a_kernel_is_a_site_of_the_program() {
    let (text, sites) = lowered(
        "struct P { xs: [i32; 4], i: int }
#[kernel]
fn k(p: &P, out: &mut Tile) {
    let x = p.xs[p.i];
    out.each(|_x, _y| core::gpu::Rgba8::grey(if x > 0 { 1.0 } else { 0.0 }));
}
",
    );
    let bounds = (sites.iter())
        .position(|(class, src, ..)| *class == TrapClass::IndexOutOfBounds && src.is_file())
        .expect("the index is checked");
    assert!(text.contains(&format!("{}u", bounds + 1)), "{text}");
}

#[test]
fn a_kernel_that_cannot_run_on_a_gpu_is_refused_where_it_cannot() {
    let found = refused(
        "#[kernel]
fn good(p: &int, out: &mut Tile) {
    out.x = *p;
}
struct Rows { rows: Vec<Vec<int>> }
#[kernel]
fn bad(p: &Rows, out: &mut Tile) {
    out.x = p.rows.len();
}
",
    );
    let [(message, at)] = &found[..] else {
        panic!("one kernel is refused: {found:?}")
    };
    assert!(
        message.starts_with("`bad` cannot run on a GPU: "),
        "{message}"
    );
    assert_eq!(at, "bad");
}

#[test]
fn a_function_that_is_no_kernel_is_not_checked_as_one() {
    let found = refused(
        "fn grows(n: int) -> int {
    let mut xs: Vec<int> = Vec::new();
    xs.push(n);
    xs[0]
}
",
    );
    assert_eq!(found, []);
}

/// What crosses to a kernel beside its parameters, and which of their bytes do.
#[test]
fn a_vec_of_the_parameters_is_a_slot_and_its_address_is_not_read() {
    let db = Database::default();
    let text = format!(
        "{TILE}struct P {{ n: i32, xs: Vec<f32> }}
#[kernel]
fn k(p: &P, out: &mut Tile) {{
    out.x = p.xs.len();
}}
"
    );
    let program = Program::checked(&db, &text, moddil_sema::diagnostics);
    let items = moddil_sema::item_tree(&db, program);
    let kernel = (items.fns.iter())
        .find(|f| f.is_kernel() && f.src.is_file())
        .expect("a kernel");
    let Ty::Ref(_, params) = &kernel.params[0].ty else {
        panic!("a kernel's parameters are borrowed")
    };
    let mut layouts = Layouts::new(items, Scalar::I64);
    let size = u64::from(layouts.of(params).expect("a layout").size);
    let slots = memory_slots(&db, program, params, &mut layouts).expect("its slots");
    let [
        Slot {
            address,
            length,
            stride,
        },
    ] = slots[..]
    else {
        panic!("one slot: {slots:?}")
    };
    assert_eq!(stride, 4, "an `f32`'s bytes");
    let read = bytes_read(&db, program, params, &mut layouts, size, 8);
    let word = |at: u64| &read[at.fit::<usize>()..at.fit::<usize>() + 8];
    assert_eq!(word(address), [false; 8]);
    assert_eq!(word(length), [true; 8]);
    assert_eq!(read.iter().filter(|r| **r).count(), 4 + 8, "`n` and length");
}
