# Diagnostics

Diagnostic **codes** are part of conformance; the wording of messages is not. An implementation
reports the code on the line where the problem starts. Codes come in blocks of a hundred by area,
and a code never changes meaning.

| Block | Area |
|---|---|
| E00xx | Syntax |
| E01xx | Names |
| E02xx | Types |
| E03xx | Ownership and mutability |
| E04xx | Traits and generics |
| E05xx | Errors and `fail` |
| E06xx | Effects |
| E07xx | Modules and mods |
| E08xx | Closures |
| E09xx | Text |
| E10xx | Compile-time evaluation |
| E11xx | Refinements and contracts |

| Code | Meaning | Rule |
|---|---|---|
| E0001 | Syntax error | [syntax.grammar.1](syntax.md) |
| E0002 | A comparison chain in more than one direction | [expr.cmp.chain.2](expressions/comparison.md) |
| E0101 | Unresolved name | [names.resolve.1](names.md) |
| E0102 | Unresolved type, or a const parameter or a unit where a type is expected | [names.type.1](names.md), [generic.const.2](generics.md), [unit.decl.4](units.md), [refine.inline.1](refinements.md) |
| E0103 | Duplicate definition, or an item with the name of an import | [names.item.1](names.md), [names.item.2](names.md), [mod.names.1](modules.md) |
| E0104 | Duplicate parameter | [item.fn.params.1](items/functions.md) |
| E0105 | A name not bound in every alternative of `\|` | [pat.or.1](patterns.md) |
| E0106 | A name bound twice in one pattern | [pat.bind.unique.1](patterns.md) |
| E0107 | No such field | [expr.struct.1](expressions/structs.md), [expr.field.1](expressions/fields.md), [pat.struct.1](patterns.md) |
| E0108 | A field given twice | [expr.struct.1](expressions/structs.md), [pat.struct.1](patterns.md) |
| E0109 | `break` or `continue` outside a loop | [expr.break.1](expressions/loops.md) |
| E0110 | Unresolved label | [expr.break.label.1](expressions/loops.md) |
| E0111 | A struct or variant in a form it is not declared with | [expr.struct.form.1](expressions/structs.md), [pat.struct.tuple.1](patterns.md) |
| E0112 | A built-in used as a value | [expr.assert.name.1](expressions/assert.md) |
| E0113 | A doc comment's link to code that names nothing | [test.doc.link.1](items/tests.md) |
| E0114 | A name that starts with `__` declared in a program, or named in a mod without the `runtime` capability; `__prelude`, `__core` or `__deps` named in one; a name that is the compiler's glue's alone named | [names.reserved.1](names.md), [names.reserved.2](names.md) |
| E0201 | Mismatched types; a length not known when compiling | [type.match.1](types.md) and the rules that expect a type, [generic.const.3](generics.md), [generic.const.4](generics.md), [generic.const.5](generics.md) |
| E0202 | Wrong number of arguments | [expr.call.1](expressions/calls.md), [expr.closure.call.1](expressions/closures.md) |
| E0203 | Not a function | [expr.call.1](expressions/calls.md), [expr.closure.call.1](expressions/closures.md) |
| E0204 | Literal out of range for its type, or not exactly a value of the type that makes it | [expr.lit.int.2](expressions/literals.md), [num.lit.1](numbers.md), [num.lit.3](numbers.md), [unit.lit.2](units.md) |
| E0205 | Operator not defined for these types | [expr.arith.types.1](expressions/arithmetic.md), [expr.op.trait.1](expressions/arithmetic.md), [expr.cmp.order.1](expressions/comparison.md), [expr.cmp.trait.1](expressions/comparison.md), [generic.bound.1](generics.md), [expr.index.2](expressions/arrays.md), [expr.index.trait.1](expressions/arrays.md) , [expr.field.deref.1](expressions/fields.md), [borrow.deref.2](borrows.md), [refine.base.1](refinements.md) |
| E0206 | Invalid assignment target | [expr.assign.1](expressions/assignment.md) |
| E0207 | Missing fields | [expr.struct.1](expressions/structs.md), [pat.struct.1](patterns.md) |
| E0208 | Non-exhaustive `match` | [expr.match.exhaustive.1](expressions/match.md), [text.pat.2](text.md), [expr.for.2](expressions/loops.md) |
| E0209 | A pattern that can fail where one that cannot is needed | [pat.irrefutable.1](patterns.md) |
| E0210 | `let … else` whose block can finish normally | [stmt.let.else.1](statements.md) |
| E0211 | A recursive type of infinite size, one that holds itself with type arguments that grow, a `type` item or an impl's associated type defined in terms of itself, a generic function that calls itself with type arguments that grow, or `impl Trait` results that only give each other | [item.struct.recursive.1](items/structs.md), [item.struct.recursive.2](items/structs.md), [type.alias.cycle.1](refinements.md), [trait.assoc.cycle.1](traits.md), [generic.grow.1](generics.md), [type.impl.ret.4](types.md) |
| E0212 | `break` with a value out of `while` | [expr.break.value.1](expressions/loops.md) |
| E0213 | Wrong number of fields in a pattern | [pat.tuple.1](patterns.md), [pat.struct.tuple.1](patterns.md) |
| E0214 | An empty range pattern | [pat.range.1](patterns.md) |
| E0215 | A named argument with no parameter of its name, given twice, or before a positional one; a `#[rest(p)]` whose `p` is not the function's last parameter, a `Vec<(&str, T)>` | [expr.call.named.1](expressions/calls.md), [expr.call.rest.1](expressions/calls.md) |
| E0216 | A default on a method of an impl of a trait | [expr.call.default.1](expressions/calls.md) |
| E0217 | A `select` arm whose operation is not one a `select` waits on, `#[selectable]` on a function that does not suspend, or one that does not receive first or whose rest uses a handler, or an impl's method of a `#[selectable]` trait method not marked so | [task.select.1](concurrency.md), [task.select.3](concurrency.md), [task.select.4](concurrency.md), [task.select.5](concurrency.md) |
| E0218 | A raw pointer dereferenced, or a C function, one marked `#[unsafe]`, `claim_memory` or `release_memory` called, outside an `unsafe` block; `#[unsafe]` on a method | [type.ptr.1](unsafe.md), [alloc.claim.1](alloc.md) |
| E0219 | An `unsafe` block in a mod without the `unsafe` capability, or with no reason given; `Alloc` or `KeepsNothing` implemented in one | [expr.unsafe.1](unsafe.md), [mod.caps.1](unsafe.md), [alloc.trait.1](alloc.md) |
| E0220 | `core::os` or `core::gpu` named in a mod without the `os` capability | [os.cap.1](os.md), [gpu.cap.1](gpu.md) |
| E0221 | A `#[kernel]` that is not `fn k(params: &P, out: &mut Tile)`, or that needs handlers, can fail, suspends or spawns, or holds what a GPU does not have | [gpu.kernel.1](gpu.md), [gpu.kernel.2](gpu.md) |
| E0222 | A C or `#[export]` function with a type C does not have, or with effects, errors or suspension; an `extern` block that is not `extern "C"`; a C function with a body; an `on_trap` that is not one of the result's integers; a pointer through which C could leave or give a refined value, or a struct with invariants, that nothing asks | [ffi.refine.2](interop.md), [ffi.types.1](interop.md), [ffi.extern.1](interop.md), [ffi.export.1](interop.md), [ffi.export.3](interop.md) |
| E0223 | A `unit` or `dimension` item, or a unit, that is malformed: a name that is no unit or dimension, a definition in terms of itself, an affine unit inside another | [unit.decl.2](units.md), [unit.decl.3](units.md) |
| E0224 | Quantities of different dimensions where one is needed | [unit.conv.3](units.md), [unit.op.add.1](units.md), [unit.pat.1](units.md), [unit.param.3](units.md) |
| E0225 | An integer quantity converted to a unit it is not a whole number of | [unit.conv.1](units.md), [unit.pat.1](units.md) |
| E0226 | A unit conversion of a type without built-in arithmetic | [unit.conv.3](units.md) |
| E0227 | An operation a quantity does not have, or one written with a unit parameter as its unit | [unit.op.3](units.md), [unit.method.1](units.md), [unit.fmt.2](units.md) |
| E0228 | A point of an affine unit added to a point, multiplied or divided | [unit.affine.1](units.md) |
| E0229 | A unit on a type that is not a number | [unit.type.1](units.md) |
| E0230 | A `Simd` or `Mask` of a lane type that is not a number of at most 64 bits, or with a lane count outside 1 to 64 | [simd.type.1](simd.md) |
| E0231 | A `#[repr(packed)]` struct that is generic, has invariants, a field it cannot pack or more than 128 bits, or a `&mut` of its field | [num.packed.1](numbers.md) |
| E0232 | Foreign code in a mod without the `ffi` capability: a C function declared, `core::ffi` named, or `[[c]]` parts | [mod.caps.2](unsafe.md), [ffi.extern.1](interop.md), [ffi.core.1](interop.md) |
| E0233 | A value of a type of 2^32 bytes or more, or of a type that holds more than 16,384 types | [type.size.1](types.md), [type.size.2](types.md) |
| E0301 | Mutation of an immutable local (assigning, or borrowing with `&mut`; a `let x;` assigned again) | [expr.assign.1](expressions/assignment.md), [borrow.mut.1](borrows.md), [stmt.let.uninit.1](statements.md) |
| E0302 | Mutation through a shared borrow | [borrow.mut.1](borrows.md) |
| E0303 | Use of a moved value, or of a `let x;` not yet assigned | [own.move.1](ownership.md), [own.move.partial.1](ownership.md), [stmt.let.uninit.1](statements.md) |
| E0304 | Move out of a borrow | [own.move.borrow.1](ownership.md), [pat.ref.1](patterns.md) |
| E0305 | Conflicting borrows | [borrow.rules.1](borrows.md) |
| E0306 | Assignment to or move of a borrowed value, or a move of a value that holds a borrow of itself | [borrow.rules.1](borrows.md), [borrow.guard.1](borrows.md), [view.borrow.10](views.md) |
| E0307 | Use of a value borrowed with `&mut` | [borrow.rules.1](borrows.md) |
| E0308 | A borrow that outlives its value | [borrow.scope.1](borrows.md), [item.fn.ret-borrow.1](items/functions.md), [view.borrow.1](views.md), [view.borrow.2](views.md), [view.borrow.9](views.md), [task.scope.2](concurrency.md), [alloc.view.1](alloc.md) |
| E0309 | A borrow, closure or view stored in a field of a struct or enum that is not a view, or a `&mut` of a borrow | [borrow.type.1](borrows.md), [view.2](views.md), [expr.closure.capture.1](expressions/closures.md) |
| E0310 | A returned borrow from a parameter the signature does not allow; a `from` where nothing is kept or returned, or naming what holds no borrow; a returned borrow of a handler the function was given; memory an allocator it was given as a borrow allocated, returned or failed with in a type that holds no borrow | [item.fn.ret-borrow.1](items/functions.md), [expr.closure.stored.1](expressions/closures.md), [alloc.view.1](alloc.md) |
| E0311 | A type that cannot be `Copy` | [own.copy.derive.1](ownership.md) |
| E0312 | A `Copy` type over 64 bytes | [own.copy.derive.1](ownership.md) |
| E0313 | `return`, `break` or `continue` out of a `defer` block | [stmt.defer.1](statements.md) |
| E0314 | A field moved out of a value whose type has a destructor | [own.drop.partial.1](ownership.md) |
| E0315 | An element moved out of an array or slice | [expr.index.move.1](expressions/arrays.md), [own.move.array.1](ownership.md) |
| E0316 | Text sliced with a position found in other text | [text.pos.1](text.md) |
| E0317 | A place the caller lent, or state shared with a value made outside a `with Alloc` block, given memory of an allocator whose loan it cannot hold: the block's, or one the function was given as a borrow | [alloc.view.1](alloc.md) |
| E0318 | A place that may still hold a linear value where it would be dropped, or across a call that may suspend | [lin.consume.1](linear.md), [lin.cancel.1](linear.md) |
| E0319 | A linear type made `Copy`, `Clone` or `Drop`, or refined, or a linear value made a `dyn` | [lin.forbid.1](linear.md) |
| E0320 | A linear type given to a generic function or type that may drop values of it | [lin.generic.1](linear.md) |
| E0321 | A `linear struct` without an `abandon`, or an `abandon` for a type that is not one | [lin.abandon.1](linear.md) |
| E0322 | A `&mut` borrow of a refined value or a part of one, as its base, or of a field of a struct with invariants that the function does not hold, that could outlive the call that would check the value: one not itself an argument, or a call whose result, or another value it is given, could keep it | [refine.base.3](refinements.md), [contract.invariant.2](contracts.md) |
| E0401 | A name used as a trait that is not one, or a dimension bounding what is not a function's unit parameter | [item.trait.1](items/traits.md), [unit.param.3](units.md) |
| E0402 | A type that does not implement a trait it must | [generic.bound.1](generics.md), [generic.bound.2](generics.md), [item.trait.super.1](items/traits.md), [item.trait.assoc.bound.1](items/traits.md), [attr.derive.1](attributes.md), [type.dyn.coerce.1](types.md), [eff.with.1](effects.md), [expr.fmt.2](text.md), [simd.lane.1](simd.md), [alloc.owned.1](alloc.md), [task.channel.4](concurrency.md) |
| E0403 | A method or function that the type does not have | [expr.method.1](expressions/methods.md), [expr.path.assoc.1](expressions/methods.md), [generic.bound.1](generics.md) |
| E0404 | Wrong number of type arguments | [generic.1](generics.md) |
| E0405 | A type that cannot be inferred | [generic.infer.1](generics.md) |
| E0406 | Two impls of a trait for the same type (units erased), or an impl of a trait only the compiler or the prelude implements (`Number`, `Owned`, `Fn`, `Refined`, …) | [item.impl.coherence.1](items/impls.md), [item.impl.closed.1](items/impls.md), [refine.trait.1](refinements.md), [simd.lane.1](simd.md), [unit.impl.1](units.md) |
| E0407 | An impl that leaves out a method, associated type or const of its trait | [item.impl.trait.1](items/impls.md), [expr.anon-impl.1](expressions/closures.md), [item.const.assoc.1](items/traits.md) |
| E0408 | An impl that defines something its trait does not declare | [item.impl.trait.1](items/impls.md), [expr.anon-impl.1](expressions/closures.md) |
| E0409 | An impl's method whose signature differs from the trait's | [item.impl.trait.1](items/impls.md), [expr.anon-impl.1](expressions/closures.md) |
| E0410 | A method that more than one trait gives the type | [expr.method.ambiguous.1](expressions/methods.md) |
| E0411 | A destructor that is not for the impl's own type and all its type arguments, has bounds, or is for a `Copy` type | [own.drop.destructor.1](ownership.md), [own.copy.derive.1](ownership.md) |
| E0412 | A call of a destructor | [own.drop.destructor.1](ownership.md) |
| E0413 | An associated type or function that does not exist | [generic.assoc.1](generics.md) |
| E0414 | Methods added to a type not declared in the module, or a refinement's impl not written beside it, or its own `new` | [item.impl.1](items/impls.md), [refine.own.1](refinements.md) |
| E0415 | An impl's type parameter that neither its type nor its trait uses | [item.impl.coherence.1](items/impls.md) |
| E0501 | An error with nowhere to go: an unmarked call that can fail, or an error where nothing can fail | [err.question.1](errors.md), [err.set.1](errors.md), [err.entry.1](errors.md), [stmt.defer.1](statements.md), [attr.around.body.1](attributes.md), [expr.for.3](expressions/loops.md) |
| E0502 | An error that the function's `with fail(…)` does not list, or a closure parameter's errors that a bound takes leaving the function | [err.set.1](errors.md), [expr.closure.fails.2](expressions/closures.md) |
| E0503 | A `Result` dropped unused | [err.unused.1](errors.md) |
| E0504 | `?` or `?!` on something that cannot fail | [err.question.1](errors.md), [expr.for.3](expressions/loops.md) |
| E0505 | A `catch` arm for an error that cannot occur, or a `catch` with nothing to catch | [err.catch.1](errors.md) |
| E0506 | `?` on an `Option` where absence cannot go, or on both `Option`s and errors in one `try` | [err.question.1](errors.md), [err.try.1](errors.md) |
| E0507 | An entry point that declares errors | [err.entry.1](errors.md) |
| E0508 | An error type that is not a struct or enum, or a second instance of a generic one | [err.fail.1](errors.md), [err.set.1](errors.md) |
| E0601 | Something after `with` that is not an effect, or an effect named wrongly | [eff.1](effects.md), [eff.name.1](effects.md), [eff.control.1](effects.md) |
| E0602 | An entry point whose call needs an effect nothing installs | [eff.entry.1](effects.md) |
| E0603 | A need that a function whose effects are written out does not list | [eff.infer.1](effects.md), [eff.method.1](effects.md), [eff.control.1](effects.md), [expr.closure.control.1](expressions/closures.md) |
| E0604 | An effect other than `fail` on a trait's method or an impl's | [eff.method.1](effects.md) |
| E0605 | A `dyn` type not behind a borrow or a `Box`, `Rc` or `Weak`, of more than one trait (but for `+ Owned`), or of a trait that cannot be used as `dyn`; or one given to a function that uses its type by value | [type.dyn.1](types.md), [type.box.dyn.1](types.md), [type.box.dyn.owned.1](types.md), [rc.dyn.1](rc.md), [generic.dyn.1](generics.md) |
| E0606 | An effect listed twice, or given two handlers by one `with` | [eff.1](effects.md), [eff.with.1](effects.md), [eff.control.1](effects.md) |
| E0607 | Effects inferred without end | [eff.infer.1](effects.md) |
| E0608 | A parameter of `main` that is not a root capability (a struct marked `#[root_capability]`), or one taken twice | [main.root.1](items/functions.md) |
| E0610 | A task spawned into a scope opened outside a `with` whose handler it uses, or outside the `with Alloc` block it is started in | [task.with.1](concurrency.md), [alloc.task.2](alloc.md) |
| E0611 | A runtime installed other than by `main`'s outermost `with`, once | [task.runtime.1](concurrency.md) |
| E0612 | `Alloc` named in a signature | [alloc.ambient.1](alloc.md) |
| E0614 | In a `#[no_alloc]` function, a call that asks an allocator for storage, or may | [alloc.none.1](alloc.md), [attr.no-alloc.1](attributes.md) |
| E0615 | In a program whose manifest has `alloc = "checked"`, a call that may ask for storage with a form that traps where there is no room | [alloc.checked.1](alloc.md) |
| E0613 | In a `with Alloc` block, a need met by a trait's handler installed outside it, of a trait that does not promise `KeepsNothing` | [alloc.handler.1](alloc.md), [alloc.handler.2](alloc.md) |
| E0609 | A handler's effect in the bound of a closure parameter, or in a stored or returned closure's type: a closure's needs are met where it is written | [expr.closure.effects.2](expressions/closures.md), [expr.closure.stored.1](expressions/closures.md), [expr.closure.result.1](expressions/closures.md) |
| E0801 | A closure whose kind is weaker than a bound needs, or an anonymous impl's method that changes what it owns without `&mut self`, or moves it out | [expr.closure.param.1](expressions/closures.md), [expr.anon-impl.2](expressions/closures.md) |
| E0802 | A stored closure (`Box<dyn Fn…>`) that captures a local holding a borrow | [expr.closure.stored.1](expressions/closures.md) |
| E0803 | `escape` with no function to leave: in a stored closure, a `defer` block, an anonymous impl's method, a test or a const | [expr.escape.2](expressions/closures.md) |
| E0701 | A path or import naming an item its module cannot see, or a field or function that is the prelude's own | [mod.vis.1](modules.md), [mod.vis.3](modules.md), [mod.use.1](modules.md) |
| E0702 | A `use` that names nothing, a glob import of a module not named `prelude`, or a declared module | [mod.use.1](modules.md), [mod.use.glob.1](modules.md), [mod.tree.1](modules.md) |
| E0703 | An item whose signature names something less visible than itself | [mod.expose.1](modules.md) |
| E0704 | A manifest that is not as a manifest is, or names files that are not there | [mod.1](modules.md), [mod.tree.1](modules.md), [comptime.config.1](comptime.md) |
| E0705 | Mods that depend on each other in a cycle | [mod.dep.1](modules.md) |
| E0706 | A `#![component(…)]` or `#[placement(…)]` naming no placement, or a module made a component twice | [dist.component.1](distribution.md), [dist.placement.1](distribution.md) |
| E0707 | A component's function needing an effect its placement may not use | [dist.placement.1](distribution.md) |
| E0708 | A component's code calling another component's function directly, not through its client | [dist.client.1](distribution.md) |
| E0709 | A component's code breaking its recorded contract | [dist.contract.1](distribution.md) |
| E0710 | A `client` component calling an operation whose result or errors carry a `Secret` | [dist.trust.2](distribution.md) |
| E0711 | A `client` or `peer` component calling an operation that takes an argument other than as `remote::Untrusted<T>` or a refined type | [dist.trust.1](distribution.md) |
| E0416 | `#[derive(Default)]` on an enum without one `#[default]` unit variant | [attr.derive.default.1](attributes.md) |
| E0417 | `.clone()` written on an `Rc` or a `Weak`, which is `.share()` | [rc.clone.1](rc.md) |
| E0901 | `str` or a slice named where it would need a size | [text.str.2](text.md), [type.slice.1](types.md) |
| E0902 | An invalid literal: a `fmt` hole, or a tag's, without an expression, a lone `}` in a tag's literal with holes, or a block literal's line indented wrongly | [expr.fmt.2](text.md), [text.lit.block.1](text.md), [comptime.tag.2](comptime.md) |
| E1001 | Compile-time code calling a function that is not a `const fn`, or reaching one through a trait that has an `if const` on the target or the configuration | [comptime.const-fn.2](comptime.md), [comptime.config.check.1](comptime.md), [attr.around.args.1](attributes.md) |
| E1002 | Compile-time code with an effect or an error | [comptime.const-fn.2](comptime.md) |
| E1003 | A const whose type holds a `&mut` borrow, a view, or a borrow of a value holding one | [comptime.static.3](comptime.md) |
| E1004 | Evaluating a const when compiling traps or runs out of steps, or a check of each instance of generic code in a program of more than 100,000 of them | [comptime.eval.1](comptime.md), [refine.pure.1](refinements.md), [alloc.none.1](alloc.md) |
| E1005 | `#[around]` without a wrapper, or with one that is not a function's path or a call of one | [attr.around.1](attributes.md) |
| E1006 | A derive function not written as `const fn f(t: type) -> Impl<Tr>` with one `impl Tr for t` as its body, a `#[derive_by]` naming none, a derive function called, `type` elsewhere than there and a template's `const W: type`, or a `#[reads]` not written as one | [comptime.derive.1](comptime.md), [comptime.type.1](comptime.md), [comptime.derive.reads.1](comptime.md), [comptime.derive.reads.3](comptime.md), [comptime.derive.reads.4](comptime.md), [comptime.derive.reads.5](comptime.md) |
| E1007 | A template's `inline for`, reflected field or `if const` written where, or as, it cannot be; a type as a value where no block names it, or a `const W: type` that is given none; an `if const` condition that is not one on the target or the mod's configuration; a value the configuration does not have; an `if const` type, items, members or arms decided by `target.debug`, or a branch of one that no setting takes | [comptime.template.field.1](comptime.md), [comptime.type.2](comptime.md), [comptime.template.type.1](comptime.md), [comptime.target.1](comptime.md), [comptime.config.2](comptime.md), [comptime.config.3](comptime.md), [comptime.config.type.1](comptime.md), [comptime.config.item.1](comptime.md), [comptime.config.member.1](comptime.md), [comptime.config.check.1](comptime.md) |
| E1008 | A const whose value cannot be static data: a closure, a `dyn` value, or a pointer C gave | [comptime.static.2](comptime.md) |
| E1009 | A const that is not `Copy` used by value, a move of static data | [comptime.static.2](comptime.md) |
| E1010 | An error compile-time code reported with `compile_error` | [comptime.error.1](comptime.md) |
| E1011 | A tagged literal whose tag is not a `#[tag]` `const fn` in scope taking a `&str` or a `&[&str]` | [comptime.tag.1](comptime.md), [comptime.tag.2](comptime.md) |
| E1012 | A tagged literal whose fields cannot be: the names are not distinct field names, or a type is not one a field can have | [comptime.tag.fields.2](comptime.md) |
| E1013 | An attribute on a type, a field or a variant that no derive of the type reads, a key its derive does not declare or declares for something else (`on field`), a key twice, a value that is not a literal or not of the type the key is declared with, a path that names no function, no const or no type, or gives type arguments it does not take, a function or a const of another signature or type than the key declares, or one a template refuses | [comptime.derive.reads.1](comptime.md), [comptime.derive.reads.2](comptime.md), [comptime.derive.reads.3](comptime.md), [comptime.derive.reads.4](comptime.md), [comptime.derive.reads.5](comptime.md), [comptime.derive.reads.6](comptime.md), [comptime.derive.reads.7](comptime.md), [comptime.template.field.4](comptime.md) |
| E1014 | An attribute on a property's parameter that is not `#[prop(range = low..high)]` (or `low..=high`) or `#[prop(by = f)]`, or a second one | [test.property.7](items/tests.md) |
| E1101 | A literal its refined type's predicate does not hold for | [refine.lit.1](refinements.md) |
| E1102 | A contract or an invariant that is not pure, or a refinement's predicate or an invariant that is not a matter of the value alone | [contract.2](contracts.md), [contract.invariant.1](contracts.md), [contract.invariant.3](contracts.md), [refine.pure.1](refinements.md) |
| E1103 | `old(e)` of a value that is not `Copy`, or with other than one value | [contract.old.1](contracts.md) |
| E1104 | A check that cannot pass, so that it traps whenever it runs: a call that breaks a `requires`, an index or a part out of bounds, a division by zero, an overflow, a struct's invariant | [contract.certain.1](contracts.md), [trap.certain.1](traps.md) |
| E1105 | A refinement whose predicate reads what can change with no `&mut` borrow of the value: a cell, a `Weak`, a channel's end, a raw pointer, a `dyn` value or a closure, or an invariant that reads what a field borrows by `&mut` | [contract.invariant.4](contracts.md), [refine.shared.1](refinements.md) |

**Warnings** have codes of the same form starting with `W`, in the same blocks. They do not stop a
program from running, and conformance tests expect them like errors.

| Code | Meaning | Rule |
|---|---|---|
| W0201 | An unreachable `match` arm | [expr.match.unreachable.1](expressions/match.md) |
| W0202 | A field of an odd-width integer outside a packed struct | [num.types.3](numbers.md) |

Implementations may add codes of their own outside the `E` series. The stage-0 compiler reports
`I0001` for valid Moddil it does not support yet, and `I0002` for a program a backend did not
compile because it is past a limit of the backend's, or by a fault of the compiler's own.
