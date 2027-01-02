# Traps

**trap.1** A trap stops the program: nothing after the failing operation runs, and the program
cannot catch or resume it, but in an isolated scope, which a trap fails instead
([Concurrency](concurrency.md)). A test that traps fails. Which operations trap is stated with each
operation; the trap reports where it happened. A failed [`assert`](expressions/assert.md) is a trap
too, and reports the value of each part of its condition that was evaluated and still holds one (not
one moved away, as into a call that takes it); so is an error that `?!` said cannot happen, which
reports its reason ([Errors](errors.md)), and a reached `unreachable` or `todo`, which report theirs
([`unreachable` and `todo`](expressions/unreachable.md)). A program built ahead of time, natively or
as WebAssembly, reports a trap's kind, its reason and its place, in the same words; the values of an
`assert`'s parts are shown by `moddil run` and `moddil test` only. A trap is not an error: an error
is a value the program handles. Besides those, indexing out of bounds ([Arrays and
indexing](expressions/arrays.md)), filling a `Buf` past its capacity
([Collections](collections.md)), a broken precondition or postcondition ([Contracts](contracts.md)),
a deadlock, every task waiting ([Concurrency](concurrency.md)), and what waits for the runtimes, a
`select` on a `#[selectable]` function (**task.select.3**), trap.

**trap.note.1** A trap may carry a **note**, made when it happens, of what the place of its check
does not say: a deadlock's, what each task waits for; a trap's in a GPU kernel, which instance it
was in ([GPU kernels](gpu.md), **gpu.trap.2**); another trap's in a span, the spans it was in
([Effects](effects.md), **obs.span.4**). The trap's report shows it after the place, and an
isolated scope's `Trapped` has it as `note` (**task.isolate.1**), but for a deadlock's. Most traps
have none.

**trap.certain.1** A trap that is certain is not left for the program to find: an operation the
compiler shows traps whenever it runs is an error when compiling (E1104), under the rules of
[Contracts](contracts.md) (**contract.certain.1**, **contract.certain.2**), which say which traps
those are and where none is reported.
