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
