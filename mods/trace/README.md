# trace

## What it is for

What keeps and sends the prelude's spans and metrics: `Collector`, `ToLog`, `Registry`, and `otlp`,
OpenTelemetry's protocol.

## What it does not do

- Spans, `Tracer` and `Meter` are the prelude's: this mod only handles them.

## Where to start reading

- `src/lib.moddil`: `Collector` and `ToLog`.
- `src/metrics.moddil`: `Registry`.
- `src/otlp.moddil`: `Exporter`, and the scrape a server answers.

## What must stay true

- A handler keeps what it is told and changes nothing of the program's: code runs the same with
  none.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^trace::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
