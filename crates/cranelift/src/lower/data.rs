//! Data written into the module: the one place a [`moddil_layout::Data`] (bytes, and the
//! addresses in them) becomes Cranelift's.

use cranelift_module::{DataDescription, DataId, FuncId, Linkage, Module};
use moddil_layout::{Data, Init};
use moddil_mir::CompileError;

/// What a word of a datum is the address of, declared in the module.
#[derive(Clone, Copy)]
pub(super) enum Addr {
    /// A function.
    Func(FuncId),
    /// Another datum.
    Data(DataId),
    /// So many bytes past another datum's start.
    Offset(DataId, i64),
}

/// Declares a datum in `module`: exported under `name` if it has one, local and nameless
/// otherwise; `writable` if the program writes it.
pub(super) fn declare<M: Module>(
    module: &mut M,
    name: Option<&str>,
    writable: bool,
) -> Result<DataId, CompileError> {
    match name {
        Some(name) => module.declare_data(name, Linkage::Export, writable, false),
        None => module.declare_anonymous_data(writable, false),
    }
    .map_err(CompileError::internal)
}

/// Defines `id`, declared as `data` is (its name, and whether it is written), as `data`.
pub(super) fn define<M: Module>(
    module: &mut M,
    id: DataId,
    data: &Data<Addr>,
) -> Result<(), CompileError> {
    let mut desc = DataDescription::new();
    match data.init() {
        Init::Bytes(bytes) => desc.define(bytes.clone().into_boxed_slice()),
        Init::Zero(size) => desc.define_zeroinit(*size),
    }
    desc.set_align(u64::from(data.align()));
    for &(at, of) in data.relocs() {
        match of {
            Addr::Func(f) => {
                let f = module.declare_func_in_data(f, &mut desc);
                desc.write_function_addr(at, f);
            }
            Addr::Data(d) => {
                let d = module.declare_data_in_data(d, &mut desc);
                desc.write_data_addr(at, d, 0);
            }
            Addr::Offset(d, by) => {
                let d = module.declare_data_in_data(d, &mut desc);
                desc.write_data_addr(at, d, by);
            }
        }
    }
    module
        .define_data(id, &desc)
        .map_err(CompileError::internal)
}

/// Declares and defines `data`: its id.
pub(super) fn emit<M: Module>(module: &mut M, data: &Data<Addr>) -> Result<DataId, CompileError> {
    let id = declare(module, data.name(), data.is_writable())?;
    define(module, id, data)?;
    Ok(id)
}
