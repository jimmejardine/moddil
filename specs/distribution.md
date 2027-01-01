# Distributed and Multi-tier Programs

## Summary

| Rule | One line |
|---|---|
| **The language owns meaning across boundaries** | Components, placement, the `Remote` effect, wire contracts, version skew, trust and secrets are compiler-checked. |
| **Existing tools own where and how it runs** | Docker/OCI, Kubernetes, Nomad, Consul, Vault and Terraform do packaging, scheduling, networking, secrets and provisioning. Moddil feeds them; it never replaces them. |
| **Remote is never invisible** | A remote call is a `Remote` effect with typed failures, deadlines and cancellation. |
| **Contracts are generated and skew-checked** | Wire formats come from the types; a change that would break the deployed version fails to compile. |
| **One program, many topologies** | A topology file maps components to deployment units and platforms: one process in development, containers in production. |
| **One binary per deployment unit** | Each deployment unit is its own static binary and OCI image, built without a Dockerfile. |
| **Bind infrastructure, never provision it** | Components declare typed requirements (a Postgres, a queue); the topology binds them to infrastructure that already exists. |
| **Staged** | v0: the language layer. v1: images, Compose, Kubernetes, skew checks. Later: the rest. |

## Is it worth it? Lessons first

Two histories argue for caution:
- **Multitier languages** (Links, Ur/Web, Hop.js, Eliom, ScalaLoci) were technically impressive and
  stayed niche.
- **Google's Service Weaver**, the closest match to "one program, deployed as many services", was
  put into maintenance mode about two years after launch.

They struggled for the same four reasons:
1. **All-or-nothing adoption.** The whole system had to move in, but real organisations are polyglot
   and have existing services.
2. **They fought the ops team.** Deployment, scaling, networking and secrets belong to platform
   teams and their tools.
3. **Hidden networks.** Several made remote calls look local: the trap described by Waldo et al.
   (*A Note on Distributed Computing*, 1994).
4. **Proprietary edges.** Custom protocols meant other systems couldn't talk to them.

**The design rule that follows:** *the language owns the program's meaning across boundaries;
existing tools own where and how it runs.* Every feature below is judged by which side of that line
it falls on. Adoption must be incremental: a Moddil service is an ordinary service to everyone else.

## Three layers

| Layer | Scope | Moddil's part |
|---|---|---|
| **A. Language** | Components and placement; the `Remote` effect; generated contracts and skew checks; trust, secrets and capabilities; structured concurrency across machines; whole-system simulation | **Built in.** Only a compiler can do it, and most of it reuses the rest of the language. |
| **B. Artefacts and adapters** | Static binaries, WASM and OCI images; a topology file; adapter mods emitting Compose, Kubernetes, Nomad, systemd and WASI-platform formats; discovery, secret and policy integration | **Built thinly**, as ordinary mods (R2). |
| **C. Infrastructure** | Orchestration, scheduling, autoscaling, service mesh, load balancing, provisioning, secret storage, rollout strategy | **None.** Kubernetes, Nomad, Consul, Vault, Terraform and Argo own these (non-goals, [Non-goals](requirements.md#non-goals)). |

## Layer A: components and placement

```rust
// src/api.moddil
#![component(server)]
pub fn checkout(cart: Untrusted<Cart>) -> Order with Db, Payments, suspend, fail(CheckoutError) { … }

// src/worker.moddil
#![component(worker)]
pub fn send_receipt(order: OrderId) with Email { … }

// src/web.moddil
#![component(client)]
… mod::api::client().checkout(cart) …   // with Remote, suspend, fail(RemoteError | CheckoutError)
```

- The three modules above are separate files, shown together ([`modules.md`: Mods and
  modules](modules.md#mods-and-modules)). A file is a module, so the attribute is an inner one, at
  the top of the file.
- A **component** is a unit of code with a **placement**: `client`, `server`, `worker`, `edge`,
  or `peer`.
- `peer` covers **symmetric** topologies, where every node is both client and server (Hashiverse).
- The compiler checks what may live where: `client` code cannot use `Db`; server-only types cannot
  be sent to the client; secrets cannot cross to `client` ([Trust, secrets and
  capabilities](#trust-secrets-and-capabilities)).
- Placement is one ladder at every scale: thread, core, device ([`accelerators.md`: Devices and
  addressing](accelerators.md#devices-and-addressing)), machine, tier ([cross-cutting theme
  4](vision.md#cross-cutting-themes)).

## The `Remote` effect

- Calling another component is a **`Remote` effect**. It never looks like a local call.
- It has **typed failures** under R3: `Timeout`, `Unavailable`, `Incompatible` (version),
  `Cancelled`, plus the callee's own errors.
- **Errors that cross a tier must be `Serialize`**, checked by the compiler, so the callee's own
  errors arrive as typed values ([`error-handling.md`](error-handling.md)).
- **Deadlines and cancellation propagate** across calls, because a remote call is part of the
  caller's structured-concurrency scope ([`concurrency.md`](concurrency.md)). A request that fans
  out to workers is one scope spanning machines.
- **Retry and idempotency are declared**, not improvised: an operation is marked idempotent (or
  given an idempotency key), and the retry policy is part of the call site or the topology.
- There is **no fire-and-forget** (error-handling D4): a message either belongs to a scope, or is a
  durable workflow step ([Durable workflows](#durable-workflows)).
- **Unreliable channels are type parameters**: `Channel<T, Reliable>` or
  `Channel<T, Datagram>`, with `Ordered` or `Unordered` as a second parameter. On a datagram
  channel, `send` may lose a message and `recv` may see messages out of order, so messages must be
  idempotent or carry sequence numbers, which a derive checks. Game snapshots over WebTransport
  datagrams use `Channel<Snapshot, Datagram, Unordered>`. The simulator's faults apply per kind.

## Wire contracts and version skew

- Contracts are **generated from the types** at each boundary. There is no hand-written OpenAPI or
  protobuf between Moddil components.
- **Schema evolution rules** are explicit: added fields need defaults or `Option`; removed fields go
  through deprecation; renames are refactor intents ([Diffs, code review and version
  control](semantic-vcs.md)), not breaking changes.
- **Skew checking against what is deployed.** The contract of each deployed version is recorded in
  `contracts.lock` in the repository ([`data.md`: One contract system, in space and
  time](data.md#one-contract-system-in-space-and-time)). The compiler compares a change with every
  version still in service (including months-old mobile clients) and rejects changes that would
  break a rolling deploy. The semantic diff shows contract changes.
- **Components deploy independently.** A component is built and deployed on its own,
  checked against the recorded contracts rather than other components' source; a whole-system
  build is needed only for whole-system simulation.
- **Rollout safety stops at compatibility**: Moddil proves that a new version can coexist
  with every recorded version and emits that proof as rollout metadata. Canary analysis, traffic
  shifting and rollback stay with the platform ([Layer C: what Moddil never
  does](#layer-c-what-moddil-never-does)).
- **At the edges**, for non-Moddil peers, the compiler generates standard descriptions
  (OpenAPI, protobuf/gRPC, AsyncAPI), and can consume them to produce typed clients. Other teams see
  an ordinary service.

## Trust, secrets and capabilities

- Data arriving from `client` or `peer` is **`Untrusted<T>`** until validated, typically into a
  validated newtype ([`correctness.md`: Validated newtypes (lightweight
  refinements)](correctness.md#validated-newtypes-lightweight-refinements)).
- **`Secret<T>`** can never flow to `client`, nor into logs or traces
  ([`observability.md`: Secrets never reach
  observability](observability.md#secrets-never-reach-observability)).
- **`Personal<T>`** (personal data) never reaches logs or traces, and may be stored or sent only to
  placements declared for it. The labels and the threat model are in
  [`security.md`: Information-flow labels](security.md#information-flow-labels).
- **Capabilities per component** give least privilege: the compiler knows that `Worker` never uses
  `Db`. That **capability graph** is exported to Layer B, which turns it into network and secret
  policies ([Adapter mods](#adapter-mods)).

## Whole-system runs and simulation

- `moddil run --topology dev` runs **every component in one process**, with real or simulated
  networking. No containers are needed to try the whole system.
- The **simulation runtime** ([`determinism.md`](determinism.md)) runs every tier in one process
  with simulated latency, partitions, crashes and clock skew, replayable from a seed.
- `--topology compose` runs the same components as real containers when that matters.

## Choreographies (after v1)

Choreographies are a library, after v1. `moddil/choreo` projects a multi-party protocol written once
(the game's match lifecycle, two-phase commit) into per-component functions and typed channels at
compile time ([`comptime.md`](comptime.md)), in the style of Choral and HasChor. Ordinary request
and response stays a `Remote` call.

## Durable workflows

- Long-running, crash-surviving processes (order fulfilment, sign-up flows) use a **workflow
  effect**.
- Workflow code may use only replayable effects, which the compiler checks
  ([`determinism.md`: Record and replay](determinism.md#record-and-replay)).
- Handlers can target **Temporal** or **Restate**, or a built-in handler based on record and replay.
  Moddil does not need to build its own workflow engine.

## Layer B: artefacts

- **One static binary per deployment unit.** Shared code is compiled once and cached by the build
  ([`build-times.md`](build-times.md)), so many binaries do not mean many full builds.
- `client` components compile to WASM for the browser; edge and serverless components can compile to
  **WASI components** (R1).
- **OCI images are built directly** from the binaries, as Go's `ko`, Java's Jib and Nix do: no
  Dockerfile, reproducible, minimal (distroless) images that Docker, Podman or containerd run and
  any registry stores.
- Each artefact comes with an SBOM and build provenance ([Package management and supply-chain
  security](packages-and-supply-chain.md)).

## The topology file

The topology maps **logical components → deployment units → a platform**, per environment.

```toml
# topology (illustrative)
[topology.dev]
mode = "single-process"

[topology.prod]
platform = "kubernetes"                    # adapter mod: moddil/deploy-k8s

[deploy.api]
components = ["Api", "Catalog"]
replicas   = 6                             # hint, passed through to the platform

[deploy.worker]
components = ["Worker"]
replicas   = 2

[requires.db]
kind = "postgres"
bind = "terraform:output.db_url"           # bind to existing infrastructure (see below)
```

- Replica counts and resources are **hints passed through** to the platform; Moddil doesn't
  schedule.
- The same file selects runtime and observability handlers ([`observability.md`: Observability
  effects](observability.md#observability-effects)) and binds device roles ([`accelerators.md`:
  Devices and addressing](accelerators.md#devices-and-addressing)).

## Adapter mods

Adapters are ordinary mods (R2) that translate the topology and artefacts into existing platforms'
formats. The community can add more (ECS, Fly, Cloud Run, …).

| Concern | Adapters |
|---|---|
| Local containers | Docker Compose |
| Orchestration | Kubernetes (plain manifests, Helm or Kustomize output), Nomad job specs, systemd units, WASI platforms |
| Service discovery | Handlers for the `Remote` effect: Consul, Kubernetes DNS, static configuration |
| Secrets | Secret-provider handlers: Vault, Kubernetes secrets, cloud KMS. Secrets never appear in manifests. |
| Policy | Generated from the capability graph ([Trust, secrets and capabilities](#trust-secrets-and-capabilities)): Kubernetes NetworkPolicy, Consul intentions, Vault policies |
| Observability | OTLP export ([`observability.md`](observability.md)) |

Generating policies from the capability graph is the main piece of leverage no other toolchain has:
least privilege follows from the code instead of being written by hand.

## Infrastructure: bind, never provision

- Components declare **typed requirements**: a Postgres database with schema S, a queue of messages
  of type M, an object bucket.
- The topology **binds** each requirement to infrastructure that already exists: Terraform/OpenTofu
  outputs, Kubernetes secrets, Consul KV, environment variables.
- Where possible, bindings are checked when the program starts or deploys (for example, the
  database's schema version against the one the code expects).
- **Terraform, OpenTofu and Pulumi remain the provisioning tools.** Moddil never calls cloud APIs to
  create resources.

## Layer C: what Moddil never does

Orchestration, scheduling, autoscaling, service mesh, load balancing, provisioning, secret storage
and rollout strategy (canaries, blue-green). Moddil supplies what these tools lack (compatibility
guarantees, generated policies and typed requirements) and leaves the rest to them.

## v0: the decisions

v0 is Layer A, run in one process, in simulation and as separate processes over HTTP. These are
its concrete choices.

| Question | v0's answer | Why |
|---|---|---|
| What a component is | A **module**: `#![component(server)]` at the top of its file | One program, many topologies; deploying a component on its own is v1's concern |
| How a call becomes remote | A **generated client** per component, `api::client().checkout(cart)`, calling through the `Remote` effect | In one process, over the network and in simulation, the same code runs under a different handler |
| Wire format | **JSON with a recorded schema**, through `moddil/serde` | Readable, and already derived; a binary format can come once there is a need for one |
| Transport | **HTTP** over `moddil/net`, beside in-process and simulated | Components run as separate processes from the start; one binary per component is v1 |
| Placement checks | **Effects per placement**, errors | The effect checker already knows each function's effects |
| Topology | A **minimal file**: components to processes and addresses | `--topology dev`, `sim` or a named one; platforms are v1 |
| Driver | A **small example** of its own: a client, an API and a worker | v0 is not held up by the web store's `sql` and HTTP work (P46) |

**Components.** `#![component(placement)]` at the top of a module's file makes it a component;
its `pub` functions are its operations. Each placement forbids some effects, and a component whose
code uses one is a compile error:
- `client`: no database, no `Secret`, no OS file system;
- `server` and `worker`: no browser-only effects;
- `peer`: both sets of rules, as it is both.

**The client.** For a component `api`, the compiler generates `api::Client` and `api::client()`:
a method for each operation, taking its arguments and failing with `RemoteError` as well as the
operation's own errors, and `api`'s side, which runs an operation for its encoded arguments. The
mod's root module gets `serve(component, operation, arguments)`, which a handler calls.
Arguments, results and errors are `Serialize + Deserialize` (checked).
- From another component, `api::client().checkout(cart)` is a call through the `Remote` effect,
  so the caller lists `Remote` and the errors. Calling `api::checkout` directly is an error.
- Inside the component it is an ordinary call.
- The client is a value, not a trait, so the call says it crosses components.

**`Remote` handlers**, chosen by the topology:
- **In-process:** `remote::Local`, around the generated `serve`. It still encodes and decodes each
  value, so a contract bug shows up without a network.
- **HTTP:** a route per operation, the arguments and the result as JSON bodies.
- **Simulation:** `remote::Simulated`, every component in one process with seeded latency, loss,
  partitions and crashes, in virtual time, so a seed replays a run.

**Failures, deadlines and retries.**
- `RemoteError` is `Timeout`, `Unavailable`, `Incompatible` or `Cancelled`.
- A call's deadline goes with the request, and cancelling the caller's scope cancels the callee's:
  `api::client().within(d)`.
- An operation marked `#[idempotent]` may be retried, by a policy written at the call
  (`api::client().retries(3)`) or in the topology. There is no fire-and-forget.

**Contracts.**
- Each component's schema (its operations, and their types' fields and defaults) is generated into
  `contracts/<component>.json`, which is kept in the repository.
- The build compares the code with the recorded schema. An incompatible change is an error until
  the file is updated deliberately, with `moddil contracts`.
- An added field needs a default or an `Option`; a removed one goes through deprecation.
- Checking against what is deployed, and `contracts.lock`, are v1.

**Trust.**
- What arrives from a `client` or `peer` is `Untrusted<T>`, until a refinement or `Deserialize`
  validates it.
- A `Secret<T>` never crosses to a `client`, and has no `Display` or `Debug` output.

**Topology.** `topology.toml` names topologies, each with a mode and, for `processes`, each
component's process and address:

```toml
[topology.dev]
mode = "single-process"

[topology.local]
mode = "processes"
api    = { address = "127.0.0.1:8080" }
worker = { address = "127.0.0.1:8081" }
```

`moddil run --topology <name>` runs it; `sim` runs every component under the simulation handler.
For `processes` it starts the program once per component and once more for the rest, telling each
its role and the addresses in its arguments; the program's `main` hands them to
`remote::serving` and `remote::link`, so it decides how each component's own handlers (its `Db`)
are made.

## Staging

What ships in v0, v1 and later:

| Stage | Delivers |
|---|---|
| **v0** | Layer A: components and placement, the `Remote` effect over in-process, HTTP and simulated handlers, generated contracts checked against the recorded ones, deadlines and retries, `Untrusted` and `Secret`, a minimal topology file (built) |
| **v1** | One binary per component, OCI images, Compose and Kubernetes adapters, skew checking against deployed contracts, the topology's keys for platforms, replicas and bound requirements |
| **Later** | Nomad and WASI-platform adapters, generated policies, Temporal/Restate workflow handlers, choreographies |

## Fit check against the reference examples

| Example | Uses |
|---|---|
| [Multiplayer game](examples/multiplayer-game.md) | `client`, hub and chat components; reliable and unreliable channels distinguished in types; whole match simulated in one process |
| [HFT](examples/hft-platform.md) | Collector, store, research and execution as separate deployment units and binaries; latency-critical paths with no mesh in the way; one strategy mod placed in both research and execution |
| [Web store](examples/web-store.md) | Client, API and database; skew checks against months-old mobile clients; Postgres provisioned by Terraform and bound as a requirement; payment keys as `Secret<T>` |
| [Hashiverse](examples/hashiverse.md) | `peer` placement; wire compatibility with existing Rust servers via consumed contracts; a single static binary for volunteers |

## Background

The problem and the state of the art that led to this design. (Why earlier
attempts stayed niche is in [Is it worth it? Lessons first](#is-it-worth-it-lessons-first).)

**Problem.** Almost no real system is one process. A single feature, such as "user uploads a photo",
touches a browser client, an API server, a message queue, a worker, object storage and a database.
Today that means:
- **N codebases in M languages** (TypeScript client, Go/Java/Python server, consumers, SQL, plus
  Terraform/Helm/YAML), each with its own build and deploy.
- **Hand-maintained contracts** between them (OpenAPI, protobuf, JSON shapes) that drift silently.
- **Mixed versions in production**: during a rolling deploy, old and new code talk to each other,
  and nothing checks that they are compatible.
- **Partial failure** (timeouts, retries, duplicates, ordering) handled ad hoc in every service.
- **Implicit trust boundaries**: client code runs on hostile machines, but nothing in the code says
  so.

**State of the art.**
- **Multitier ("tierless") languages**: Links, Hop.js, Ur/Web, Eliom/Ocsigen, ScalaLoci. One program
  with client and server parts; the compiler splits it and generates the communication.
- **Choreographic programming**: Choral, HasChor, Pirouette. A multi-party protocol is written
  *once* from a global viewpoint and projected into the code for each participant. Deadlock freedom
  and protocol conformance hold by construction.
- **Erlang/OTP and Akka**: distribution as a native concept, with location-aware process identifiers
  and supervision across nodes.
- **Microsoft Orleans**: virtual actors that the runtime places and moves for you.
- **Service Weaver** (Google): write a *modular monolith*, then decide at deploy time which
  components run in which processes. The same code runs as one binary locally or as many services in
  production.
- **Unison Cloud**: code is shipped to remote nodes by hash; there is no deployment step in the
  usual sense.
- **Winglang**: separates *preflight* code (defines infrastructure) from *inflight* code (runs on
  it), in one language.
- **Ballerina**: a language whose types and syntax are built around network services and data.
- **Durable execution**: Temporal, Restate, Azure Durable Functions. Workflows survive crashes and
  restarts.
- **Web frameworks** moving the same way: React Server Components and server actions, Electric
  Clojure, tRPC (types shared end to end).
- **Research**: Berkeley's Hydro/Bloom (dataflow languages for distributed systems).
- **Infrastructure as code**: Pulumi (real languages), Terraform (declarative).

**What still hurts.**
- **Transparent RPC is a trap.** Making a remote call look like a local one hides latency, partial
  failure and concurrency. This is the central lesson of Waldo et al., *A Note on Distributed
  Computing* (1994), and of Deutsch's "fallacies of distributed computing". Many multitier systems
  repeated the mistake.
- Frameworks that blur client and server make it easy to **leak secrets or trust client input** by
  moving one line of code.
- **Schema evolution** across independently deployed versions is still manual discipline.
- Infrastructure definitions live apart from the code that depends on them, and drift.
- Running and testing the *whole system* locally is slow and flaky.

## Alternatives considered

- **Remote calls that look local (transparent RPC).** Not taken: it hides latency, partial failure
  and concurrency (Waldo et al., 1994), and several multitier languages failed on it.
- **Owning deployment, scheduling, networking and secrets.** Not taken: those belong to platform
  teams and their tools, and multitier systems that fought the ops team stayed niche.
- **All-or-nothing adoption.** Not taken: real organisations are polyglot, so a Moddil service is an
  ordinary service to everyone else, with standard contracts at the edges.
- **Provisioning infrastructure from Moddil.** Not taken: Terraform, OpenTofu and Pulumi remain the
  provisioning tools; Moddil binds to what exists.
- **A workflow engine of Moddil's own.** Not taken: handlers target Temporal, Restate or a built-in
  handler based on record and replay.

## Prior art

Links; Ur/Web; Hop.js; Eliom; ScalaLoci; Choral and HasChor; Erlang/OTP; Orleans; Service Weaver;
Unison Cloud; Winglang; Ballerina; Temporal; Restate; Hydro. Go `ko`, Jib, Nix `dockerTools`, OCI;
Docker Compose, Kubernetes, Nomad, Consul, Vault, Terraform/OpenTofu, Pulumi, Argo. gRPC deadlines.
Waldo, Wyant, Wollrath, Kendall, *A Note on Distributed Computing* (1994); Deutsch, "Fallacies of
distributed computing".
