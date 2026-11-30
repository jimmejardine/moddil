# Examples

The **reference examples as real programs**: the yardstick every language decision is measured
against ([`specs/examples/README.md`](../specs/examples/README.md)).

**Status:** five are built, and CI runs each on every change: the Mandelbulb, the FM
synthesizer, and the three interop examples (zlib, cabi, python). The others are empty until
their items in the roadmap ([`specs/roadmap.md`: On the horizon](../specs/roadmap.md#on-the-horizon)).
Their design documents are in [`specs/examples/`](../specs/examples/README.md).

## Built

| Directory | Example | Shows | Built in |
|---|---|---|---|
| [`mandelbulb/`](mandelbulb/README.md) | Showcase: fly through the Mandelbulb, ray-marched on WebGPU, with a CPU preview | GPU kernels from ordinary Moddil, the browser, the same pure code on the CPU and the GPU | M2 |
| [`fmsynth/`](fmsynth/README.md) | A two-operator FM synthesizer with a Schroeder reverb at 48 kHz, a voice at a time against `N` at a time, benchmarked; a demo written as a WAV file | `Simd` (1.8× at 4 voices to 4× at 32, natively), the same bits on every target, `moddil/fs` | P62 |
| [`zlib/`](zlib/README.md) | C from Moddil: zlib 1.3.1 (vendored) behind a typed API, through `extern "C"`; its strings, its CRC table, and `inflateBack` calling Moddil back | Calling C | M3a, M3c |
| [`cabi/`](cabi/README.md) | Moddil from C: `#[export]` functions, `#[repr(C)]` structs by pointer and by value, the generated header; C called with the same structs, and calling back | Exporting to C | M3a, M3c |
| [`python/`](python/README.md) | A Python module in Moddil: `#[export(python)]` functions and a class, built as a wheel | Exporting to Python | M3b |

```
moddil run examples/mandelbulb                       # the CPU preview: how many pixels show the surface
moddil run examples/fmsynth -- --out demo.wav        # the benchmark table, and the demo WAV
moddil test examples/fmsynth                         # any example's own tests
```

How CI checks them:
- **Their tests** (`moddil test`) run on every runner: native, native in parallel, the MIR
  interpreter and WASM (`crates/moddil/tests/projects.rs`).
- **The examples step** (`python tools/ci.py examples`) runs the Mandelbulb's preview, which
  lights the same 386 pixels everywhere, and the FM synthesizer natively and in WASM, whose demo
  WAVs must be the same bytes with the expected sample sum.
- **The interop examples** are built and called from their other side: cabi's library from C
  (`crates/moddil/tests/ffi.rs`), python's wheel from Python (`crates/moddil/tests/python.rs`);
  the Mandelbulb's kernel runs in a browser (`crates/moddil/tests/web.rs`).

## To come

| Directory | Example | Roadmap item |
|---|---|---|
| `hashiverse/` | Hashiverse client: CLI/native first, then the browser | P42, P48 |
| `web-store/` | Web store API with `sql`, HTTP and deterministic simulation | P46 |
| `game/` | Multiplayer game: browser client, server, WebGPU | P48 |
| `hft/` | HFT platform: same code in simulation and live | Later |
| `fumoca/` | Showcase: the fumoca Monte Carlo spreadsheet, a Svelte 5 UI over a Moddil core | P49 |
| `talk/` | Showcase: text to speech for Python; the CPU pool first, then WebGPU | P45 |

- Each is a real mod (or a few), **built and tested in CI on every change**, so a language change
  that breaks an example is caught at once.
- Hashiverse, a real product, may move to its own repository once it ships.
