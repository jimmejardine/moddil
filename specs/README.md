# Moddil specifications

These documents are Moddil's design, one per area. Each holds the area's specification, with a
short reason where one is not obvious, then its open questions, the alternatives considered and
the prior art. Start with [Why Moddil](vision.md) for the thesis and
[A tour of Moddil](tour.md) for a complete program.

What is built is defined by the [reference](../reference/README.md): normative rules with stable
paragraph IDs, generated in part from the Lean core model, against which the conformance suite
(`conformance/`) checks every implementation ([`definition.md`](definition.md)). A spec says what
Moddil is and why; once a rule is built, the reference states it exactly, and the spec links to it
rather than restating it. What is still to build is in the [roadmap](roadmap.md).

## Index

Status legend:

| Marker                 | Meaning                                                                                                |
| ---------------------- | ------------------------------------------------------------------------------------------------------ |
| 🟠 **major questions** | Open questions could still change the core design, or the document is a proposal not yet confirmed     |
| 🟡 **minor questions** | Specified; the questions left are details, in the document's *Open questions* (the marker links there) |
| 🟢 **complete**        | Specified, with no open questions                                                                      |
| **reference**          | Supports the specs without specifying anything: a tour, a glossary, the thesis, plans, sources         |

Rule of thumb: 🟠 if an open question could change language semantics or a requirement, or the
document is still a proposal; 🟡 if what is left is detail, tooling or operations.

The table is in reading order for someone new to Moddil: **start here** for the thesis, the
fixed requirements, the reference programs and the syntax; then **the language** itself; how
**running programs** are placed and coordinated; the **library and ecosystem**; the **tools and
workflow**; and last **the project**. The order is for reading, not priority.

| Area                                                               | Status                                                            | Covers                                                                                                   |
| ------------------------------------------------------------------ | ----------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| **Start here**                                                     |                                                                   |                                                                                                          |
| [Why Moddil](vision.md)                                            | reference                                                         | What Moddil builds on, why it should exist, the themes that recur, where its goals pull apart            |
| [A tour of Moddil](tour.md)                                        | reference                                                         | One small service and its simulated tests, as the `tour/shorty` mod, and the gaps it exposed             |
| [Requirements and non-goals](requirements.md)                      | [🟡 minor questions](requirements.md#open-questions)              | The firm requirements R1–R4, and what Moddil does not try to be                                          |
| [Reference examples](examples/README.md)                           | 🟢 complete                                                       | The programs the design answers to: game, HFT, web store, Hashiverse, firmware; Mandelbulb, fumoca, Talk |
| [Surface syntax](syntax.md)                                        | 🟢 complete                                                       | Rust's syntax, and each place Moddil departs from it and why                                             |
| [Language definition and conformance](definition.md)               | 🟢 complete                                                       | The reference, the core model and the conformance suite, and how they agree                              |
| [Glossary](glossary.md)                                            | reference                                                         | One line per Moddil term, linked to its definition                                                       |
| **The language**                                                   |                                                                   |                                                                                                          |
| [Effects and capabilities](effects-and-capabilities.md)            | [🟡 minor questions](effects-and-capabilities.md#open-questions)  | Effects as traits passed implicitly, handlers, and capabilities from `main`                              |
| [Memory: ownership, borrowing and sharing](memory.md)              | [🟡 minor questions](memory.md#open-questions)                    | Ownership, second-class borrows, view types, `Rc` sharing, the allocator in scope                        |
| [Resources: drop, cleanup and linear types](resources.md)          | 🟢 complete                                                       | Destruction, cleanup that can fail, and linear types                                                     |
| [Values: copy, clone and equality](values.md)                      | 🟢 complete                                                       | What copies, what clones, and what equality means                                                        |
| [Error handling](error-handling.md)                                | 🟢 complete                                                       | R3: errors as values, `?`, error sets, traps, suppressed errors                                          |
| [Type system core](types.md)                                       | [🟡 minor questions](types.md#open-questions)                     | Traits, generics, optional values and paradigms, with no lifetimes                                       |
| [Functions and closures](closures.md)                              | 🟢 complete                                                       | Functions, lambdas and what they capture                                                                 |
| [Modules, visibility and program structure](modules.md)            | 🟢 complete                                                       | The file tree as the module tree, visibility, mods                                                       |
| [`unsafe` and the safety boundary](unsafe.md)                      | 🟢 complete                                                       | What needs `unsafe`, its contracts, and the undefined behaviour it can reach                             |
| [Security model](security.md)                                      | 🟢 complete                                                       | The guarantee the security mechanisms of the other areas add up to                                       |
| [Numerics and data](numerics.md)                                   | 🟢 complete                                                       | Integers, floats, overflow and conversions                                                               |
| [Units of measure](units.md)                                       | 🟢 complete                                                       | Quantities with units, checked at compile time and erased at run time                                    |
| [Text and strings](text.md)                                        | 🟢 complete                                                       | UTF-8 strings, bytes, paths and formatting                                                               |
| [Compile-time evaluation](comptime.md)                             | [🟡 minor questions](comptime.md#open-questions)                  | Metaprogramming as ordinary code run by the compiler, reflection and derives, with no macros             |
| [Correctness: contracts, testing and verification](correctness.md) | [🟡 minor questions](correctness.md#open-questions)               | Contracts, refinements, property tests, the verifier and the assurance levels                            |
| **Running programs**                                               |                                                                   |                                                                                                          |
| [Concurrency across CPUs](concurrency.md)                          | 🟢 complete                                                       | Structured tasks, data-race freedom by construction, cancellation                                        |
| [Runtime: scheduling, executors and I/O](runtime.md)               | 🟢 complete                                                       | The runtimes, executors and I/O reactor that run tasks, by target                                        |
| [Performance model](performance.md)                                | 🟢 complete                                                       | Hot paths, checks and their elision, optimisation and benchmarks                                         |
| [GPUs and accelerators](accelerators.md)                           | [🟡 minor questions](accelerators.md#open-questions)              | The concurrency rules extended from CPUs to devices                                                      |
| [Distributed and multi-tier programs](distribution.md)             | [🟡 minor questions](distribution.md#open-questions)              | Components, placement, the `Remote` effect, wire contracts and version skew                              |
| [Determinism and reproducibility](determinism.md)                  | 🟢 complete                                                       | R4: bit-identical results, simulation testing, record and replay                                         |
| [Program lifecycle](lifecycle.md)                                  | 🟢 complete                                                       | Start-up, shutdown and signals, with no life before `main`                                               |
| [Observability and debuggability](observability.md)                | 🟢 complete                                                       | Logging, tracing, metrics and debugging, through effects and handlers                                    |
| **Library and ecosystem**                                          |                                                                   |                                                                                                          |
| [Standard library and mods (R2)](stdlib.md)                        | [🟡 minor questions](stdlib.md#open-questions)                    | A small core, tiers of standard mods, their catalogue and shared interfaces                              |
| [Packages and supply-chain security](packages-and-supply-chain.md) | [🟡 minor questions](packages-and-supply-chain.md#open-questions) | Mods from plain git, capabilities, the lockfile and audits                                               |
| [Interoperability with C and Rust](interop.md)                     | 🟢 complete                                                       | The C ABI and Rust, the only two foreign worlds                                                          |
| [Data interchange and persistence](data.md)                        | 🟢 complete                                                       | Types as the schema, serde-style derives, formats as mods, data contracts                                |
| [UI, mobile and the browser](ui.md)                                | 🟢 complete                                                       | A shared Moddil core under each platform's own UI toolkit                                                |
| **Tools and workflow**                                             |                                                                   |                                                                                                          |
| [The toolchain](toolchain.md)                                      | 🟢 complete                                                       | One `moddil` command: build, run, test, fmt, lint, the language server                                   |
| [Docs next to the code](docs.md)                                   | 🟢 complete                                                       | Documentation written beside the code and checked with it                                                |
| [Testing](testing.md)                                              | 🟢 complete                                                       | Tests, examples, property tests, fuzzing, simulation and benchmarks under `moddil test`                  |
| [Build times](build-times.md)                                      | 🟢 complete                                                       | Language rules that keep builds fast, cached builds and live update                                      |
| [Targets, cross-compilation and static builds](targets.md)         | 🟢 complete                                                       | Every toolchain a cross-compiler; tier-1 targets and static builds                                       |
| [The freestanding profile](freestanding.md)                        | 🟢 complete                                                       | Kernels, bootloaders and firmware: code with no operating system underneath                              |
| [LLMs as first-class programmers](agent-interface.md)              | 🟢 complete                                                       | The agent interface: views over explicit code, and structured answers from the tools                     |
| [Diffs, code review and version control](semantic-vcs.md)          | 🟢 complete                                                       | Semantic diffs that show effects, error paths and capability changes                                     |
| [Language evolution](evolution.md)                                 | 🟢 complete                                                       | Editions and migration, without freezing or breaking the ecosystem                                       |
| [Adoption](adoption.md)                                            | 🟢 complete                                                       | Positioning, first audiences, and adopting Moddil inside existing codebases                              |
| [Governance](governance.md)                                        | [🟡 minor questions](governance.md#open-questions)                | Staged decision making, from founder-led to a steering council                                           |
| **The project**                                                    |                                                                   |                                                                                                          |
| [Compiler and bootstrap](compiler.md)                              | [🟡 minor questions](compiler.md#open-questions)                  | R1: how the compiler is built, structured and bootstrapped, and its backends                             |
| [MIR: the mid-level IR](mir.md)                                    | [🟡 minor questions](mir.md#open-questions)                       | The pipeline, MIR's form, and how each feature lowers                                                    |
| [The website and services: moddil.com](web.md)                     | [🟡 minor questions](web.md#open-questions)                       | What moddil.com serves, and what it deliberately does not                                                |
| [Roadmap](roadmap.md)                                              | reference                                                         | One numbered list of the work on the horizon                                                             |
| [Prior art](prior-art.md)                                          | reference                                                         | The prior-art matrix and the reference list                                                              |

## Working on these specs

For people and LLM agents editing the specs:

- **Each area's document is authoritative** for its design. It holds the specification, open
  questions, alternatives considered and prior art in full; this index only points to it.
- **Respect what is settled.** A document's specification, and the firm requirements **R1–R4**,
  are settled: don't reopen them unless asked. Only its **Open questions** are still open. Write
  the specification as it stands, in the present tense, without marking rules as decided or
  dating them: git keeps the history.
- **What is built is the reference's to state.** Once a rule is implemented, its exact wording
  lives in [`reference/`](../reference/README.md), with paragraph IDs the conformance tests cite.
  A spec links to those rules rather than restating them.
- **The [reference examples](examples/README.md) are the yardstick:** a feature that none of them
  needs is a candidate for removal.
- **The roadmap is a list, not a history.** Remove what is built and add what is left for later,
  as [How work is built](roadmap.md#how-work-is-built) says.
- **Link by heading name, not by number.** Sections are not numbered, so they can be reordered
  and rewritten freely. Cross-reference with a heading link:
  `[Live update (debug builds)](build-times.md#live-update-debug-builds)` in another document, or
  `[Index](#index)` within the same one. Anchors follow GitHub's slug rules (lower-case,
  punctuation removed, spaces become hyphens). Stable identifiers that are not positions (R1–R4,
  D1–D22 in `error-handling.md`, reference paragraph IDs) stay as they are.
- **Run the link checker after every edit:**

  ```text
  python tools/check_spec_links.py            # check only; exit code 1 on any problem
  python tools/check_spec_links.py --align    # also re-align the index table
  python tools/ci.py links                    # the same check, as CI runs it
  ```

  On Windows, run the checker as `python -X utf8 …`. It checks that every relative link (file and
  heading anchor) in `specs/` resolves, and that every document is listed in the
  [index](#index). Renaming a heading breaks the links to it; the checker lists them.
- **Statuses live only in the index table** above; documents carry no status line of their own.
  **Open questions live only in their area's document**, under an *Open questions* section,
  which a document has only while some are open; its status in the index links there.
- **A new document needs an index row**, with a status from the legend (linked to its *Open
  questions* while it has some) and a line on what it covers.
- **House style:** a document opens with a summary (often a table of its rules, one line each),
  then the specification, then a fit check against the reference examples where one helps; it
  closes with *Open questions* (while any are open), *Alternatives considered* and *Prior art*,
  in that order. Code blocks are illustration only and follow [`syntax.md`](syntax.md)
  (Rust-based syntax). Lines wrap at 100 columns, outside tables. Spelling is British.
