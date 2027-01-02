//! Unwinding by exceptions: the calls that catch one, and, natively, the
//! table the runtime finds their handlers in ([`moddil_rt::unwind`]; WASM's engine finds them
//! itself, [`Target::UNWIND_TABLES`]).
//!
//! - A call at a point with cleanup code is a `try_call` whose handler for
//!   [`moddil_rt::unwind::UNWIND`] is that cleanup ([`try_call`]); a call at a point without is a
//!   plain call, which an exception passes through.
//! - A shim the host or the runtime calls catches any exception from the code it calls and
//!   returns its status, the exception's payload ([`call_caught`]).
//! - Natively, each function's call sites with handlers are recorded as it is compiled
//!   ([`Unwinding::record`]), and written last as data, `moddil_unwind_table`, with each
//!   function's address ([`Unwinding::define`]): the JIT registers it once the module is
//!   finished, and a built program as it starts.
//! - Natively the table also lists each counted call (one of a Moddil function,
//!   [`super::frames`]): its return address, with its site's number. That is how a trap names
//!   the calls its task is in: it reads return addresses off the frames, and keeps nothing as
//!   the program runs. A counted call is told from any other by its source location, which is
//!   its alone ([`Unwinding::record`]).

use cranelift_codegen::ir::{
    self, BlockArg, ExceptionTableData, ExceptionTableItem, ExceptionTag, InstBuilder, types,
};
use cranelift_codegen::isa::CallConv;
use cranelift_codegen::{LabelOrOffset, MachExceptionHandler};
use cranelift_frontend::FunctionBuilder;
use cranelift_module::{DataId, FuncId, Module};
use moddil_cast::Fit;
use moddil_layout::Data;
use moddil_mir::CompileError;
use moddil_rt::unwind::{NONE, UNWIND};

use super::data::{self, Addr};

use crate::backend::Target;

/// The symbol the table is exported under.
pub(super) const TABLE: &str = "moddil_unwind_table";

/// Each function's call sites with handlers, and the data the table is written to.
pub(super) struct Unwinding {
    /// The table's symbol: [`TABLE`], or a part's own where parts are linked together.
    name: String,
    table: DataId,
    fns: Vec<Function>,
}

/// A compiled function's part of the table.
struct Function {
    id: FuncId,
    size: u32,
    /// Its call sites with handlers: the return address, the frame's size below its frame
    /// pointer there, and the handlers for unwinding and for any exception (offsets in it,
    /// [`NONE`] for none).
    sites: Vec<[u32; 4]>,
    /// Its counted calls, in the order of their return addresses: the return address, and
    /// the site's number.
    calls: Vec<[u32; 2]>,
}

impl Unwinding {
    /// Declares the table in `module`, under `name`.
    pub(super) fn declare<M: Module>(
        module: &mut M,
        name: &str,
    ) -> Result<Unwinding, CompileError> {
        let table = data::declare(module, Some(name), true)?;
        Ok(Unwinding {
            name: name.to_string(),
            table,
            fns: Vec::new(),
        })
    }

    /// The table's data.
    pub(super) fn table(&self) -> DataId {
        self.table
    }

    /// Records the call sites with handlers and the counted calls of function `id`, which
    /// `ctx` has compiled: `counted` gives the site of the call whose instruction has a source
    /// location (as the lowering numbers them), if it is a counted call's.
    pub(super) fn record(
        &mut self,
        id: FuncId,
        ctx: &cranelift_codegen::Context,
        counted: impl Fn(u32) -> Option<u32>,
    ) {
        let Some(code) = ctx.compiled_code() else {
            return;
        };
        // A finished function's handlers are at offsets in it.
        let offset = |l: &LabelOrOffset| if l.is_offset() { l.as_offset() } else { NONE };
        // Where each source location's code is: the call instruction that returns to an
        // address ends there, so it is in the run of code that holds the byte before.
        let base = ctx.func.params.base_srcloc();
        let runs = code.buffer.get_srclocs_sorted();
        let site_of = |ret: u32| {
            let k = runs.partition_point(|r| r.end < ret);
            let run = runs.get(k).filter(|r| r.start < ret)?;
            let loc = if run.loc.is_rel() {
                run.loc.relocate(base)
            } else {
                run.loc.as_abs()
            };
            if loc.is_default() {
                return None;
            }
            counted(loc.bits())
        };
        let mut sites = Vec::new();
        let mut calls = Vec::new();
        for site in code.buffer.call_sites() {
            if let Some(n) = site_of(site.ret_addr) {
                calls.push([site.ret_addr, n]);
            }
            if site.exception_handlers.is_empty() {
                continue;
            }
            let (mut unwind, mut any) = (NONE, NONE);
            for h in site.exception_handlers {
                match h {
                    MachExceptionHandler::Tag(tag, at) if tag.as_u32() == u32::from(UNWIND) => {
                        unwind = offset(at);
                    }
                    MachExceptionHandler::Default(at) => any = offset(at),
                    _ => {}
                }
            }
            // Each target Cranelift unwinds on says the frame's size at a call.
            let below = site.frame_offset.unwrap_or(0);
            sites.push([site.ret_addr, below, unwind, any]);
        }
        calls.sort_unstable();
        self.fns.push(Function {
            id,
            size: code.code_info().total_size,
            sites,
            calls,
        });
    }

    /// Defines the table in `module` (as [`moddil_rt::unwind`] reads it), each function's
    /// address relocated.
    pub(super) fn define<M: Module>(&mut self, module: &mut M) -> Result<(), CompileError> {
        let mut bytes = (self.fns.len() as u64).to_le_bytes().to_vec();
        let mut starts = Vec::new();
        for f in &self.fns {
            starts.push((bytes.len().fit::<u32>(), f.id));
            bytes.extend_from_slice(&0u64.to_le_bytes());
            for n in [
                f.size,
                f.sites.len().fit::<u32>(),
                f.calls.len().fit::<u32>(),
                0,
            ] {
                bytes.extend_from_slice(&n.to_le_bytes());
            }
            for w in f.sites.iter().flatten() {
                bytes.extend_from_slice(&w.to_le_bytes());
            }
        }
        // The counted calls of each, packed: most are two bytes.
        let mut last = 0;
        for f in &self.fns {
            moddil_rt::unwind::pack(&f.calls, &mut last, &mut bytes);
        }
        let mut table = Data::new(bytes, 8).named(&self.name).writable();
        for (at, id) in starts {
            table.point(at, Addr::Func(id));
        }
        data::define(module, self.table, &table)
    }
}

/// The calling frame's address, which the runtime's `throw` begins its walk at: its frame
/// pointer, where the runtime walks the frames by theirs ([`Target::UNWIND_TABLES`]); on WASM,
/// whose engine unwinds and whose `throw` is no call, its stack pointer on the shadow stack,
/// which nothing reads.
pub(super) fn frame_address<M: Target>(b: &mut FunctionBuilder<'_>, ptr: ir::Type) -> ir::Value {
    if M::UNWIND_TABLES {
        b.ins().get_frame_pointer(ptr)
    } else {
        b.ins().get_stack_pointer(ptr)
    }
}

/// The tag of an exception of status `status` ([`UNWIND`], or [`moddil_rt::unwind::ABORT`]).
fn tag(status: u8) -> ExceptionTag {
    ExceptionTag::from_u32(u32::from(status))
}

/// What a call calls: a function, or one at an address with this signature.
#[derive(Clone, Copy)]
pub(super) enum Callee {
    Direct(ir::FuncRef),
    Indirect(ir::SigRef, ir::Value),
}

impl Callee {
    fn sig(&self, b: &FunctionBuilder<'_>) -> ir::SigRef {
        match self {
            Callee::Direct(f) => b.func.dfg.ext_funcs[*f].signature,
            Callee::Indirect(sig, _) => *sig,
        }
    }
}

/// Calls `callee` with `vals`, an exception unwinding from it going to `cleanup` (if there is
/// one, else passing through): its results, in the block the code goes on in.
pub(super) fn try_call(
    b: &mut FunctionBuilder<'_>,
    callee: Callee,
    vals: &[ir::Value],
    cleanup: Option<ir::Block>,
) -> Vec<ir::Value> {
    let Some(cleanup) = cleanup else {
        let call = match callee {
            Callee::Direct(f) => b.ins().call(f, vals),
            Callee::Indirect(sig, at) => b.ins().call_indirect(sig, at, vals),
        };
        return b.inst_results(call).to_vec();
    };
    let handler = b.func.dfg.block_call(cleanup, &[]);
    call_with(
        b,
        callee,
        vals,
        ExceptionTableItem::Tag(tag(UNWIND), handler),
    )
}

/// As [`try_call`], with the exception table's one item `item`: the results, in the block the
/// code goes on in after a return.
fn call_with(
    b: &mut FunctionBuilder<'_>,
    callee: Callee,
    vals: &[ir::Value],
    item: ExceptionTableItem,
) -> Vec<ir::Value> {
    let sig = callee.sig(b);
    let rets: Vec<ir::Type> = b.func.dfg.signatures[sig]
        .returns
        .iter()
        .map(|p| p.value_type)
        .collect();
    let back = b.create_block();
    for t in &rets {
        b.append_block_param(back, *t);
    }
    let args: Vec<BlockArg> = (0..rets.len().fit::<u32>())
        .map(BlockArg::TryCallRet)
        .collect();
    let normal = b.func.dfg.block_call(back, &args);
    let table = ExceptionTableData::new(sig, normal, [item]);
    let table = b.func.dfg.exception_tables.push(table);
    match callee {
        Callee::Direct(f) => b.ins().try_call(f, vals, table),
        Callee::Indirect(_, at) => b.ins().try_call_indirect(at, vals, table),
    };
    b.switch_to_block(back);
    b.block_params(back).to_vec()
}

/// For a shim the host or the runtime calls, which has entered ([`super::frames::enter`]):
/// calls Moddil function `f` with `vals`, catching any exception. Its results, the status
/// first: the function's own if it returns one (`status`) and 0 if not, or an exception's
/// status (its payload) and zeros after a throw. A pointer is a `word`.
pub(super) fn call_caught(
    b: &mut FunctionBuilder<'_>,
    f: ir::FuncRef,
    vals: &[ir::Value],
    word: ir::Type,
    status: bool,
) -> Vec<ir::Value> {
    let caught = b.create_block();
    // The payload is a word, as the tail convention's payload registers are.
    let exn = CallConv::Tail.exception_payload_types(word)[0];
    b.append_block_param(caught, exn);
    let handler = b.func.dfg.block_call(caught, &[BlockArg::TryCallExn(0)]);
    let mut rets = call_with(
        b,
        Callee::Direct(f),
        vals,
        ExceptionTableItem::Default(handler),
    );
    if !status {
        rets.insert(0, b.ins().iconst(types::I8, 0));
    }
    let done = b.create_block();
    let types: Vec<ir::Type> = rets.iter().map(|&v| b.func.dfg.value_type(v)).collect();
    for t in &types {
        b.append_block_param(done, *t);
    }
    let returned: Vec<BlockArg> = rets.iter().map(|&v| BlockArg::Value(v)).collect();
    b.ins().jump(done, &returned);
    b.switch_to_block(caught);
    let payload = b.block_params(caught)[0];
    let mut thrown = vec![BlockArg::Value(b.ins().ireduce(types::I8, payload))];
    for t in &types[1..] {
        thrown.push(BlockArg::Value(super::abi::zero(b, *t)));
    }
    b.ins().jump(done, &thrown);
    b.switch_to_block(done);
    b.block_params(done).to_vec()
}
