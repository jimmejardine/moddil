# FM synthesizer, scalar and SIMD

A two-operator FM synthesizer with a Schroeder reverb at 48 kHz, written twice: a voice at a
time in plain `f32`s, and `N` voices at a time in the lanes of a `Simd<f32, N>`
([`reference/2027/simd.md`](../../reference/2027/simd.md)). Both do the same float operations in
the same order, so a speedup is the vectors' alone. It benchmarks the two, then renders a short
demo and writes it as a WAV file through [`moddil/fs`](../../mods/fs/src/lib.moddil).

## Run it

```
moddil run examples/fmsynth -- --out demo.wav          # the table on stderr, the demo WAV
moddil run --wasm examples/fmsynth -- --out demo.wav   # the same, in WASM: the same WAV, byte for byte
moddil run examples/fmsynth -- --buffers 100           # fewer buffers timed (750 by default)
moddil test examples/fmsynth                           # the sine's accuracy, the reverb's bits
```

| Option | Default | What it does |
|---|---|---|
| `--out PATH` | `fmsynth-demo.wav` | Where the demo is written; `main` reaches the file system only through `FsRoot` narrowed to that file's directory |
| `--buffers N` | 750 | How many 128-sample buffers' worth each row times (twice as many at 64 samples), after 50 untimed |

On standard output it prints a row for each buffer size and voice count, then the demo's length,
peak and how many samples were clamped, and last the sum of the demo's 16-bit samples, which is
the same on every target (43254). What goes wrong (an option that is not one, a file that
cannot be written) is said on standard error.

**Listening.** The demo is 7.5 seconds of 16-bit mono at 48 kHz: four chords of eight voices, a
second and a half apart, each held 1.2 seconds, half warm (ratio 1) and half bell-like (ratio
3.5, an octave up), then the reverb's tail. Open the WAV in any player.

## What it measures

Each row runs both engines over the same buffers, voices first and then the reverb, and reports:

- **avg** and **p99**: the time per buffer, voices and reverb together.
- **CPU**: that time as a share of the buffer's own length at 48 kHz (64 samples last 1.33 ms,
  128 last 2.67 ms), so 5% means a core could run twenty such synthesizers.
- **speedup**: the scalar average over the SIMD one.
- **max error**: the largest difference between the two engines' output samples.

On a typical x86-64 machine (SSE, 128-bit vectors: four `f32` lanes, so `Simd<f32, 8>` is two
vectors), with 750 buffers. Timings vary a little from run to run:

| Voices | Lanes | 64 samples: scalar → SIMD | 128 samples: scalar → SIMD | Max error |
|---|---|---|---|---|
| 4 | `Simd<f32, 4>` | 3.8% → 2.1% CPU, 1.8× | 4.1% → 2.1%, 1.9× | 1.2e-7 |
| 8 | `Simd<f32, 8>` | 6.2% → 2.1%, 2.8× | 6.0% → 1.9%, 3.0× | 1.2e-7 |
| 16 | `Simd<f32, 8>` | 12.5% → 3.5%, 3.5× | 9.8% → 2.9%, 3.3× | 1.2e-7 |
| 32 | `Simd<f32, 8>` | 21.3% → 5.2%, 4.0× | 17.7% → 4.4%, 4.0× | 1.8e-7 |

In WASM (Node) the speedup is 1.2× at 4 voices to 3.3× at 32.

## The code

| File | Contents |
|---|---|
| [`src/osc.moddil`](src/osc.moddil) | The phase, wrapped into [0, 1) turns with `floor`, and a sine of it from `*`, `+` and `abs` (a parabola refined once, within 0.001 of the true sine): scalar and lanes |
| [`src/voices.moddil`](src/voices.moddil) | The voices as a structure of arrays. Each is a modulator phase-modulating a carrier under an envelope (5 ms attack, 300 ms decay to half, 400 ms release). `render` runs a voice at a time; `render_lanes` runs `N` at a time |
| [`src/reverb.moddil`](src/reverb.moddil) | Four feedback combs in parallel (Freeverb's delays at 48 kHz, feedback 0.84), then two allpasses. `process` runs a sample at a time; `process_lanes` four samples at a time |
| [`src/wav.moddil`](src/wav.moddil) | 16-bit mono PCM through a buffered `moddil/fs` `Writer`: the header, then each sample clamped to [-1, 1] and rounded |
| [`src/main.moddil`](src/main.moddil) | The benchmark (64- and 128-sample buffers, 4, 8, 16 and 32 voices) and the demo |

## SIMD layout

- **Voices in lanes.** Each voice parameter (both phases, how far each moves per sample, the
  modulation index, the note's times) is a `Vec<f32>`, a voice per element.
  - The SIMD engine loads `N` voices' state into vectors and runs a whole buffer on them. The
    compiler keeps those vectors in registers.
  - It adds each sample's `N` outputs into a buffer of vectors. Each sample's vector is summed
    across its lanes once, at the end, not once per group of voices.
- **The envelope at control rate.** It is computed at each buffer's start and end, and moves in
  a straight line between. So the inner loop has no branches and needs no masks.
- **The reverb's lanes are time.** It runs on one signal, the mix, so a vector holds four
  consecutive samples.
  - Every delay is longer than four samples, so a vector of four reads only samples written
    before it. The vector reverb gives the scalar one's bits exactly.
  - A read or write that wraps round a delay line's end is done lane by lane.
- **Same operations, same order.** Each scalar expression has its lane version written with the
  same operations in the same order, including the order in which the four combs are added. A
  `Simd` operation is each lane's scalar one (`simd.ops.1`), and nothing is fused into a
  multiply-add. So only the mix's order can differ.

## Caveats

- **Max error.** The scalar mix adds the voices one after another. The SIMD mix adds them lane by
  lane, then across the lanes in the fixed tree order (`simd.reduce.1`). So the two differ by
  about an ulp (around 1e-7); the oscillators and the reverb give the same bits. Each engine's
  output, and the WAV, are the same on every target.
- **4 voices gain least.** One vector does all the voices' work there. So the per-sample lane sum
  and the reverb, which is the same in every row, are a larger share of the time.
- **The clock** is the wall clock (`os.clock.1`), which the system can set back. A p99 can
  include a preemption by the OS.
- **Short runs.** The 50 untimed buffers let caches settle. In WASM, V8 compiles each `N` on
  first use and optimises it later, so in a short run (CI's `--buffers 40`) the first rows can
  read slower than they are. The default 750 gives steady figures.
- **Clicks and feedback.** Every note has its attack and release ramps, so it starts and ends
  without a click. Every comb feeds back less than 1, so the tail dies away: the demo peaks at
  0.83 with no sample clamped, and is silent (RMS 0.00002) by its end.
- **The vector width.** Cranelift's x86-64 backend has 128-bit vectors only. AVX2 and AVX-512
  are for the LLVM release backend (roadmap P43, P62).

CI's examples step runs it natively and in WASM, with `--buffers 40`. It checks that the two WAVs
are the same bytes, and that the sample sum is 43254.
