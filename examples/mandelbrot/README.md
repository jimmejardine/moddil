# Mandelbrot, N pixels at a time

The Mandelbrot set drawn twice: a pixel at a time, and `N` pixels at a time in the lanes of a
`Simd<f32, N>` ([`reference/2027/simd.md`](../../reference/2027/simd.md)). Each lane does the
same float operations in the same order as the scalar loop, so both count the same iterations, bit
for bit, on every target: natively, in WASM, and in both interpreters.

| File | Contents |
|---|---|
| [`src/lib.moddil`](src/lib.moddil) | `orbit` (one point) and `orbit_lanes` (`N` points, with a `Mask<N>` of those still inside), the totals over a view, a row drawn in characters, and the tests that the two agree |
| [`src/main.moddil`](src/main.moddil) | Draws the set on standard error, times a 512 × 256 render a pixel at a time against `N` of 4, 8, 16 and 32, and returns the render's iteration count |

```
moddil run examples/mandelbrot            # the picture and the timings on stderr; 11805486
moddil run --wasm examples/mandelbrot     # the same count
moddil test examples/mandelbrot
```

On x86-64 the lanes run as 128-bit vectors (SSE): four `f32` lanes to an instruction, so
`Simd<f32, 8>` is two of them. Natively the `Simd` loops take about 0.55 to 0.7 of the scalar
loop's time, and in WASM (Node) about 0.7 to 0.85. What is left of their cost is the `Mask`: it
is kept as one byte a lane, so each iteration narrows a comparison to bytes and widens them again
for `blend`. Wider lanes are not always faster, since a group of lanes iterates until its slowest
point leaves.
