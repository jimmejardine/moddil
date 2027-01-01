# Moddil 2027: the reference

The normative rules of the 2027 edition. It grows with the compiler: a feature is
done only when it has paragraphs here, conformance tests in
[`conformance/2027/`](../../conformance/README.md) and an implementation
([`specs/definition.md`: Written with the compiler](../../specs/definition.md#written-with-the-compiler)).

**Status:** the rules of everything the compiler has; the pages below are the list of it. What the
specs describe and the compiler does not have yet is in the
[roadmap](../../specs/roadmap.md#roadmap), and is not here.

## Paragraphs

Every rule is a paragraph that starts with its **stable ID** in bold, such as
**expr.arith.overflow.1**. An ID never changes meaning; a rule that changes gets a new ID, and the
old one is marked with the edition that retired it. Conformance tests cite the IDs they cover
(`// covers: expr.arith.overflow.1`), and the conformance runner checks that every ID here is cited
and that every cited ID exists.

Each page lists its diagnostics by code; the codes are in [Diagnostics](diagnostics.md).

## Pages

- [Syntax](syntax.md)
- [Names](names.md), [Modules and mods](modules.md)
- Items: [Functions](items/functions.md), [Tests](items/tests.md), [Structs](items/structs.md),
  [Enums](items/enums.md), [Traits](items/traits.md), [Impls](items/impls.md)
- [Attributes](attributes.md)
- [Types](types.md), [Numbers](numbers.md), [Units of measure](units.md), [SIMD](simd.md), [Generics](generics.md), [Text](text.md),
  [Compile-time evaluation](comptime.md), [Refinements](refinements.md)
- [The prelude](prelude.md) ([source](prelude/))
- [Statements](statements.md)
- [Patterns](patterns.md)
- [Ownership](ownership.md), [Borrows](borrows.md), [Views](views.md),
  [Shared values: `Rc` and `Weak`](rc.md), [The allocator in scope](alloc.md),
  [Secrets](secrets.md), [Linear types](linear.md)
- [Iteration and collections](collections.md) ([core source](core/collections.moddil))
- [Errors](errors.md), [Effects](effects.md), [Contracts](contracts.md),
  [Concurrency](concurrency.md), [Unsafe code](unsafe.md), [The operating system](os.md),
  [GPU kernels](gpu.md), [C interop](interop.md), [Distributed programs](distribution.md),
  [Environment variables](environment.md)
- Expressions: [Evaluation](expressions/evaluation.md), [Literals](expressions/literals.md),
  [Arithmetic](expressions/arithmetic.md), [Bitwise operators](expressions/bitwise.md),
  [Comparisons](expressions/comparison.md), [Logic](expressions/logic.md),
  [Blocks](expressions/blocks.md), [`if`](expressions/if.md), [Calls and `return`](expressions/calls.md),
  [Assignment](expressions/assignment.md), [Tuples, structs and variants](expressions/structs.md),
  [Fields](expressions/fields.md), [Methods](expressions/methods.md),
  [Arrays and indexing](expressions/arrays.md),
  [Closures and anonymous impls](expressions/closures.md), [`match`](expressions/match.md),
  [Loops](expressions/loops.md), [`assert`](expressions/assert.md),
  [`unreachable` and `todo`](expressions/unreachable.md)
- [Traps](traps.md)
- [Diagnostics](diagnostics.md)
