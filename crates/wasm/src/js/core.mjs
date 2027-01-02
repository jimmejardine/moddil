// moddil-wasm's core: what runs a Moddil program's module, in Node or in a browser. The test
// host (`host.cjs`) and the glue `moddil build --wasm` writes both use it.
//
// - Three modules: the program's, the runtime's (`moddil-rt` built for wasm32, sharing the
//   program's memory), and the shim (sharing the program's table, so the runtime calls the
//   program's task code and drop glue wasm to wasm).
// - Tasks (`tasks.mjs`): JSPI, which the engine must have: Node 26, or a current browser.
//
// A part of the host is a module here (`os.mjs`, `fs.mjs`, `gpu.mjs`, `crypto.mjs`), which gives
// its part of the import object. They are joined into one, `core.mjs`, for a program's package
// and for the test host (`js.rs`).

import { jspi, suspending } from './engine.mjs';
import { taskImports, call } from './tasks.mjs';
import { standardOutput, nodeStdin } from './stdio.mjs';
import { osEvent, sent, osImports } from './os.mjs';
import { fsImports } from './fs.mjs';
import { gpuImports } from './gpu.mjs';
import { cryptoImports } from './crypto.mjs';

/**
 * Instantiates a program.
 *
 * - `runtime`, `shim`, `program`: the modules' bytes (or compiled modules).
 * - `layout`: where the program's scratch, data and site tables are (`pages`, `table`, `out`,
 *   `err`, `record`, `words`, `dataFrom`, `dataTo`, `siteCount`, `sites`, `strings`), and
 *   whether it uses tasks (`tasks`).
 * - `observe(site, addr)`: a test's `// =>` observation, while the value is there to read.
 * - `log(level, text)`: an event of the ambient log.
 * - `promisingAlways`: run every entry as a promising call (its stacks can grow further than a
 *   plain call's), not only those of a module with tasks.
 * - `opfs`: an origin-private file system to use in place of Node's `fs` or the browser's own:
 *   `{ root, sync }`, `root()` giving its root directory's handle, and `sync` whether files are
 *   written through synchronous access handles (a dedicated worker's).
 * - `terminal`: whether Node's standard input and output are the program's own (`os.term.1`,
 *   `os.stdio.3`).
 * - `stdout(text)`, `stderr(text)`: where what the program writes to standard output and
 *   standard error goes, in place of Node's own and a page's console (`os.stdio.1`).
 *   Standard output's is given what is held, at each line if `lines` (or, with no `stdout`
 *   given, if it is a terminal or a console), a block at a time otherwise.
 * - `stdin`: what gives the program's standard input, in place of Node's (`os.stdio.3`):
 *   `read()`, called when the program waits for input and has taken what it was given,
 *   resolves with the next bytes (a `Uint8Array`, not empty), or `null` at the end; and
 *   `close()` says the program has given standard input up, so a read not yet resolved is
 *   wanted no more. With none, and outside Node, a program has no standard input.
 * - `signals`: called when the program first watches for signals (`os.1`).
 */
export async function instantiate({ runtime, shim, program, layout, observe, log, promisingAlways, opfs, terminal, stdout, stderr, lines, stdin, signals }) {
  if (!jspi) throw new Error('Moddil as WASM needs JSPI, which this engine lacks (Node has it from 26)');
  const memory = new WebAssembly.Memory({ initial: layout.pages });
  const table = new WebAssembly.Table({ element: 'anyfunc', initial: layout.table });
  const node = typeof process !== 'undefined' && !!process.versions?.node;
  // What the host's parts share: the program's memory and how to read it, Node's modules (none
  // in a browser), the OS's and the tasks' state, and the runtime's and the program's exports,
  // once they are instantiated.
  const ctx = {
    layout,
    memory,
    ...reader(memory),
    node,
    net: node ? await import('node:net') : null,
    fs: node ? await import('node:fs') : null,
    // Whether standard input and output are the program's own (`os.term.1`): not under the
    // test host, whose pipes they are.
    terminal: node && !!terminal,
    stdin: stdin ? () => stdin : node && terminal ? nodeStdin : null,
    signals,
    out: null,
    promising: !!(layout.tasks || promisingAlways),
    os: { args: [], handles: [], closing: [], events: [], last: [], signals: false, wake: null, stdin: null, unread: null },
    tasks: { all: new Map(), current: 0, aborted: false, crashed: null, pool: [], start: null },
    rt: null,
    prog: null,
  };
  // Whether Node's standard output is a terminal: asked without making `process.stdout`.
  const console_ = node && !stdout ? (await import('node:tty')).isatty(1) : !node;
  ctx.out = standardOutput(ctx, stdout, stderr, lines ?? (stdout ? false : console_));
  const host = {
    ...reportImports(ctx, observe, log),
    ...taskImports(ctx),
    ...osImports(ctx),
    ...fsImports(ctx, opfs),
    ...gpuImports(ctx),
    ...cryptoImports(ctx),
  };
  const exportsOf = (i) => (i.instance ?? i).exports;
  const shimI = await WebAssembly.instantiate(shim, { env: { table } });
  const rtI = await WebAssembly.instantiate(runtime, { env: { memory }, shim: exportsOf(shimI), host });
  ctx.rt = exportsOf(rtI);
  ctx.tasks.start = WebAssembly.promising(ctx.rt.moddil_wasm_task);
  const progI = await WebAssembly.instantiate(program, { env: { memory, table }, rt: ctx.rt, host });
  ctx.prog = exportsOf(progI);
  return entries(ctx);
}

/** How the program's memory is read: `bytes(at, n)`, a copy, and `text(at, n)`. */
function reader(memory) {
  const bytes = (at, n) => {
    const size = memory.buffer.byteLength;
    const from = Math.min(at, size);
    const to = Math.min(at + n, size);
    const b = new Uint8Array(n);
    b.set(new Uint8Array(memory.buffer, from, to - from));
    return b;
  };
  const text = (at, n) => new TextDecoder().decode(bytes(at, n));
  return { bytes, text };
}

/** What runs the instantiated program's entries: what `instantiate` gives. */
function entries(ctx) {
  const { layout: L, memory, rt, prog, os } = ctx;
  // The stacks and the data, as each run finds them.
  const sp = prog.sp.value;
  const limit = prog.sp_limit.value;
  const rsp = rt.__stack_pointer.value;
  const data = ctx.bytes(L.dataFrom, L.dataTo - L.dataFrom);
  // The seed the next runs' tasks take their turns by: 0, first in, first out.
  let order = 0n;
  // A run starts afresh: the stacks, the data, the runtime's state.
  const begin = () => {
    prog.sp.value = sp;
    prog.sp_limit.value = limit;
    rt.__stack_pointer.value = rsp;
    new Uint8Array(memory.buffer).set(data, L.dataFrom);
    rt.moddil_wasm_begin();
    if (order !== 0n) rt.moddil_wasm_seed(order);
    if (L.siteCount) rt.moddil_wasm_sites(L.siteCount, L.sites, L.strings);
  };
  const suffix = (k) => (k === 0 ? '' : '_' + k);

  return {
    memory,
    bytes: ctx.bytes,
    /** Runs entry `k` afresh (the stacks, the data, a new run): its status. */
    run: async (k) => {
      begin();
      try {
        return await call(ctx, prog['moddil_entry' + suffix(k)], [L.out, L.err]);
      } finally {
        ctx.out.flush();
      }
    },
    /**
     * Runs entry `k`, `main`, with the OS (`os.1`): `args` are the program's arguments; its
     * status.
     */
    runMain: async (k, args) => {
      begin();
      os.args = args;
      os.stdin = null;
      rt.moddil_wasm_os();
      // A promising call, so the runtime can wait for the OS (`moddil_host_os_poll`).
      let s;
      try {
        s = await call(ctx, prog['moddil_entry' + suffix(k)], [L.out, L.err], true);
      } finally {
        // What the run wrote to standard output is written, however it ended (`os.stdio.1`).
        ctx.out.flush();
      }
      for (const h of os.handles) {
        if (h.kind === 'conn') h.socket.destroy();
        else if (h.kind === 'listener') h.server.close();
        else if (h.kind === 'stdin') h.source.close();
      }
      // What the connections the program closed still hold goes to the OS before the run is
      // over: its host may end the process then, and their bytes with it.
      await sent(os.closing);
      return s;
    },
    /** A signal for the run of `main`: 1 an interrupt, 2 a request to end (`os.1`). */
    signal: (n) => {
      if (os.signals) osEvent(os, 3, n, 0);
      return os.signals;
    },
    /** Drops entry `k`'s result: its status. */
    drop: (k) => call(ctx, prog['moddil_drop_result' + suffix(k)], [L.out]),
    /** How many allocations are not freed. */
    live: () => Number(rt.moddil_wasm_live()),
    /** Sets the run's hash seed (`coll.hash.2`), given as decimal text. */
    hashSeed: (s) => rt.moddil_wasm_hash_seed(BigInt(s)),
    /** Adds a number to what the test run says of its properties, given as decimal text. */
    testSetting: (n) => rt.moddil_wasm_test_setting(BigInt(n)),
    /** Sets the seed the next runs' tasks take their turns by, given as decimal text. */
    seed: (s) => {
      order = BigInt(s);
    },
    /** Lets go of the suppressed errors the record gave, once shown (`moddil_wasm_release`). */
    release: () => rt.moddil_wasm_release(),
    /** What the run recorded, as words (`moddil_wasm_record`). */
    record: () => {
      const n = rt.moddil_wasm_record(L.record, L.words);
      return Array.from(new Uint32Array(memory.buffer, L.record, n));
    },
    /** The exit code for `main`'s result (`main.exit.1`), for a built program. */
    exitCode: () => prog.moddil_exit_code(L.out),
    /**
     * The run's trap, as its class, with the reason it was written with if it was with one
     * (`unreachable: never here`), where it is reported (`file:line:column`) and, for a
     * deadlock, what each task waits for, a line each.
     */
    trapText: () => {
      const n = rt.moddil_wasm_trap_text(L.record, L.words * 4);
      const [cls = '', at = '', waits = '', ...reason] = ctx.text(L.record, n).split('\0');
      const lines = waits.split('\n').filter((w) => w !== '');
      return { class: cls + reason.join('\0'), at, waits: lines };
    },
  };
}

const LEVELS = ['debug', 'info', 'warn', 'error'];

function reportImports(ctx, observe, log) {
  // An observation may wait for its host (a run of `main`'s, `host.cjs`): a promise then.
  const seen = (site, addr) => observe(site, Number(addr));
  return {
    moddil_rt_observe: suspending(seen),
    moddil_rt_log: (level, p, n) => {
      // After what standard output holds (`os.stdio.2`).
      ctx.out.flush();
      log(LEVELS[level], ctx.text(Number(p), Number(n)));
    },
  };
}
