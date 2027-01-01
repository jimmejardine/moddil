//! A task's frames as compiled code keeps them ([`moddil_rt::frames`]): the block of words in
//! which a call counts itself, and what a shim does around the compiled code it calls.
//!
//! - **The block's address** is in the pinned register, natively; where the module's code is
//!   translated (WASM, which has no such register), in a word of the module's data
//!   ([`Frames::block`]).
//! - **A call of a Moddil function** counts itself ([`Count`]): the depth plus one, compared
//!   with the limit before it is stored, and one taken off after the call returns. In code
//!   with safe points the limit is read from the runtime's word, which is 0 when the task is
//!   to give way: the one comparison is the call's safe point too. Where a
//!   module's handlers are not found through a table (WASM), no return address names the
//!   call's site, so the call stores it at its depth; and the counting is two functions of
//!   the module's own that each call calls, as it is several times the bytes there that it
//!   is in native code, and the engine inlines what is worth it.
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
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{DataId, FuncId, Linkage, Module};
use moddil_cast::Fit;
use moddil_layout::Data;
use moddil_mir::CompileError;
use moddil_rt::frames::{DEPTH, FRAME, LINK, SITES};

use super::abi::stack_slot;
use super::data;
use crate::backend::{Returns, Target};

/// How a module's code reaches its task's block.
#[derive(Clone, Copy)]
pub(super) struct Frames {
    /// Where there is no pinned register, the word of the module's data that holds the
    /// block's address.
    word: Option<DataId>,
    /// Where the counting is not inline: the module's functions that count a call
    /// (`fn(site: i32, tracked: i8) -> i8`, the status of a call too deep or 0) and that take
    /// it off (`fn()`).
    counting: Option<(FuncId, FuncId)>,
}

impl Frames {
    /// For `module`'s code; `too_deep` is the runtime's function for a call too deep.
    pub(super) fn declare<M: Target>(
        module: &mut M,
        too_deep: FuncId,
    ) -> Result<Frames, CompileError> {
        if M::UNWIND_TABLES {
            return Ok(Frames {
                word: None,
                counting: None,
            });
        }
        let mut frames = Frames {
            word: Some(data::emit(module, &Data::zeroed(8, 8).writable())?),
            counting: None,
        };
        let mut sig = module.make_signature();
        sig.params.push(ir::AbiParam::new(types::I32));
        sig.params.push(ir::AbiParam::new(types::I8));
        sig.returns.push(ir::AbiParam::new(types::I8));
        let count = frames.define(module, "moddil_count", sig, |frames, module, b| {
            let params = b
                .block_params(b.current_block().expect("its entry"))
                .to_vec();
            let (site, tracked) = (params[0], params[1]);
            let counted = frames.count(module, b, None);
            let (deep, room) = (b.create_block(), b.create_block());
            b.ins().brif(counted.too_deep, deep, &[], room, &[]);
            b.switch_to_block(deep);
            let f = module.declare_func_in_func(too_deep, b.func);
            let call = b.ins().call(f, &[site, tracked]);
            let status = b.inst_results(call)[0];
            b.ins().return_(&[status]);
            b.switch_to_block(room);
            counted.enter(module, b, Some(site));
            let zero = b.ins().iconst(types::I8, 0);
            b.ins().return_(&[zero]);
        })?;
        let sig = module.make_signature();
        let uncount = frames.define(module, "moddil_uncount", sig, |frames, module, b| {
            frames.leave(module, b);
            b.ins().return_(&[]);
        })?;
        frames.counting = Some((count, uncount));
        Ok(frames)
    }

    /// Defines a function of `module`'s own, `name`, of signature `sig`.
    fn define<M: Target>(
        self,
        module: &mut M,
        name: &str,
        sig: ir::Signature,
        build: impl FnOnce(Frames, &mut M, &mut FunctionBuilder<'_>),
    ) -> Result<FuncId, CompileError> {
        let id = module
            .declare_function(name, Linkage::Local, &sig)
            .map_err(CompileError::internal)?;
        let mut ctx = module.make_context();
        ctx.func.signature = sig;
        let mut fctx = FunctionBuilderContext::new();
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        build(self, module, &mut b);
        b.seal_all_blocks();
        b.finalize(module.target_config());
        module
            .define(id, &mut ctx, Returns::Value)
            .map_err(|e| CompileError::internal(format!("Cranelift: {e:?}")))?;
        Ok(id)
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

    /// Reads the depth and compares a call's with the limit: the runtime's word at `limit`,
    /// which is the limit or 0, or the limit itself.
    fn count<M: Module>(
        self,
        module: &mut M,
        b: &mut FunctionBuilder<'_>,
        limit: Option<ir::Value>,
    ) -> Counted {
        let depth = self.depth(module, b);
        let next = b.ins().iadd_imm_s(depth, 1);
        let too_deep = match limit {
            Some(at) => {
                let limit = b.ins().load(types::I32, MemFlagsData::trusted(), at, 0);
                b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, next, limit)
            }
            None => b.ins().icmp_imm_u(
                IntCC::UnsignedGreaterThanOrEqual,
                next,
                i64::from(moddil_rt::MAX_DEPTH),
            ),
        };
        Counted {
            frames: self,
            too_deep,
            depth,
            next,
        }
    }

    /// Takes a call that has returned off the count.
    fn leave<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) {
        let flags = MemFlagsData::trusted();
        let at = self.block(module, b);
        let depth = b.ins().load(types::I32, flags, at, DEPTH);
        let before = b.ins().iadd_imm_s(depth, -1);
        b.ins().store(flags, before, at, DEPTH);
    }

    /// Begins counting a call of a Moddil function at the site whose number `site` makes
    /// (in tracked code, if `tracked`). The code goes on where the call is one frame too deep, so
    /// not to be made and not counted: with the status of the trap recorded for it, where the
    /// module's own function counts and has called the runtime's; with none, where the counting is
    /// inline and the runtime's function for it is still to call. Once that path is ended,
    /// [`Counting::made`] goes on where the call is made.
    ///
    /// `limit`, in code whose calls are safe points: the address of the runtime's word the
    /// depth is compared with, which is 0 when the task is to give way, and the runtime's
    /// function a call whose depth is not below it calls. That one gives way and lets the
    /// call be made, or records the trap of a call too deep: the code goes on with its status.
    pub(super) fn call<M: Target>(
        self,
        module: &mut M,
        b: &mut FunctionBuilder<'_>,
        site: &dyn Fn(&mut M, &mut FunctionBuilder<'_>) -> ir::Value,
        tracked: bool,
        limit: Option<(ir::Value, ir::FuncRef)>,
    ) -> (Counting, Option<ir::Value>) {
        let made = b.create_block();
        let refused = b.create_block();
        b.set_cold_block(refused);
        let (counted, status) = match self.counting {
            Some((count, _)) => {
                let at = site(module, b);
                let tracked = b.ins().iconst(types::I8, i64::from(tracked));
                let f = module.declare_func_in_func(count, b.func);
                let call = b.ins().call(f, &[at, tracked]);
                let status = b.inst_results(call)[0];
                b.ins().brif(status, refused, &[], made, &[]);
                (None, Some(status))
            }
            None => match limit {
                Some((word, at_limit)) => {
                    let counted = self.count(module, b, Some(word));
                    let asked = b.create_block();
                    b.set_cold_block(asked);
                    b.ins().brif(counted.too_deep, asked, &[], made, &[]);
                    b.switch_to_block(asked);
                    self.calls_out(module, b);
                    let at = site(module, b);
                    let tracked = b.ins().iconst(types::I8, i64::from(tracked));
                    let call = b.ins().call(at_limit, &[at, tracked]);
                    let status = b.inst_results(call)[0];
                    b.ins().brif(status, refused, &[], made, &[]);
                    (Some(counted), Some(status))
                }
                None => {
                    let counted = self.count(module, b, None);
                    b.ins().brif(counted.too_deep, refused, &[], made, &[]);
                    (Some(counted), None)
                }
            },
        };
        b.switch_to_block(refused);
        let counting = Counting {
            frames: self,
            made,
            counted,
        };
        (counting, status)
    }

    /// A call counted earlier ([`Counting::made`]), to take off where it returns: one whose
    /// callee's code is in its caller's, so that it returns in another block of that.
    pub(super) fn counted(self) -> Count {
        Count { frames: self }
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
            b.ins().store(flags, outer, words, ptr.bytes().fit::<i32>());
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

/// The depth read, and a call's compared with the limit.
struct Counted {
    frames: Frames,
    /// Whether the call is one frame too deep.
    too_deep: ir::Value,
    depth: ir::Value,
    /// The depth with the call counted.
    next: ir::Value,
}

impl Counted {
    /// Counts the call; with its `site` where the sites are kept in the block, at its depth.
    fn enter<M: Module>(
        &self,
        module: &mut M,
        b: &mut FunctionBuilder<'_>,
        site: Option<ir::Value>,
    ) {
        let flags = MemFlagsData::trusted();
        let ptr = module.target_config().pointer_type();
        let at = self.frames.block(module, b);
        if let Some(site) = site {
            let k = if ptr == types::I32 {
                self.depth
            } else {
                b.ins().uextend(ptr, self.depth)
            };
            let off = b.ins().ishl_imm_u(k, 2);
            let to = b.ins().iadd(at, off);
            b.ins().store(flags, site, to, SITES);
        }
        b.ins().store(flags, self.next, at, DEPTH);
    }
}

/// A call of a Moddil function being counted ([`Frames::call`]), the path of one too deep
/// under way.
pub(super) struct Counting {
    frames: Frames,
    made: ir::Block,
    /// Where the counting is inline: what was read.
    counted: Option<Counted>,
}

impl Counting {
    /// Goes on where the call is made, counted.
    pub(super) fn made<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) -> Count {
        b.switch_to_block(self.made);
        if let Some(counted) = self.counted {
            counted.enter(module, b, None);
        }
        Count {
            frames: self.frames,
        }
    }
}

/// A call of a Moddil function, counted ([`Counting::made`]).
pub(super) struct Count {
    frames: Frames,
}

impl Count {
    /// The call has returned.
    pub(super) fn leave<M: Module>(self, module: &mut M, b: &mut FunctionBuilder<'_>) {
        match self.frames.counting {
            Some((_, uncount)) => {
                let f = module.declare_func_in_func(uncount, b.func);
                b.ins().call(f, &[]);
            }
            None => self.frames.leave(module, b),
        }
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
