// The GPU and the window a run of `main` has in a browser (`gpu.1`): WebGPU, a canvas the
// image is shown on, and the page's keyboard and mouse. Without WebGPU a dispatch says it
// could not (so `gpu::launch` and `gpu::present` run the kernel on the CPU simulator, and
// `gpu::show` draws its image on a 2D canvas); outside a page, a frame asks the program to
// stop. A page's `?size=WxH` fixes the window's size, and `?frames=N` stops the program after
// N frames (as the browser test does).
//
// With WebGPU, an image is drawn into a pixel buffer and shown by a full-screen pass that reads
// it, so a frame costs no copy back to the CPU; it is read back only when the program asks.
// Pipelines, buffers and bind groups are made once and kept (buffers grow as images do). A
// corner of the page shows the frame rate, the image's size and the GPU's time per frame.
//
// A kernel launch does not wait for the GPU (`gpu.launch.1`): it is started, with a set of
// buffers of its own (kept, and used again by a later launch once it is given up), and its
// completion is an event of the OS's, which the scheduler's poll brings to the task waiting.
//
// A kernel reads the `Vec`s of its parameters from one buffer (`gpu.memory.2`): a launch's
// start is given their memory, a slice each, beside the parameters' bytes, and copies it, as
// it copies the parameters, one after another to the launch's buffer at `@binding(4)`
// (`packed`). The host reads no address from the parameters and knows no layout of theirs.

import { suspending } from './engine.mjs';
import { osEvent } from './os.mjs';
import { newScreen, canvasOf, fit, nextFrame } from './screen.mjs';

// The pass that shows the pixel buffer: a triangle covering the canvas, each fragment the
// pixel under it (the canvas is the image's size, shown a pixel for each of the screen's).
const BLIT = `
@group(0) @binding(0) var<storage, read> pixels: array<u32>;
@group(0) @binding(1) var<storage, read> size: array<u32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  var p = array(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
  return vec4f(p[i], 0.0, 1.0);
}
@fragment fn fs(@builtin(position) at: vec4f) -> @location(0) vec4f {
  let x = min(u32(at.x), size[0] - 1u);
  let y = min(u32(at.y), size[1] - 1u);
  return unpack4x8unorm(pixels[y * size[0] + x]);
}`;

const STORAGE = () => GPUBufferUsage.STORAGE | GPUBufferUsage.COPY_DST;

// Says why the GPU did not run a kernel, which the CPU simulator then runs: on the console,
// and for a test (and anyone curious) the first reason on the page.
function gpuFailed(what, e) {
  const text = `${what}: ${e?.message ?? e}`;
  console.error(`moddil: ${text}`);
  const data = globalThis.document?.body?.dataset;
  if (data && data.gpuError === undefined) data.gpuError = text;
}

// The GPU's device, asked for once: `null` where there is no WebGPU.
async function deviceOf(screen) {
  if (screen.device !== undefined) return screen.device;
  screen.device = null;
  try {
    const adapter = await navigator.gpu?.requestAdapter();
    if (adapter) {
      const d = await adapter.requestDevice();
      // What the device refuses is not thrown where it is asked for.
      d.addEventListener('uncapturederror', (e) => gpuFailed('the GPU refused a call', e.error));
      d.lost.then((info) => gpuFailed(`the GPU's device was lost (${info.reason})`, info));
      screen.device = d;
      screen.format = navigator.gpu.getPreferredCanvasFormat();
      // For a test (and anyone curious): which adapter, and whether it is software's.
      if (screen.page) {
        const info = adapter.info ?? {};
        const software = info.isFallbackAdapter ?? adapter.isFallbackAdapter ?? false;
        const named = [info.vendor, info.architecture, info.description].filter(Boolean).join(' ');
        document.body.dataset.gpuAdapter = `${software ? 'software' : 'hardware'}: ${named}`;
      }
    }
  } catch (e) {
    gpuFailed('no device of the GPU', e);
    screen.device = null;
  }
  // For a test (and anyone curious): no WebGPU here, so the CPU simulator draws.
  if (!screen.device && screen.page) document.body.dataset.gpu = 'none';
  return screen.device;
}

// Buffer `name` of `set` (buffers and the bind groups naming them: the screen's, or a
// launch's), at least `bytes` long, with `usage`: kept, and made again (bigger) only when it is
// too small; a new one forgets the bind groups that named the old.
function bufferOf(set, d, name, bytes, usage) {
  const size = Math.max(16, Math.ceil(bytes / 16) * 16);
  const b = set.buffers[name];
  if (b && b.size >= size) return b;
  b?.destroy();
  set.groups.clear();
  const made = d.createBuffer({ size, usage });
  set.buffers[name] = made;
  return made;
}

// The bind group of `layout`'s `buffers`, kept in `set` by `key` until a buffer is made again.
// Then those of which only the first `size` bytes are bound (`sized`: a kernel's memory, as
// much as its launch was given, `gpu.memory.2`), in a group of the launch's own.
function groupOf(set, d, key, layout, buffers, sized = []) {
  const entries = () => [
    ...buffers.map((buffer) => ({ buffer })),
    ...sized,
  ].map((resource, binding) => ({ binding, resource }));
  if (sized.length > 0) return d.createBindGroup({ layout, entries: entries() });
  let g = set.groups.get(key);
  if (!g) {
    g = d.createBindGroup({ layout, entries: entries() });
    set.groups.set(key, g);
  }
  return g;
}

// Encodes showing `set`'s pixel buffer (`width` x `height`) on the canvas.
function encodeShow(screen, d, enc, width, height, set) {
  const c = canvasOf(screen);
  if (!screen.context) {
    screen.context = c.getContext('webgpu');
    screen.context.configure({ device: d, format: screen.format, alphaMode: 'opaque' });
  }
  fit(c, width, height);
  if (!screen.blit) {
    const module = d.createShaderModule({ code: BLIT });
    screen.blit = d.createRenderPipeline({
      layout: 'auto',
      vertex: { module, entryPoint: 'vs' },
      fragment: { module, entryPoint: 'fs', targets: [{ format: screen.format }] },
      primitive: { topology: 'triangle-list' },
    });
  }
  const pass = enc.beginRenderPass({
    colorAttachments: [
      {
        view: screen.context.getCurrentTexture().createView(),
        loadOp: 'clear',
        storeOp: 'store',
        clearValue: { r: 0, g: 0, b: 0, a: 1 },
      },
    ],
  });
  pass.setPipeline(screen.blit);
  const { pixels, size } = set.buffers;
  pass.setBindGroup(0, groupOf(set, d, 'blit', screen.blit.getBindGroupLayout(0), [pixels, size]));
  pass.draw(3);
  pass.end();
}

// `set`'s pixel and size buffers for a `width` x `height` image.
function imageBuffers(set, d, width, height) {
  const pixels = bufferOf(set, d, 'pixels', width * height * 4, STORAGE() | GPUBufferUsage.COPY_SRC);
  const size = bufferOf(set, d, 'size', 16, STORAGE());
  d.queue.writeBuffer(size, 0, new Uint32Array([width, height, 0, 0]));
  return { pixels, size };
}

// The compute pipeline of the kernel `source`, made once: none if the browser's compiler
// refuses its WGSL, which it says of a module only when asked. Its errors are logged, and the
// kernel does not run on the GPU: a pipeline of a refused module would run and draw nothing.
function pipelineOf(screen, d, source) {
  let pipeline = screen.pipelines.get(source);
  if (!pipeline) {
    const module = d.createShaderModule({ code: source });
    pipeline = module.getCompilationInfo().then((info) => {
      const errors = info.messages.filter((m) => m.type === 'error');
      for (const m of errors) gpuFailed(`a kernel's WGSL, line ${m.lineNum}`, m);
      if (errors.length > 0) return null;
      return d.createComputePipeline({ layout: 'auto', compute: { module, entryPoint: 'main' } });
    });
    screen.pipelines.set(source, pipeline);
  }
  return pipeline;
}

// The first `bytes` bytes of `buffer`, once the GPU has written them, as words.
async function readWords(buffer, bytes) {
  await buffer.mapAsync(GPUMapMode.READ, 0, bytes);
  const words = new Uint32Array(buffer.getMappedRange(0, bytes).slice(0));
  buffer.unmap();
  return words;
}

// A launch's memories as its kernel reads them: one after another, each from a whole word on,
// after a word each that says the byte it starts at, and one that says where the last ends.
function packed(memories) {
  const starts = [(memories.length + 1) * 4];
  for (const m of memories) starts.push(starts.at(-1) + Math.ceil(m.length / 4) * 4);
  const data = new Uint8Array(starts.at(-1));
  new Uint32Array(data.buffer, 0, starts.length).set(starts);
  memories.forEach((m, i) => data.set(m, starts[i]));
  return data;
}

export function gpuImports(ctx) {
  const { memory, bytes, text } = ctx;
  const screen = newScreen();
  // Runs the kernel `source` over a `width` x `height` image, in `launch`'s own buffers, its
  // parameters `params` and the memory given beside them, `memories`, by buffer (each bound
  // as long as it is, in whole words, so the kernel reads nothing it was not given): a
  // workgroup of `tw` x `th` invocations per tile of that size, the kernel's. `mode` 1 shows
  // the image, 2 reads its pixels back, which the launch keeps for `collect`. 0 if it could
  // not run, 1 if it ran, and `k + 2` if it trapped at its check `k` (`gpu.trap.1`), in the
  // tile the launch then keeps (`gpu.trap.2`): read back with the pixels, or (showing only) at
  // the frames whose GPU time is measured.
  const run = async (launch, source, params, memories, width, height, tw, th, mode) => {
    const d = await deviceOf(screen);
    if (!d) return 0;
    try {
      const pipeline = await pipelineOf(screen, d, source);
      if (!pipeline) return 0;
      const set = screen.free.pop() ?? { buffers: {}, groups: new Map() };
      launch.set = set;
      d.queue.writeBuffer(bufferOf(set, d, 'params', params.length, STORAGE()), 0, params);
      const vecs = [];
      if (memories.length > 0) {
        const data = packed(memories);
        const buffer = bufferOf(set, d, 'memory', data.length, STORAGE());
        d.queue.writeBuffer(buffer, 0, data);
        vecs.push({ buffer, size: data.length });
      }
      const { pixels, size } = imageBuffers(set, d, width, height);
      // The trap words, cleared: a tile each, row by row, the site of a check that failed in
      // the tile's instance, plus one (`gpu.trap.2`).
      const tiles = Math.ceil(width / tw) * Math.ceil(height / th);
      const trap = bufferOf(set, d, 'trap', tiles * 4, STORAGE() | GPUBufferUsage.COPY_SRC);
      d.queue.writeBuffer(trap, 0, new Uint32Array(tiles));
      const enc = d.createCommandEncoder();
      const pass = enc.beginComputePass();
      pass.setPipeline(pipeline);
      const layout = pipeline.getBindGroupLayout(0);
      const buffers = [set.buffers.params, pixels, size, trap];
      pass.setBindGroup(0, groupOf(set, d, source, layout, buffers, vecs));
      pass.dispatchWorkgroups(Math.ceil(width / tw), Math.ceil(height / th));
      pass.end();
      if (mode & 1) encodeShow(screen, d, enc, width, height, set);
      const words = width * height;
      let read = null;
      if (mode & 2) {
        read = bufferOf(set, d, 'read', words * 4, GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST);
        enc.copyBufferToBuffer(pixels, 0, read, 0, words * 4);
      }
      const timed = screen.dispatches++ % 30 === 0;
      let trapped = null;
      if (read || timed) {
        trapped = bufferOf(set, d, 'trapped', tiles * 4, GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST);
        enc.copyBufferToBuffer(trap, 0, trapped, 0, tiles * 4);
      }
      const t0 = performance.now();
      d.queue.submit([enc.finish()]);
      screen.size = `${width}x${height}`;
      // The GPU's time, now and then: how long until the queue is done.
      if (timed) {
        await d.queue.onSubmittedWorkDone();
        screen.gpuMs = performance.now() - t0;
      }
      // The first tile that trapped, row by row, and its site (plus one).
      let site = 0;
      if (trapped) {
        const sites = await readWords(trapped, tiles * 4);
        launch.tile = sites.findIndex((w) => w !== 0);
        if (launch.tile >= 0) site = sites[launch.tile];
      }
      if (read) launch.pixels = await readWords(read, words * 4);
      // For a test (and anyone curious): the GPU drew a frame.
      document.body.dataset.gpu = 'used';
      return site === 0 ? 1 : site + 1;
    } catch (e) {
      gpuFailed('the GPU could not run the kernel', e);
      // Its buffers may be left as the failure had them: not for another launch.
      launch.set = null;
      return 0;
    }
  };
  // A launch given up and done: its buffers are free for another.
  const retire = (id, launch) => {
    screen.launches.delete(id);
    if (launch.set) screen.free.push(launch.set);
    launch.set = null;
    launch.pixels = null;
  };
  // Starts the kernel `source` (`gpu.launch.1`) and does not wait for it: the launch's number,
  // whose completion (`run`'s code) is an event of the OS's, or 0 where there is no page.
  const start = (sp, sn, pp, pn, mp, mn, width, height, tw, th, mode) => {
    if (!screen.page || width <= 0 || height <= 0) return 0;
    const source = text(sp >>> 0, sn >>> 0);
    // The parameters as they are now, whatever the program does to them meanwhile, in whole
    // words, as a buffer of the GPU's is.
    const words = (at, n) => {
      const copy = new Uint8Array(Math.ceil(n / 4) * 4);
      copy.set(bytes(at, n));
      return copy;
    };
    const params = words(pp >>> 0, pn >>> 0);
    // And the memory given beside them: `mn` slices at `mp`, each an address and a length.
    const slices = new Uint32Array(memory.buffer, mp >>> 0, 2 * (mn >>> 0));
    const memories = [];
    for (let i = 0; i < slices.length; i += 2) memories.push(words(slices[i], slices[i + 1]));
    const id = screen.nextLaunch++;
    const launch = { set: null, pixels: null, tile: -1, done: false, released: false };
    screen.launches.set(id, launch);
    screen.flying += 1;
    screen.most = Math.max(screen.most, screen.flying);
    run(launch, source, params, memories, width, height, tw, th, mode).then((code) => {
      launch.done = true;
      screen.flying -= 1;
      // For a test (and anyone curious): how many launches were in flight at once, at most.
      document.body.dataset.gpuInFlight = String(screen.most);
      if (launch.released) retire(id, launch);
      osEvent(ctx.os, 5, id, code);
    });
    return id;
  };
  // Copies the pixels launch `id` read back into the `n` words at `out`: how many.
  const collect = (id, out, n) => {
    const got = screen.launches.get(id)?.pixels;
    if (!got) return 0;
    const words = Math.min(n >>> 0, got.length);
    new Uint32Array(memory.buffer, out >>> 0, words).set(got.subarray(0, words));
    return words;
  };
  // Which tile's instance launch `id` trapped in, counted row by row: -1 if none did.
  const trapTile = (id) => screen.launches.get(id)?.tile ?? -1;
  // Launch `id` is given up: its buffers are free once the GPU is done with them.
  const release = (id) => {
    const launch = screen.launches.get(id);
    if (!launch) return;
    launch.released = true;
    if (launch.done) retire(id, launch);
  };
  // Shows `n` pixels at `p`, a `width` x `height` image the CPU drew: through WebGPU's pass
  // where the GPU is in use, else on a 2D canvas.
  const show = (p, n, width, height) => {
    if (!screen.page || width <= 0 || height <= 0) return;
    const pixels = new Uint32Array(memory.buffer, p >>> 0, Math.min(n >>> 0, width * height)).slice();
    const d = screen.device;
    screen.size = `${width}x${height}`;
    if (d) {
      const b = imageBuffers(screen, d, width, height);
      d.queue.writeBuffer(b.pixels, 0, pixels);
      const enc = d.createCommandEncoder();
      encodeShow(screen, d, enc, width, height, screen);
      d.queue.submit([enc.finish()]);
      return;
    }
    const c = canvasOf(screen);
    fit(c, width, height);
    const rgba = new Uint8ClampedArray(pixels.buffer, 0, width * height * 4);
    c.getContext('2d').putImageData(new ImageData(rgba, width, height), 0, 0);
  };
  // Waits for the next animation frame, then writes its 8 words to `out` (`nextFrame`);
  // outside a page, they ask the program to stop.
  const stopped = [0, 0, 0, 0, 0, 0, 0, 1];
  const writeFrame = (out, words) => new BigInt64Array(memory.buffer, out >>> 0, 8).set(words.map(BigInt));
  const frame = async (out) => writeFrame(out, screen.page ? await nextFrame(screen) : stopped);
  return {
    moddil_host_gpu_start: start,
    moddil_host_gpu_collect: collect,
    moddil_host_gpu_trap_tile: trapTile,
    moddil_host_gpu_release: release,
    moddil_host_gpu_show: show,
    moddil_host_gpu_frame: suspending(frame),
  };
}
