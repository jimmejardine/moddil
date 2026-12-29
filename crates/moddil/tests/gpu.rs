//! The Mandelbulb example's kernel lowers to WGSL that naga validates (`gpu.kernel.1`).

use std::path::{Path, PathBuf};

use moddil_layout::{Layouts, NATIVE_WORD};
use moddil_sema::{Database, ModInfo, Program, ProgramFile, SourceFile, Ty};
use moddil_test_support::repo;

fn program(db: &Database, path: &Path) -> Program {
    let project = moddil_project::load(path).expect("the example loads");
    let files = project
        .files
        .iter()
        .map(|f| ProgramFile {
            source: SourceFile::new(db, f.display.clone(), f.text.clone()),
            mod_: f.mod_,
            module: f.module.clone(),
            exe: f.exe,
            compiler_from: None,
        })
        .collect();
    let mods = project
        .mods
        .iter()
        .map(|m| ModInfo {
            name: m.name.clone(),
            deps: m.deps.clone(),
            stub: m.stub,
            unsafe_ok: m.unsafe_ok,
            os_ok: m.os_ok,
            ffi_ok: m.ffi_ok,
            runtime_ok: m.runtime_ok,
            alloc_checked: m.alloc_checked,
            contracts: m.contracts.clone(),
            config: m.config.values(),
        })
        .collect();
    Program::new(db, files, mods, moddil_syntax::target::Target::host())
}

/// The WGSL of kernel `name` of the program at `root`.
fn wgsl(root: &Path, name: &str) -> String {
    wgsl_checks(root, name).0
}

/// As [`wgsl`], with how many checks the kernel makes, and how many of them are reported in
/// the program's own files.
fn wgsl_checks(root: &Path, name: &str) -> (String, usize, usize) {
    let db = Database::default();
    let program = program(&db, root);
    let items = moddil_sema::item_tree(&db, program);
    let kernel = items
        .fns
        .iter()
        .position(|f| f.kernel && f.name == name)
        .unwrap_or_else(|| panic!("the kernel `{name}`")) as u32;
    let mut layouts = Layouts::new(items, NATIVE_WORD);
    let mut offsets = |t: &Ty| layouts.parts(t);
    let (text, sites) = moddil_gpu::wgsl_sites(&db, program, kernel, &mut offsets)
        .unwrap_or_else(|e| panic!("{e}"));
    let own = sites.iter().filter(|(_, src, _)| src.is_file()).count();
    (text, sites.len(), own)
}

/// Where the parameters of kernel `name` of the program at `root` keep the memory it reads
/// beside them, and which of their bytes it reads.
fn memory_of(root: &Path, name: &str) -> (Vec<moddil_gpu::Slot>, Vec<bool>) {
    let db = Database::default();
    let program = program(&db, root);
    let items = moddil_sema::item_tree(&db, program);
    let kernel = (items.fns.iter())
        .find(|f| f.kernel && f.name == name)
        .unwrap_or_else(|| panic!("the kernel `{name}`"));
    let Ty::Ref(_, params) = &kernel.params[0].ty else {
        panic!("a kernel's parameters are borrowed")
    };
    let mut layouts = Layouts::new(items, NATIVE_WORD);
    let size = u64::from(layouts.of(params).expect("a layout").size);
    let mut offsets = |t: &Ty| layouts.parts(t);
    let slots = moddil_gpu::memory_slots(&db, program, params, &mut offsets)
        .unwrap_or_else(|e| panic!("{e}"));
    let read = moddil_gpu::bytes_read(&db, program, params, &mut offsets, size, 8);
    (slots, read)
}

#[test]
fn the_mandelbulb_kernel_lowers_to_valid_wgsl() {
    let root = repo().join("examples/mandelbulb/web");
    let wgsl = wgsl(&root, "render");
    // A workgroup per tile, a thread per pixel.
    assert!(wgsl.contains("@compute @workgroup_size(8, 8, 1)"), "{wgsl}");
    // Real loops and branches: no function needed the block dispatcher.
    assert!(!wgsl.contains("switch"), "{wgsl}");
    assert!(wgsl.contains("loop {") && wgsl.contains("break;"), "{wgsl}");
}

/// A kernel whose helper breaks out of two loops at once, which WGSL's `break` cannot.
const TWO_LOOPS: &str = "use gpu::{Rgba8, Tile};

pub struct P {
    pub n: int,
}

fn first(n: int) -> int {
    let mut found = 0;
    let mut i = 1;
    'rows: while i < n {
        let mut j = 1;
        while j < n {
            if i * j == 6 {
                found = i;
                break 'rows;
            }
            j += 1;
        }
        i += 1;
    }
    found
}

#[kernel]
pub fn k(p: &P, out: &mut Tile) {
    let v = if first(p.n) > 1 { 1.0 } else { 0.0 };
    out.each(|_x, _y| Rgba8::grey(v));
}
";

/// A mod named `name` whose one file is `source`, depending on `mods/gpu`: its directory.
fn kernel_mod(name: &str, source: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("gpu-{name}"));
    std::fs::create_dir_all(dir.join("src")).expect("a directory");
    let mods = repo().join("mods/gpu");
    let mods = std::fs::canonicalize(mods).expect("mods/gpu");
    let mods = mods.to_string_lossy().replace('\\', "/");
    let mods = mods.strip_prefix("//?/").unwrap_or(&mods);
    std::fs::write(
        dir.join("moddil.toml"),
        format!(
            "[mod]
name = \"{name}\"
edition = \"2027\"

[dependencies]
gpu = {{ path = \"{mods}\" }}
"
        ),
    )
    .expect("written");
    std::fs::write(dir.join("src/lib.moddil"), source).expect("written");
    dir
}

#[test]
fn a_shape_wgsl_cannot_structure_keeps_the_dispatcher_and_validates() {
    let wgsl = wgsl(&kernel_mod("twoloops", TWO_LOOPS), "k");
    // `first` keeps the loop-over-switch; the kernel and its closure are structured.
    assert!(wgsl.contains("switch"), "{wgsl}");
    assert!(wgsl.contains("@compute @workgroup_size(8, 8, 1)"), "{wgsl}");
}

/// A kernel calling the program's own methods that are named as ones the GPU has itself: of a
/// struct named `Tile`, of one named `slice`, and of a trait of its own for `int` and for a
/// slice.
const OWN_METHODS: &str = "use gpu::Rgba8;

pub struct P {
    pub n: int,
}

struct Tile {
    n: int,
}

impl Tile {
    fn set(&self, by: int) -> int {
        self.n + by + 1001
    }
}

struct slice {
    n: int,
}

impl slice {
    fn len(&self) -> int {
        self.n + 1002
    }
}

trait Scaled {
    fn to(self, by: int) -> int;
}

impl Scaled for int {
    fn to(self, by: int) -> int {
        self * by + 1003
    }
}

trait Counted {
    fn len(&self) -> int;
}

impl Counted for [int] {
    fn len(&self) -> int {
        1004
    }
}

#[kernel]
pub fn k(p: &P, out: &mut gpu::Tile) {
    let t = Tile { n: p.n };
    let s = slice { n: p.n };
    let xs = [p.n, 2];
    let n = t.set(1) + s.len() + Scaled::to(p.n, 3) + Counted::len(&xs[..]);
    let v = if n > 3 { 1.0 } else { 0.0 };
    out.each(|_x, _y| Rgba8::grey(v));
}
";

#[test]
fn a_program_s_method_named_as_one_the_gpu_has_is_the_program_s() {
    let wgsl = wgsl(&kernel_mod("ownmethods", OWN_METHODS), "k");
    // Each body is there: none was taken for the tile's, a slice's or a number's.
    for own in ["1001", "1002", "1003", "1004"] {
        assert!(wgsl.contains(own), "{own} in {wgsl}");
    }
}

#[test]
fn a_kernel_with_arrays_and_slices_lowers_to_valid_wgsl() {
    let root = repo().join("mods/gpu/tests");
    let wgsl = wgsl(&root, "bands");
    // Its own array, the parameters' array, and the slices of it a helper is given.
    assert!(
        wgsl.contains("array<WideInt, 4>") && wgsl.contains("array<f32, 4>"),
        "{wgsl}"
    );
    assert!(wgsl.contains("struct Slice"), "{wgsl}");
    // `int` is two words, its operations `core::gpu`'s, and a failed check writes its tile's
    // trap word, of one a tile (`gpu.trap.2`).
    assert!(wgsl.contains("fn wide_add("), "{wgsl}");
    assert!(wgsl.contains("var<private> tile_index: u32;"), "{wgsl}");
    assert!(
        wgsl.contains("var<storage, read_write> trap: array<atomic<u32>>;"),
        "{wgsl}"
    );
    assert!(
        wgsl.contains("atomicMax((&trap[_e") && !wgsl.contains("atomicMax((&trap[0])"),
        "{wgsl}"
    );
}

#[test]
fn a_kernel_reads_text_its_parameters_from_buffers_and_its_literals_from_its_code() {
    let root = repo().join("crates/moddil/tests/gpu-text");
    let wgsl = wgsl(&root, "banner");
    // A `&str` of the parameters is a buffer of its own, as a `Vec<u8>` is: two of them.
    for k in 0..2 {
        let buffer = format!(
            "@group(0) @binding({}) \nvar<storage> memory{k}_: array<u32>;",
            4 + k
        );
        assert!(wgsl.contains(&buffer), "{buffer} in {wgsl}");
    }
    assert!(!wgsl.contains("memory2_"), "{wgsl}");
    // The literals' bytes are constants of the kernel's code, one after another in the order
    // they are met, each once (the colon is written three times), in words.
    let bytes = b":bold9630:shadesm\0\0\0";
    let words: Vec<String> = (bytes.as_chunks::<4>().0.iter())
        .map(|c| format!("{}u", u32::from_le_bytes(*c)))
        .collect();
    let texts = format!(
        "var<private> texts: array<u32, 5> = array<u32, 5>({});",
        words.join(", ")
    );
    assert!(wgsl.contains(&texts), "{texts} in {wgsl}");
    // A byte of either is read by one function: of the literals, if of neither buffer.
    assert!(wgsl.contains("fn memory_0_(buffer"), "{wgsl}");
    assert!(wgsl.contains("= texts[("), "{wgsl}");
    // Comparing is `core::gpu`'s function for it, ordinary Moddil.
    assert!(wgsl.contains("fn text_cmp"), "{wgsl}");
    // The parameters keep each text's address and length, a byte an element; of their
    // bytes the lengths cross, and the gain.
    let (slots, read) = memory_of(&root, "banner");
    let slots: Vec<_> = (slots.iter())
        .map(|s| (s.address, s.length, s.stride))
        .collect();
    assert_eq!(slots, [(0, 8, 1), (16, 24, 1)]);
    let crossing: Vec<usize> = (0..read.len()).filter(|i| read[*i]).collect();
    let expected: Vec<usize> = (8..16).chain(24..32).chain(32..36).collect();
    assert_eq!((read.len(), crossing), (40, expected));
}

#[test]
fn a_kernel_s_workgroup_is_its_tile() {
    let root = repo().join("mods/gpu/tests");
    let wgsl = wgsl(&root, "stripes");
    assert!(
        wgsl.contains("@compute @workgroup_size(16, 4, 1)"),
        "{wgsl}"
    );
}

#[test]
fn a_kernel_reads_its_parameters_vecs_from_buffers_of_their_own() {
    let root = repo().join("mods/gpu/tests");
    let wgsl = wgsl(&root, "chart");
    // The host is told nothing of where each `Vec`'s memory is: the program gives it beside
    // the parameters, from where they keep its address and its length, and its stride.
    assert!(wgsl.starts_with("struct "), "{wgsl}");
    assert!(!wgsl.contains("// memory"), "{wgsl}");
    let (slots, read) = memory_of(&root, "chart");
    let slots: Vec<_> = (slots.iter())
        .map(|s| (s.address, s.length, s.stride))
        .collect();
    assert_eq!(slots, [(0, 8, 4), (24, 32, 8), (48, 56, 24)]);
    // The parameters cross as the bytes the kernel reads, each `Vec`'s length and the gain
    // after them: not a `Vec`'s address, nor its capacity, nor the bytes after the gain.
    let crossing: Vec<usize> = (0..read.len()).filter(|i| read[*i]).collect();
    let expected: Vec<usize> = (8..16).chain(32..40).chain(56..64).chain(72..76).collect();
    assert_eq!((read.len(), crossing), (80, expected));
    for k in 0..3 {
        let buffer = format!(
            "@group(0) @binding({}) \nvar<storage> memory{k}_: array<u32>;",
            4 + k
        );
        assert!(wgsl.contains(&buffer), "{buffer} in {wgsl}");
    }
    // A `Vec` and a slice of one are which buffer, where and how long; no longer than the
    // buffer is.
    assert!(wgsl.contains("struct Memory"), "{wgsl}");
    assert!(wgsl.contains("arrayLength((&memory2_))"), "{wgsl}");
    // An element is read by its type's function, from its buffer's words, after its check: a
    // `Vec`'s index reports it where the kernel indexes, so there is a function a place.
    assert!(wgsl.contains("fn memory_2_(buffer"), "{wgsl}");
    assert!(wgsl.contains("fn _Vec_T_as_Index_index_2("), "{wgsl}");
    // Every check is reported in the kernel's own source: one the prelude makes (a `Vec`'s
    // index), where the kernel called it.
    let (_, checks, own) = wgsl_checks(&root, "chart");
    assert!(checks > 6 && own == checks, "{own} of {checks}");
    // What makes no check is lowered once, wherever it is called from.
    assert!(
        wgsl.contains("fn wide_add(") && !wgsl.contains("fn wide_add_1("),
        "{wgsl}"
    );
}

#[test]
fn a_kernel_calls_the_closures_it_keeps_in_values() {
    let root = repo().join("mods/gpu/tests");
    let wgsl = wgsl(&root, "curves");
    // Each closure is a function of its own, given what it captured, if anything: the one in
    // the struct captures nothing, so the struct is its gain alone.
    for closure in [
        "fn curves_closure(a1_",
        "fn curves_closure_1(a2_",
        "fn raised_closure(a1_",
    ] {
        assert!(wgsl.contains(closure), "{closure} in {wgsl}");
    }
    assert!(wgsl.contains("struct Shade {\n    f1_: f32,\n}"), "{wgsl}");
    // A function taking one is lowered for each it is given: the second is the function
    // named as a value, which captures nothing.
    assert!(
        wgsl.contains("fn twice(a1_") && wgsl.contains("fn twice_1(a2_"),
        "{wgsl}"
    );
}

/// A function a kernel calls fails as on the CPU (`gpu.trap.1`): its error is left in a variable
/// of the thread's own and `failed` says so, the caller reads both, and a `?!` there is a check
/// of the kernel's own, an unexpected error; a `requires` is a check at each place its function
/// is called from.
#[test]
fn a_function_a_kernel_calls_fails_to_its_caller() {
    let root = repo().join("crates/moddil/tests/gpu-traps");
    let (text, sites, own) = wgsl_checks(&root, "unexpected");
    assert!(text.contains("var<private> failed: bool;"), "{text}");
    // The error, an `Odd`, is passed in a variable of its type, and read by the caller.
    assert!(text.contains("var<private> error0_: Odd;"), "{text}");
    assert!(text.contains("error0_ = "), "{text}");
    assert!(text.contains("failed = false;"), "{text}");
    assert!(sites > 0 && own > 0, "{sites} checks, {own} the program's");
    // An error of several types says which it is of, to a caller that catches by type.
    let text = wgsl(&root, "catches_several");
    assert!(text.contains("var<private> error_type: u32;"), "{text}");
    assert!(text.contains("struct Errors {"), "{text}");
    assert!(text.contains("error_type = "), "{text}");
    // A kernel with no failure to pass has neither variable.
    let (text, ..) = wgsl_checks(&root, "overflows");
    assert!(!text.contains("failed"), "{text}");
    // `half` is called from one place here: its `requires` is a check there, in the program.
    let db = Database::default();
    let program = program(&db, &root);
    let items = moddil_sema::item_tree(&db, program);
    let kernel = (items.fns.iter())
        .position(|f| f.kernel && f.name == "requires_even")
        .expect("the kernel") as u32;
    let mut layouts = Layouts::new(items, NATIVE_WORD);
    let mut offsets = |t: &Ty| layouts.parts(t);
    let (_, sites) = moddil_gpu::wgsl_sites(&db, program, kernel, &mut offsets)
        .unwrap_or_else(|e| panic!("{e}"));
    let broken: Vec<_> = (sites.iter())
        .filter(|(class, ..)| *class == moddil_mir::TrapClass::Precondition)
        .collect();
    assert_eq!(broken.len(), 1, "{sites:?}");
}

/// A conversion in a kernel is checked as on the CPU (`gpu.int.1`, `num.convert.1`): a `to`
/// that does not fit fails, to the `?!` that said it would not, a check of the kernel's own,
/// with no error to pass; an `int` is an `f32` if it is within its significand, and an `f32` an
/// integer by its bits. A float that differs from itself is a NaN there too, and the greatest
/// `f32` is written as a browser reads it.
#[test]
fn a_conversion_in_a_kernel_is_checked_as_on_the_cpu() {
    let root = repo().join("crates/moddil/tests/gpu-convert");
    let (text, sites, own) = wgsl_checks(&root, "fails");
    // Each of its 20 conversions' `?!`, and the encoder's.
    assert!(
        sites > 20 && own > 20,
        "{sites} checks, {own} the program's"
    );
    // `RangeError` has no value, so no variable passes it.
    assert!(!text.contains("var<private> error0"), "{text}");
    assert!(text.contains("countLeadingZeros("), "{text}");
    assert!(text.contains("countTrailingZeros("), "{text}");
    // `f != f`, and `a > 3.4028235e38`.
    assert!(text.contains(" = !((_e4 == _e6));"), "{text}");
    assert!(text.contains("bitcast<f32>(2139095039u)"), "{text}");
    assert!(
        !text.contains("340282350000000000000000000000000000000f"),
        "{text}"
    );
    // Every pair of types, in each form, lowers to WGSL that validates.
    for from in ["int", "i8", "i16", "i32", "u8", "u16", "u32", "f32"] {
        let text = wgsl(&root, &format!("converts_{from}"));
        assert!(text.contains("@compute @workgroup_size(8, 8, 1)"), "{text}");
    }
}
