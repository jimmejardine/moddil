//! A task's frames as compiled code keeps them ([`moddil_rt::frames`]): the block of words in
//! which a call counts itself, and what a shim does around the compiled code it calls.
//!
//! - **The block's address** is in the pinned register, natively; where the module's code is
//!   translated (WASM, which has no such register), in a word of the module's data
//!   ([`Frames::block`]).
//! - **A call of a Moddil function** counts itself ([`Count`]): the depth plus one, compared
//!   with the limit before it is stored, and one taken off after the call returns. Where a
//!   module's handlers are not found through a table (WASM), no return address names the
//!   call's site, so the call stores it at its depth.
//! - **A frame an exception lands in** writes back the depth it began with
//!   ([`Frames::set_depth`]), which it read as it began ([`Frames::depth`]): the calls of the
//!   frames left are over, however many there were, and however a code generator laid them
//!   out (one that inlines a call leaves no frame for it, and still counts it).
//! - **A call out of compiled code** (the runtime's or C's) stores the frame pointer first
//!   ([`Frames::calls_out`]), natively: a trap's walk of the frames begins there.
//! - **A shim** the host, the runtime or C calls ([`Frames::enter`], [`Entered::leave`]) asks
//!   the runtime for the running task's block and points the code at it, links its frame for
//!   that walk, and on its way out puts back the depth, the link, the stored frame pointer and
//!   the register as it found them.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{self, InstBuilder, MemFlagsData, types};
use cranelift_frontend::FunctionBuilder;
use cranelift_module::{DataId, Module};
use moddil_layout::Data;
use moddil_rt::frames::{DEPTH, FRAME, LINK, SITES};

use super::abi::stack_slot;
use super::data;
use crate::backend::Target;

/// How a module's code reaches its task's block.
#[derive(Clone, Copy)]
pub(super) struct Frames {
    /// Where there is no pinned register, the word of the module's data that holds the
    /// block's address.
    word: Option<DataId>,
}

impl Frames {
    /// For `module`'s code.
    pub(super) fn declare<M: Target>(module: &mut M) -> Result<Frames, String> {
        let word = if M::UNWIND_TABLES {
            None
        } else {
            Some(data::emit(module, &Data::zeroed(8, 8).writable())?)
        };
        Ok(Frames { word })
    }

    /// Where the block's address is kept, if in memory.
    fn word<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) -> Option<ir::Value> {
        let word = self.word?;
        let ptr = module.target_config().pointer_type();
        let gv = module.declare_data_in_func(word, b.func);
        Some(b.ins().symbol_value(ptr, gv))
    }

    /// The running task's block: its address.
    fn block<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) -> ir::Value {
        let ptr = module.target_config().pointer_type();
        match self.word(module, b) {
            Some(word) => b.ins().load(ptr, MemFlagsData::trusted(), word, 0),
            None => b.ins().get_pinned_reg(ptr),
        }
    }

    /// How deep the running task's calls are.
    pub(super) fn depth<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) -> ir::Value {
        let at = self.block(module, b);
        b.ins().load(types::I32, MemFlagsData::trusted(), at, DEPTH)
    }

    /// Sets how deep the running task's calls are: a depth read earlier in this frame, where
    /// an exception lands in it.
    pub(super) fn set_depth<M: Module>(
        self,
        module: &mut M,
        b: &mut FunctionBuilder<'_>,
        depth: ir::Value,
    ) {
        let at = self.block(module, b);
        b.ins().store(MemFlagsData::trusted(), depth, at, DEPTH);
    }

    /// Before a call of the runtime's or C's function, natively: this frame is the one a
    /// trap's walk begins at, and the one a shim called meanwhile links.
    pub(super) fn calls_out<M: Target>(self, module: &mut M, b: &mut FunctionBuilder<'_>) {
        if !M::UNWIND_TABLES {
            return;
        }
        let ptr = module.target_config().pointer_type();
        let at = self.block(module, b);
        let fp = b.ins().get_frame_pointer(ptr);
        b.ins().store(MemFlagsData::trusted(), fp, at, FRAME);
    }

    /// Reads the depth and compares a call's with the limit.
    pub(super) fn count<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) -> Count {
        let depth = self.depth(module, b);
        let next = b.ins().iadd_imm_s(depth, 1);
        let too_deep = b.ins().icmp_imm_u(
            IntCC::UnsignedGreaterThanOrEqual,
            next,
            i64::from(moddil_rt::MAX_DEPTH),
        );
        Count {
            frames: self,
            too_deep,
            depth,
        }
    }

    /// Begins a shim: `frames` is the runtime's function that gives the running task's block.
    pub(super) fn enter<M: Target>(
        self,
        module: &mut M,
        b: &mut FunctionBuilder<'_>,
        frames: ir::FuncRef,
    ) -> Entered {
        let flags = MemFlagsData::trusted();
        let ptr = module.target_config().pointer_type();
        let word = self.word(module, b);
        // The pinned register is its caller's, as any callee-saved register is.
        let found = word.is_none().then(|| b.ins().get_pinned_reg(ptr));
        let call = b.ins().call(frames, &[]);
        let block = b.inst_results(call)[0];
        match word {
            Some(word) => {
                b.ins().store(flags, block, word, 0);
            }
            None => {
                b.ins().set_pinned_reg(block);
            }
        }
        let depth = b.ins().load(types::I32, flags, block, DEPTH);
        let linked = M::UNWIND_TABLES.then(|| {
            // The shim's two words, in its own frame: the link before it, and the frame pointer
            // of the compiled frame that called out to what called the shim.
            let before = b.ins().load(ptr, flags, block, LINK);
            let outer = b.ins().load(ptr, flags, block, FRAME);
            let words = stack_slot(b, 2 * ptr.bytes(), ptr.bytes(), ptr);
            b.ins().store(flags, before, words, 0);
            b.ins().store(flags, outer, words, ptr.bytes() as i32);
            b.ins().store(flags, words, block, LINK);
            (before, outer)
        });
        Entered {
            found,
            block,
            depth,
            linked,
        }
    }
}

/// A call of a Moddil function, counted.
pub(super) struct Count {
    frames: Frames,
    /// Whether it is one frame too deep: the call is not made, and nothing is counted.
    pub(super) too_deep: ir::Value,
    depth: ir::Value,
}

impl Count {
    /// Counts the call, about to be made at site `site`.
    pub(super) fn enter<M: Target>(&self, module: &mut M, b: &mut FunctionBuilder<'_>, site: u32) {
        let flags = MemFlagsData::trusted();
        let ptr = module.target_config().pointer_type();
        let at = self.frames.block(module, b);
        if !M::UNWIND_TABLES {
            let k = if ptr == types::I32 {
                self.depth
            } else {
                b.ins().uextend(ptr, self.depth)
            };
            let off = b.ins().ishl_imm_u(k, 2);
            let to = b.ins().iadd(at, off);
            let site = b.ins().iconst(types::I32, i64::from(site));
            b.ins().store(flags, site, to, SITES);
        }
        let next = b.ins().iadd_imm_s(self.depth, 1);
        b.ins().store(flags, next, at, DEPTH);
    }

    /// The call has returned.
    pub(super) fn leave<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) {
        let flags = MemFlagsData::trusted();
        let at = self.frames.block(module, b);
        let depth = b.ins().load(types::I32, flags, at, DEPTH);
        let before = b.ins().iadd_imm_s(depth, -1);
        b.ins().store(flags, before, at, DEPTH);
    }
}

/// A shim that has pointed the code at the running task's block: what it puts back.
pub(super) struct Entered {
    /// The pinned register as the shim found it.
    found: Option<ir::Value>,
    block: ir::Value,
    depth: ir::Value,
    /// Natively, the link and the stored frame pointer it found.
    linked: Option<(ir::Value, ir::Value)>,
}

impl Entered {
    /// Ends the shim, however the code it called came back (returned, or caught): the calls
    /// counted since are over.
    pub(super) fn leave(self, b: &mut FunctionBuilder<'_>) {
        let flags = MemFlagsData::trusted();
        b.ins().store(flags, self.depth, self.block, DEPTH);
        if let Some((before, outer)) = self.linked {
            b.ins().store(flags, before, self.block, LINK);
            b.ins().store(flags, outer, self.block, FRAME);
        }
        if let Some(found) = self.found {
            b.ins().set_pinned_reg(found);
        }
    }
}
