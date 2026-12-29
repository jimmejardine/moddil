//! What a kernel's module shares with its host, and what each of its threads keeps for itself.

use naga::{
    AddressSpace, GlobalVariable, Handle, Module, ResourceBinding, Scalar, StorageAccess, Type,
};

use crate::U;
use crate::types::Types;

/// The module's buffers, and each thread's own variables.
#[derive(Clone, Copy)]
pub(crate) struct Bindings {
    /// The parameters, words in Moddil's own layout: `@binding(0)`.
    pub(crate) params: Handle<GlobalVariable>,
    /// The image's pixels, packed RGBA8 row by row: `@binding(1)`.
    pub(crate) pixels: Handle<GlobalVariable>,
    /// The image's width and height: `@binding(2)`.
    pub(crate) size: Handle<GlobalVariable>,
    /// The trap words, `@binding(3)`, one a tile, row by row (`gpu.trap.2`): the site of a
    /// check that failed in the tile's instance, plus one.
    pub(crate) trap: Handle<GlobalVariable>,
    /// Which tile of the image this thread's instance draws, counted row by row: its trap word.
    pub(crate) tile: Handle<GlobalVariable>,
    /// The pixel of its tile this thread draws (for `Tile::each`).
    pub(crate) px: Handle<GlobalVariable>,
    pub(crate) py: Handle<GlobalVariable>,
    /// Whether this instance trapped, so it stops.
    pub(crate) trapped: Handle<GlobalVariable>,
}

impl Bindings {
    /// Declares them in `module`.
    pub(crate) fn declare(module: &mut Module, types: &mut Types<'_>) -> Self {
        let read = StorageAccess::LOAD;
        let write = StorageAccess::LOAD | StorageAccess::STORE;
        let words = types.words();
        let params = buffer(module, "params", 0, read, words);
        let pixels = buffer(module, "pixels", 1, write, words);
        let size = buffer(module, "size", 2, read, words);
        let i32t = types.scalar(Scalar::I32);
        let px = private(module, "px", i32t);
        let py = private(module, "py", i32t);
        let atomics = types.atomic_words();
        let trap = buffer(module, "trap", 3, write, atomics);
        let u32t = types.scalar(Scalar::U32);
        let tile = private(module, "tile_index", u32t);
        let bool_ = types.scalar(Scalar::BOOL);
        let trapped = private(module, "trapped", bool_);
        Bindings {
            params,
            pixels,
            size,
            trap,
            tile,
            px,
            py,
            trapped,
        }
    }
}

/// The buffer of the memory of the `k`th `Vec` in the parameters, words in Moddil's own layout:
/// `@binding(4 + k)` (`gpu.memory.1`).
pub(crate) fn memory(module: &mut Module, types: &mut Types<'_>, k: u32) -> Handle<GlobalVariable> {
    let words = types.words();
    buffer(
        module,
        &format!("memory{k}"),
        4 + k,
        StorageAccess::LOAD,
        words,
    )
}

/// The storage buffer `name` at `binding`.
fn buffer(
    module: &mut Module,
    name: &str,
    binding: u32,
    access: StorageAccess,
    ty: Handle<Type>,
) -> Handle<GlobalVariable> {
    global(
        module,
        name,
        AddressSpace::Storage { access },
        Some(ResourceBinding { group: 0, binding }),
        ty,
    )
}

/// The variable `name` each thread has for itself.
pub(crate) fn private(module: &mut Module, name: &str, ty: Handle<Type>) -> Handle<GlobalVariable> {
    global(module, name, AddressSpace::Private, None, ty)
}

fn global(
    module: &mut Module,
    name: &str,
    space: AddressSpace,
    binding: Option<ResourceBinding>,
    ty: Handle<Type>,
) -> Handle<GlobalVariable> {
    module.global_variables.append(
        GlobalVariable {
            name: Some(name.to_string()),
            space,
            binding,
            ty,
            init: None,
            memory_decorations: naga::MemoryDecorations::empty(),
        },
        U,
    )
}
