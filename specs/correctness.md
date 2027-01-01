# Correctness: Contracts, Testing and Verification

This document specifies Moddil's correctness tooling: the v1 tools, the reserved proof syntax, the
[rules fixed early](#rules-fixed-from-the-start), the runtime checking policy (an ambient
`Contracts` handler), the verifier and the assurance levels.

## Summary

Moddil's correctness tooling is **cheap by default and deep on demand**:
- **v1 (easy wins):** contracts as syntax, validated newtypes, built-in property testing and
  fuzzing, mutation testing, a Miri-style checker, systematic concurrency testing, and differential
  testing of the compiler's backends ([Easy wins (v1)](#easy-wins-v1)).
- **Designed in now, built later:** proofs written in Moddil itself (SMT-backed), refinement types,
  bounded model checking, protocol verification, and assurance levels per mod ([State of the art not
  to miss (design now, build later)](#state-of-the-art-not-to-miss-design-now-build-later)).
- A handful of **rules are fixed from the start**, because they are expensive to retrofit ([Rules
  fixed from the start](#rules-fixed-from-the-start)).
- **Which contracts are checked at run time** is chosen by an ambient `Contracts` handler, installed
  per scope like any other handler ([Checking policy: the `Contracts`
  handler](#checking-policy-the-contracts-handler)).

## Why Moddil is unusually well placed

Most languages bolt verification on afterwards and fight their own semantics. Several parts of
Moddil's design remove the usual obstacles:

| Design rule | What it gives correctness tooling |
|---|---|
| **Effects** ([Effects and capabilities as a unifying idea](effects-and-capabilities.md)) | The compiler can *check* that contract expressions are pure; most languages can only trust them to be. Effect handlers swap real I/O, time and scheduling for test versions. |
| **Ownership; immutable rc contents; shared mutation only in sync cells** ([`memory.md`](memory.md)) | No unrestricted aliasing, so a verifier knows what a function can modify (the "frame problem"). This is why Verus, Prusti and Creusot work for Rust and why C/C++ verification is so hard. |
| **Linear resources** | Typestate: protocols such as "open → write → commit or rollback" checked by the type system. |
| **The MIR interpreter** ([`compiler.md`: The interpreter and differential testing](compiler.md#the-interpreter-and-differential-testing)) | A Miri-style undefined-behaviour checker, and one of the runners generated programs compare. |
| **Deterministic runtime** (`moddil/runtime-sim`, [Determinism and reproducibility](determinism.md)) | Reproducible tests and systematic exploration of task interleavings. |
| **Comptime and static reflection** | Test-data generators derived from types (`#[derive(Arbitrary)]`); contracts on literals checked at compile time. |

## Easy wins (v1)

### Contracts as syntax

```rust
fn withdraw(account: &mut Account, amount: Money) -> Money
    requires amount > 0
    requires account.balance >= amount
    ensures  account.balance == old(account.balance) - amount
{ … }

struct OrderBook {
    bids: SortedVec<Level>,
    asks: SortedVec<Level>,
    invariant bids.is_empty() || asks.is_empty() || bids.best() < asks.best()
}
```

- `requires`, `ensures`, `invariant`, and `old(expr)` in postconditions (Eiffel, Ada 2012, SPARK,
  Dafny). Contracts are clauses after the signature, not attributes ([`syntax.md`](syntax.md)).
- **Contract expressions must be pure**, checked by the effect system.
- **Contracts on effect traits bind every handler.** A `requires` or `ensures` on a trait method
  (`Db::put`) applies to every handler, under the same Liskov rule. Properties about *how* effects
  are used ("called at most once", "commit or roll back") are not contracts: they are types
  (`FnOnce`, linear values, typestate, [`resources.md`](resources.md)), and temporal properties are
  checked by simulation and property tests ([`determinism.md`](determinism.md)).
- Contracts are part of the **mod interface**: shown by the language server, included in generated
  docs, subject to semver, and visible in semantic diffs ([Diffs, code review and version
  control](semantic-vcs.md)). A trait impl may weaken preconditions and strengthen postconditions,
  never the reverse (Liskov).
- **A contract known to be broken is a compile-time error.** *As built:* a call whose arguments
  are known to break a `requires` of its callee (`withdraw(account, -5)` against
  `requires amount > 0`) and a struct literal or method known to break an invariant that
  compares its fields are error E1104, with what is known of the values
  ([`performance.md`: Checks and their elision](performance.md#checks-and-their-elision)); an
  `ensures` and a trait's method's contracts are checked when the program runs only.
- Runtime checking policy: see [Checking policy: the `Contracts`
  handler](#checking-policy-the-contracts-handler).

### Checking policy: the `Contracts` handler

**Which contracts are checked at run time is set by an ambient `Contracts` handler.** Like
`log`, it is always present and never written in signatures ([`effects-and-capabilities.md`: The
effect catalogue](effects-and-capabilities.md#the-effect-catalogue)). Installing a handler changes
the policy for a scope, including the tasks spawned in it:

```rust
fn main(…) {
    with Contracts = contracts::pub_preconditions() { app::run() }
}

test "pricing" for price {
    with Contracts = contracts::all() { … }
}

with Contracts = contracts::none() { book.match_orders() }   // a measured hot path opts out locally
```

- **Policies:** `all`, `pub_preconditions` (preconditions of `pub` functions, the Ada and Eiffel
  default), and `none`.
- **Defaults come from the build profile:** debug builds and tests start with `all`; release
  builds start with `pub_preconditions`. Code that installs nothing gets the default.
- **The policy never changes results, only whether a broken contract is caught.** A check that runs
  and fails traps (D13); a check that is skipped does nothing. So, like `log`, the handler cannot
  feed values back into the program.
- **Zero cost when known.** When the handler is known at compile time (the usual case, from the
  profile or a `with` around a call tree), unchecked contracts compile away; otherwise each check
  is one branch on the policy.
- **Proven contracts are never checked.** A contract discharged by the verifier
  ([Proofs in Moddil itself](#proofs-in-moddil-itself)) is erased whatever the policy.
- **`requires always` cannot be switched off.** `requires always len <= MAX` is checked under every
  policy, including `none`, unless the verifier has proven it. It is for safety and security
  boundaries such as an `unsafe fn`'s preconditions or a buffer-size limit.

### Validated newtypes (lightweight refinements)

```
type Port = u16 where self >= 1024;
type Price = i64 where self > 0;

let p = Port::new(raw)?;      // fail(RefinementError): invalid input is an error (class 1)
let q: Port = 8080;           // literal checked at compile time
```

- `where` is the only refinement form; ranges are written `where self in 1..`
  ([`syntax.md`](syntax.md)).
- **A failed check raises the standard `RefinementError { ty, clause, value }`**, naming
  the newtype and the `where` clause that failed. A newtype that wants its own error writes an
  ordinary constructor (`fn parse(s: &str) -> Port with fail(PortError)`) that checks first, so the
  `where` form stays one line.
- "Parse, don't validate": once you hold a `Port`, the invariant holds, and it is not checked
  where the value is used. Outside `unsafe`, code that could change a refined value through its
  base is checked where it does: a refined value lent mutably as its base (a `&mut self` method of
  the base, a `&mut` borrow given to a function) is checked when the call it was lent to returns,
  and so is what a function of its base's trait made, directly or through `dyn`; a `&mut` borrow
  of it as its base that outlives a call is a compile error (`reference/2027/refinements.md`,
  **refine.base.2**, **refine.base.3**, which also lists what is not checked yet).
- Construction from untrusted input fails with a typed error, so R3 forces callers to handle bad
  input.
- These are the natural boundary between *errors* (bad input) and *bugs* (a broken contract inside
  trusted code).

### Property-based testing, with contracts as free oracles

```rust
property "never overdraws" for withdraw (account: Account, amount: Money) {
    try { withdraw(&mut account, amount) } catch { _ => {} }
    assert(account.balance >= 0);
}
```

- Built into the test runner (`moddil/prop`), with generators derived from types
  (`#[derive(Arbitrary)]`) and automatic **shrinking**, which reduces a failing input to the
  smallest case that still fails (QuickCheck, Hypothesis, proptest).
- **Contracts are oracles.** Any function with contracts can be tested automatically: generate
  inputs that satisfy `requires`, run, check `ensures` and invariants (Eiffel AutoTest). Tests come
  for free from specifications. A mod asks for them in its manifest (`contracts = "tested"`), since
  a made value may run a function for very long.
- **A failure is kept**: what the value was drawn with goes into a file of the project
  (`moddil.failures`), and later runs try it first. A draw is kept, not the value, so that no type
  has to be read back from text.

### Fuzzing, doc tests and snapshot tests

- **Coverage-guided fuzzing** in the standard test runner (Go `go test -fuzz`, cargo-fuzz): fuzz
  targets look like tests, and failing inputs are saved as regression tests.
- **Doc tests**: examples in documentation are compiled and run (Rust). In Moddil they carry
  expected results and run under the simulation runtime; all of this section's tools attach to the
  declaration they test ([`docs.md`](docs.md)).
- **Snapshot / golden tests** (`insta`), useful for generated code and comptime expansions.

### Mutation testing

The tool makes small deliberate changes (`<` to `<=`, deleting a statement, swapping a branch) and
checks that some test fails (cargo-mutants, PIT, Stryker). A surviving mutant points at an untested
behaviour.

This matters more than usual for Moddil: **LLM-written tests are often weak or tautological**
([LLMs as first-class programmers](agent-interface.md)). Mutation scores give reviewers an objective
measure of whether a PR's tests actually test anything, and can be shown in the PR summary.

### A Miri-style checker

Run tests on the MIR interpreter with extra checks: `unsafe` code obeying aliasing and validity
rules, FFI boundaries, use of uninitialised memory (Rust's Miri). This is nearly free, since the
interpreter exists for comptime. It must pass before a mod with the `unsafe` capability is published
([`unsafe.md`: Checking](unsafe.md#checking)).

### Systematic concurrency testing

See also [`determinism.md`: Deterministic simulation
testing](determinism.md#deterministic-simulation-testing).

Because scheduling is an effect, `runtime-sim` can explore task interleavings: random, PCT (a
probabilistic strategy with good bug-finding guarantees), or exhaustive for small tests (Loom,
shuttle, Coyote, FoundationDB). Every failure replays from a seed ([Determinism and
reproducibility](determinism.md)).

### Differential testing of the compiler

Run generated programs (Csmith, YARPGen style) through the MIR interpreter, Cranelift, LLVM and
WASM backends; any disagreement is a compiler bug. Since all of them share the front end,
metamorphic testing covers it: a program rewritten into an equivalent form (a call inlined,
names changed, an `if` negated with its branches swapped) must give the same result
([`roadmap.md`](roadmap.md), P108).

## State of the art not to miss (design now, build later)

### Proofs in Moddil itself

Deductive verification in the same language and toolchain, as Verus (Rust), Dafny, SPARK, Prusti and
Creusot do:
- **ghost code** (`ghost` variables, spec-only functions) and `proof { … }` blocks, **erased at
  compile time**, so proofs cost nothing at runtime;
- loop invariants, and `decreases` clauses for termination;
- an SMT solver (Z3 or cvc5) discharges proof obligations.

Verus's linear ghost permissions are a particularly good fit for Moddil's ownership model.
The syntax and erasure semantics are reserved from the start, though the verifier ships later.
*Why:* adding them once code exists would break that code.

**The verifier is part of the toolchain.** `moddil verify` is a subcommand like the
others ([`toolchain.md`](toolchain.md)): the compiler parses ghost code, erases it, and generates
the proof obligations; the verifier sends them to a solver.

- **Z3 is the default solver**, with cvc5 as an optional cross-check.
- **The solver is pinned** in the lockfile like a dependency, so a proof that passes once passes
  everywhere ([`packages-and-supply-chain.md`](packages-and-supply-chain.md)).
- **Limits count solver steps, not seconds** (Z3's resource limit), so a proof does not pass on a
  fast machine and fail on a slow one.
- **Results are cached** by a hash of the obligation and the solver version, so unchanged code is
  not re-proven ([`build-times.md`](build-times.md)).
- **Output is structured** for people and agents ([LLMs plus
  verification](#llms-plus-verification)).

### Assurance levels per mod

Following SPARK's graded levels (Stone, Bronze, Silver, Gold, Platinum), a mod declares how far it
is verified:

| Level | Meaning |
|---|---|
| **L0** | Contracts checked at runtime; tests and property tests pass |
| **L1** | **No traps**, proven: no integer overflow, division by zero, out-of-bounds index or `unreachable` reachable. This complements R3: errors are handled, *and* nothing crashes. |
| **L2** | Functional correctness proven against the contracts |

A single function can ask for a higher level than its mod with `#[assure(L1)]`, for example the
arithmetic core of a risk check in an L0 mod.

**The annotation budget:** typical code should reach L1 with contracts on `pub` functions only, the
verifier inferring loop invariants where it can. This is measured on the reference examples as
annotation lines per 100 lines of code (at most 5 for L1) and published with each release.

The level is part of mod metadata and the audit trail ([Package management and supply-chain
security](packages-and-supply-chain.md)), so a dependency's assurance is visible before you depend
on it. The HFT risk module would target L2.

### Refinement types with automatic proofs

Liquid Haskell, Flux (for Rust) and F\* attach logical predicates to types and prove them
automatically, without proof scripts. In Moddil this drives **bounds-check elision** (error-handling
D7) and index safety, and generalises [Validated newtypes (lightweight
refinements)](#validated-newtypes-lightweight-refinements)'s `where` clauses from runtime checks to
static proofs.

### Bounded model checking

Kani (Rust, via CBMC) proves a property for *all* inputs up to a bound. Its proof harnesses look
like tests, so engineers adopt it easily. Moddil's bounded model checking takes the same form:
harnesses attached to their subject like tests
([`testing.md`](testing.md#correctness-tools-in-the-same-place)). It works on instance MIR, as Kani
works on Rust's MIR through CBMC, so what it checks is what every backend compiles
([`mir.md`](mir.md)).

### Protocol and distributed verification

- **Choreographies and session types** ([Distributed and multi-tier programs](distribution.md)) are
  deadlock-free by construction.
- **TLA+** and **P** (used at AWS and Microsoft) model-check distributed protocols. Deterministic
  simulation ([Determinism and reproducibility](determinism.md)) is a cheaper complement to such
  checkers.

### Information flow

Type-level taint tracking and non-interference: secrets never reach the `client` placement, and
untrusted input reaches sensitive sinks only after validation ([Distributed and multi-tier
programs](distribution.md)). This is both a security and a correctness property.

### A formal semantics of the core

A mechanised model of Moddil-core (for example in Lean), as WebAssembly (WasmCert), CakeML and
CompCert have, used to validate the conformance suite's core tests. This keeps "what Moddil means"
precise, which every other tool here depends on. How the model and the reference relate is set out
in [`definition.md`: Two artefacts, one meaning](definition.md#two-artefacts-one-meaning).

### LLMs plus verification

Agents can now write code *and* its proofs, with the verifier as the arbiter ("vericoding"). The
spec is what the human reviews; the proof certifies that the code meets it. To support this:
- verifier output must be **structured**: failing obligations, counterexamples, and suggested
  invariants, in a form agents can act on ([LLMs as first-class programmers](agent-interface.md));
- **spec inference**: tools or LLMs propose candidate contracts and invariants (Daikon-style), and
  humans approve them.

### Static analysers

Abstract-interpretation tools (Infer, Astrée, IKOS) can be added later as tooling. They do not
require any language design beyond a well-specified MIR.

## Rules fixed from the start

These rules are fixed from the start, because they are expensive to change once code exists.

1. **Contract syntax**: `requires`, `ensures`, `invariant`, `old`; contract expressions pure,
   enforced by effects.
2. **Ghost code and erasure**: what can appear only in specs and proofs, and the guarantee that it
   is erased.
3. **Contracts in interfaces**: part of the mod's public surface, under semver, in semantic diffs,
   with Liskov rules for trait impls.
4. **A runtime contract failure traps (class 3)** ([`error-handling.md`](error-handling.md) D13).
   A broken contract is a bug, not an error. Untrusted input goes through validated newtypes or
   explicit checks that return errors (class 1).
5. **Runtime checking policy**: an ambient `Contracts` handler, `all` in debug builds and
   `pub_preconditions` in release, replaceable per scope ([Checking policy: the `Contracts`
   handler](#checking-policy-the-contracts-handler)).
6. **Assurance levels** as mod metadata, L1 including overflow ([Assurance levels per
   mod](#assurance-levels-per-mod)).

## Fit with the reference examples

| Example | What correctness tooling gives it |
|---|---|
| [Game](examples/multiplayer-game.md) | Differential tests that the shared simulation gives identical results on WASM and native; simulation tests with many clients |
| [HFT](examples/hft-platform.md) | Risk limits as contracts, with the risk module at L1 or L2; property tests on the order book; interleaving tests for lock-free queues |
| [Web store](examples/web-store.md) | Validated newtypes for money, IDs and quantities; contracts on checkout; property tests on pricing |
| [Hashiverse](examples/hashiverse.md) | Fuzzing the wire protocol against the Rust implementation; contracts and L1 on crypto and PoW code |

## Background

The problem and the state of the art behind this design.

- **Problem.** Tests show the presence of bugs, not their absence; specifications live in comments
  or nowhere.
- **State of the art.** Ada/SPARK, Eiffel (design by contract), Dafny, Verus (Rust), Liquid Haskell,
  Lean 4, Prusti/Kani for Rust, property-based testing (QuickCheck, Hypothesis).
- **Directions.** Contracts are syntax, not library calls; checked at runtime in debug, optionally
  proven by an SMT-backed verifier for critical modules; property tests generated from contracts.
  This becomes much more valuable with LLMs, which can write proofs and code against a fixed spec.

## Alternatives considered

- **Exporting choreographies to TLA+ or P:** choreographies are deadlock-free by construction and
  deterministic simulation tests them; an exporter to a protocol model checker is a community
  tool.
- **Contracts as attributes** (`#[requires(…)]`): not taken. Contracts are clauses after the
  signature ([`syntax.md`](syntax.md)).
- **Contracts on how effects are used** ("called at most once", "commit or roll back"): not taken.
  These are expressed as types (`FnOnce`, linear values, typestate), and temporal properties are
  checked by simulation and property tests.
- **A second refinement form for ranges**: not taken. Ranges are written `where self in 1..`, so
  `where` is the only form.
- **A custom error per validated newtype in the `where` form**: not taken. Every failed check
  raises `RefinementError`, and a newtype that wants its own error writes an ordinary constructor,
  so the `where` form stays one line.

## Prior art

- Bertrand Meyer, *Object-Oriented Software Construction* (Eiffel, design by contract); Eiffel
  AutoTest.
- Ada 2012 contracts; SPARK and its assurance levels (AdaCore, *Implementation Guidance for the
  Adoption of SPARK*).
- Dafny (Leino); Verus; Prusti; Creusot; Kani.
- Liquid Haskell; Flux; F\*.
- QuickCheck (Claessen & Hughes, 2000); Hypothesis; proptest.
- Go native fuzzing; libFuzzer; cargo-fuzz.
- cargo-mutants; PIT; Stryker.
- Rust Miri; Loom; shuttle; Coyote; PCT (Burckhardt et al., 2010).
- Csmith (Yang et al., PLDI 2011); YARPGen.
- TLA+ (Lamport); the P language.
- WasmCert; CakeML; CompCert.
- Daikon (Ernst et al.) for invariant inference.
