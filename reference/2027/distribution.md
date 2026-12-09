# Distributed programs

A program may be split into **components**, each with a **placement**: where it runs, which
decides the effects its code may use ([`specs/distribution.md`](../../specs/distribution.md)).

**dist.component.1** A module whose file begins with `#![component(placement)]` is a
**component**, and the modules inside it are part of it. The placements are `client` (a browser
or app on a user's machine), `server` (answers requests), `worker` (does work it is given),
`edge` (a service at the network's edge) and `peer` (a node of a network of equals). A
`component` names one placement, written once (E0706).

**dist.placement.1** `#[placement(p, …)]` on a trait or a struct says which placements' code may
use it as an effect; without it, every placement's may. A function of a component that needs an
effect its placement is not among, itself or through the functions it calls, is an error (E0707).
`moddil/fs`'s `Fs` is `#[placement(server, worker, edge, peer)]`: a `client` reads no files.

**dist.remote.1** A mod whose components are called remotely depends on `moddil/remote` (as
`remote`) and `moddil/serde` (as `serde`). For each component other than a `client`, its
**operations** are its `pub fn`s with a body: their parameters, result and errors must be
`Serialize` and `Deserialize`. The component has a `pub struct Client` and a
`pub fn client() -> Client`, and `Client` has a method for each operation, with the operation's
parameters after `&self`. The method sends its arguments, as JSON, through the
`remote::Remote` effect's `call(component, operation, arguments, deadline)`, the component named by its
module's path in its mod. It needs `Remote` and `suspend`, and fails with `remote::RemoteError`
(`Timeout`, `Unavailable(why)`, `Incompatible(why)` or `Cancelled`) as well as with the
operation's own errors, which come back as the operation failed with them. The mod's root module
has a `pub(mod) fn serve(remote, component, operation, arguments) -> String`, which runs an
operation for its JSON arguments and gives the reply; an unknown component or operation, or
arguments that do not decode, fail with `Incompatible`. `remote::Local::new(f)` is a `Remote` that
answers every call with `f`, as `|r, c, o, a| serve(r, c, o, a)?` does in one process: the values
are still encoded and decoded.

**dist.remote.2** An operation may call other components' operations, through their clients, as
any component's code does: `serve` installs `remote`, the handler that called it, while the
operation runs, so its calls go where its own call came from. Each handler gives itself:
`Local` and `Simulated` the components of the process, `remote::link` itself, with its policies
(**dist.retry.2**); and `remote::serve_http`, which answers calls over HTTP, gives the `Remote`
installed where it is called, the process's link.

**dist.client.1** A component's code calls another component's operations through its client,
`mod::api::client().op(…)`, never directly (E0708); a module inside a component is part of it,
and calls its functions directly.

**dist.contract.1** A component's **contract** is its schema: each operation's parameters (name
and type), result and errors, and the fields or variants of each of the mod's types they name, in
turn. `moddil contracts dir` records each component's in `contracts/<component>.json` beside the
mod's manifest (`shop.api.json` for `shop::api`), and a mod's recorded contracts are kept with its
source. A component whose code breaks its recorded contract is an error (E0709), until it is
recorded again: an operation removed; a parameter added, or of another type; a result of another
type; an error added; a field removed or of another type, or added, but as **dist.contract.2**
allows; a variant removed or added; or a struct become an enum, or an enum a struct. Adding an
operation, removing a parameter or an error, and a component with no recorded contract, are not
errors.

**dist.contract.2** A contract evolves by its fields. A field may be added if it is an `Option`, or
marked `#[default]` (its type then implements `Default`): `moddil/serde` decodes a value sent
without it as `None` or as the type's default, so a peer still sending the old type is understood.
A field marked `#[deprecated]` is still sent and decoded as any other, and the contract records
the mark (`"deprecated": true`), as it records `#[default]`'s (`"default": true`); once recorded,
the field may be removed. `#[default]` and `#[deprecated]` are the attributes a struct's field
takes.

**dist.topology.1** A mod's `topology.toml` names its **topologies**: each a table
`[topology.<name>]` with a `mode`, `single-process`, `processes` or `sim`, and, for
`processes`, each component's address, `<component> = { address = "host:port" }` (`shop.api`
for `shop::api`), or, for `sim`, a `seed = "n"` (0 if none). `moddil run --topology <name>` runs
the program as the topology says: `single-process` as it is; `sim` with the arguments
`--moddil-sim <seed>`; `processes` starts it once for each component, with the arguments
`--moddil-serve <component>` and `--moddil-peers <component>=<address>,…`, waits until each
listens on its address, then starts it once more with `--moddil-peers`, and stops the
components when that run ends. A program reads its role from its arguments:
`remote::serving(args)` is the port of the component it is to serve, if it is to serve one, which
`remote::serve_http(listener, serve)` serves, each operation at `POST /<component>/<operation>`
with the arguments and the reply as the bodies; and `remote::link(args, net, serve)` is the
`Remote` handler for the rest: `remote::Simulated` with the seed (`dist.sim.1`), `remote::Http`
over `net` to the peers, or, with neither, `remote::Local`. Over HTTP, an answer `400` is `Incompatible`, and no answer or another is
`Unavailable`.

**dist.sim.1** `remote::Simulated::new(seed, serve)` is a `Remote` that runs every component in
this process as if across a network. Each message, the request and the reply, takes from `least`
to `most` milliseconds (1 and 10 until `latency(least, most)`), and `lose(n)` loses `n` messages
in 1000: a lost request or reply is a `Timeout` after a second, the operation having run if it was
the reply. `crash(c)` makes calls to component `c` `Unavailable` until `restart(c)`, and
`partition(c)` makes them `Timeout` until `heal(c)`. The times and losses are drawn from `seed`
and time is the runtime's, so the same seed gives the same run.

**dist.deadline.1** `client().within(d)` is a client whose calls have the deadline `d`: a call
gets its answer within `d`, or fails with `Timeout`, and the operation is cancelled once `d` has
passed. `remote::Local` runs the operation in the caller's task, so cancelling the caller cancels
it. Over HTTP the deadline goes with the request (`?deadline=<ms>`), the caller waits no longer,
and the server runs the operation in a scope that is cancelled when the deadline passes
([task.cancel.1](concurrency.md)); a caller cancelled before its deadline closes its
connection, and the server, watching the connection while the operation runs, cancels it then
too (`net::http::serve_watched`). `remote::Simulated` counts the messages' times against it.

**dist.retry.1** An operation marked `#[idempotent]` may be retried. `client().retries(n)` is a
client whose calls to such an operation are tried up to `n` more times while they fail with
`Timeout` or `Unavailable`, waiting `remote::backoff(i)` before try `i + 1` (50 milliseconds,
doubled for each try after the first, up to five seconds). A call to any other operation is tried
once. There is no fire-and-forget: every call waits for its answer.

**dist.retry.2** A topology gives each component's calls a default deadline and retries:
`<component> = { deadline = "500ms", retries = "3" }` in its table of `topology.toml`
(**dist.topology.1**; a deadline is `"<n>ms"` or `"<n>s"`, and an address is needed only for
`processes`). `moddil run --topology` passes them to every process it starts
(`--moddil-policy api=500:3`), `remote::link` reads them, and its handler gives them through
`Remote::policy(component)`, a `remote::Policy`, which a handler of its own may give too (none,
by default). A client that sets no deadline (`within`) or retries (`retries`) of its own calls
with the policy's; one that does keeps its own.

**dist.trust.1** `remote::Untrusted<T>` is a value from a component its receiver does not trust,
a `client` or a `peer`: an operation takes one where what arrives must be checked before it is
used. It crosses as its value does (`Untrusted::new(v)` to send one), and its value is reached
only by validating it: `refine::<R>()` makes it an `R` through `R`'s refinement, and
`check(valid, reason)` gives it if `valid` holds; either fails with `remote::Rejected`, which
crosses back to the caller as the operation's error. An `Untrusted<T>` decodes as its value does,
for any `Deserialize` `T`. What a `client` or `peer` component sends is checked before it is used:
its call through another component's client to an operation that takes an argument other than
as an `Untrusted<T>` or as a refined type, which decoding checks, is an error (E0711).

**dist.trust.2** A `Secret<T>` ([Secrets](secrets.md)) is never sent to a `client`: between
components other than `client`s it crosses as its value does (a `Secret<T>` decodes for any `Deserialize` `T`). A `client` component's call
through another component's client to an operation whose result or errors carry a `Secret`,
itself or in a field, at any depth, is an error (E0710).
