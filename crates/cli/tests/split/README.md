The program `cli/network.rs`'s `a_topology_runs_components_in_processes` runs (`dist.topology.1`): a
component, `api`, and a `main` that serves it when told to and calls it otherwise. The test copies
these files beside a manifest and a `topology.toml` it writes.
