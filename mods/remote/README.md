# remote

## What it is for

Calls between components: the `Remote` effect a component's client calls through, and its handlers
`Local`, `Http` and `Simulated`.

## What it does not do

- It does not make the clients: the compiler does, from a component's operations
  (`reference/2027/distribution.md`).
- What crosses is written and read by `mods/serde`, as JSON.

## Where to start reading

- `src/lib.moddil`: `Remote` and its errors, the reply, then the three handlers.

## What must stay true

- A call gives the same result or error under every handler: where a component runs is the handler's
  choice, not its caller's.
- An operation's own error crosses as its type, apart from a failure of the call.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^remote::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
- Its tests simulate a network, so they run under the deterministic runtime only.
