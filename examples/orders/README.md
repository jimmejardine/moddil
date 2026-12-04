# Orders, a distributed program

A client places orders, an API checks them, and a worker prices them: three **components** of one
program ([`reference/2027/distribution.md`](../../reference/2027/distribution.md)). How they run is
the topology's, not the code's: every component in one process, in a simulated network, or in a
process each, calling one another over HTTP. The receipts are the same under every one.

| Component | Placement | Does |
|---|---|---|
| [`web`](src/web.moddil) | `client` | Places an order through the API's client and writes its receipt line |
| [`api`](src/api.moddil) | `server` | Takes the item as `Untrusted` and refines it, and has the worker price it (`dist.remote.2`) |
| [`worker`](src/worker.moddil) | `worker` | Prices an item; its operation is `#[idempotent]`, so the API's calls to it are retried |

## Run it

```
moddil run --topology dev examples/orders     # every component in this process
moddil run --topology sim examples/orders     # the same, across a simulated network (seed 7)
moddil run --topology local examples/orders   # a process each for the api and the worker
moddil test examples/orders                   # the receipts, in process and simulated
```

On standard error it writes a receipt line for each order (two priced, two refused: an empty
item name and one too long); on standard output, what the priced ones come to in cents, 3336.

## What it shows

- **Components and their clients** (`dist.remote.1`): `web` calls `mod::api::client().quote(…)`,
  and `api` calls `mod::worker::client().price(…)`, a call from one operation to another
  component (`dist.remote.2`), through whichever handler the topology installs.
- **Trust** (`dist.trust.1`): `web` is a `client`, so what it sends is `Untrusted` or refined.
  The item arrives as `Untrusted<String>` and is made an `Item` by its refinement, or refused;
  the quantity is a `Quantity`, a refined `int`, which decoding checks.
- **Errors that cross** (`dist.remote.1`): `Rejected` and the API's own `Busy` come back to the
  client typed. In the tests, the simulated worker crashing makes the API `Busy`.
- **A contract that evolves** (`dist.contract.2`): `Quote`'s `remark` is an `Option`, so a peer
  that sends a quote without it is still understood.
- **Topologies** ([`topology.toml`](topology.toml), `dist.topology.1`, `dist.retry.2`): the
  API's calls get a five-second deadline and two retries from the topology, under every mode.

CI runs its tests on every runner (`crates/moddil/tests/projects.rs`) and the program under each
topology in the examples step (`python tools/ci.py examples`), checking the receipts are the same.
