# FM synthesizer, scalar and SIMD

A two-operator FM synthesizer with a Schroeder reverb at 48 kHz, written twice: a voice at a
time in plain `f32`s, and `N` voices at a time in the lanes of a `Simd<f32, N>`
([`reference/2027/simd.md`](../../reference/2027/simd.md)). Both do the same float operations in
the same order, so the speedup is the vectors' alone. It benchmarks the two, then renders a short
demo and writes it as a WAV file.

| File | Contents |
|---|---|
| [`src/osc.moddil`](src/osc.moddil) | The phase, wrapped into [0, 1) turns with `floor`, and a sine of it from `*`, `+` and `abs` (a parabola refined once, within 0.001): scalar and lanes |
| [`src/voices.moddil`](src/voices.moddil) | The voices as a structure of arrays; each a modulator phase-modulating a carrier under an envelope; `render` (a voice at a time) and `render_lanes` (`N` at a time) |
| [`src/reverb.moddil`](src/reverb.moddil) | Four combs in parallel, then two allpasses; `process` (a sample at a time) and `process_lanes` (four samples at a time) |
| [`src/wav.moddil`](src/wav.moddil) | 16-bit mono PCM, through `moddil/fs` |
| [`src/main.moddil`](src/main.moddil) | The benchmark (64- and 128-sample buffers, 4 to 32 voices: average and p99 time per buffer, the share of a core at 48 kHz, and the largest difference from the scalar output) and the demo |

```
moddil run examples/fmsynth -- --out demo.wav       # the table on stderr; the WAV's sample sum
moddil run --wasm examples/fmsynth -- --out demo.wav  # the same WAV, byte for byte
moddil run examples/fmsynth -- --buffers 50         # fewer buffers timed (750 by default)
moddil test examples/fmsynth
```

## SIMD layout

- **Voices in lanes.** Each parameter is a `Vec<f32>`, a voice per element. The SIMD engine
  loads `N` voices' phases and increments into vectors, runs a whole buffer on them in
  registers, and adds each sample's `N` outputs into a buffer of vectors. Each sample's vector
  is summed across its lanes once, at the end, not once per group of voices.
- **The envelope at control rate.** It is computed at each buffer's start and end, and moves in
  a straight line between, so the inner loop has no branches and needs no masks.
- **The reverb's lanes are time.** It runs on one signal, so a vector holds four consecutive
  samples. Every delay is longer than four samples, so a vector reads only samples written
  before it, and the reverb gives the scalar one's bits exactly. A read that wraps round a
  delay line's end is taken lane by lane.

## What to expect, and caveats

On x86-64 the vectors are 128 bits (SSE): four `f32` lanes, so `Simd<f32, 8>` is two. Natively
the SIMD engine is about 1.8× faster at 4 voices and 3 to 4× from 8 voices up; in WASM (Node),
1.2 to 3.3×. The 4-voice case gains least: its lane sum is a larger share of the work, and the
reverb, the same in every row, a larger share still.

- **Max error.** The scalar mix adds the voices one after another; the SIMD mix adds them lane
  by lane and then across the lanes in `simd.reduce.1`'s tree. So the outputs differ by about an
  ulp (around 1e-7); the oscillators and the reverb give the same bits. Both mixes, and the WAV,
  are the same on every target.
- **The clock** is the wall clock (`os.clock.1`), which the system can set back: a p99 can
  include a preemption, and the first buffers warm the caches.
- **The demo** has four chords of eight voices with a 5 ms attack and a 400 ms release, so notes
  start and stop without clicks. Every comb feeds back less than 1 (0.84), so the tail dies
  away; `main` prints the peak and how many samples were clamped (none).
