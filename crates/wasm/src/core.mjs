// moddil-wasm's core: what runs a Moddil program's module, in Node or in a browser. The test
// host (`host.cjs`) and the glue `moddil build --wasm` writes both use it.
//
// - Three modules: the program's, the runtime's (`moddil-rt` built for wasm32, sharing the
//   program's memory), and the shim (sharing the program's table, so the runtime calls the
//   program's task code and drop glue wasm to wasm).
// - Tasks (with JSPI): an entry, and each task, is a promising call. A task that hands over the
//   turn calls the runtime's import `moddil_host_switch`, which suspends it until its turn comes
//   again. Each task has its own two shadow stacks (the program's and the runtime's), swapped on
//   each switch, taken by growing memory and pooled.

/** Whether this engine has JSPI. */
export const jspi =
  typeof WebAssembly.Suspending === 'function' && typeof WebAssembly.promising === 'function';

const PSTACK = 4 << 20;
const RSTACK = 256 << 10;

/** `f` as an import that may suspend its caller (JSPI); `otherwise`, where there is no JSPI. */
const suspending = (f, otherwise) => (jspi ? new WebAssembly.Suspending(f) : otherwise);

/**
 * Instantiates a program.
 *
 * - `runtime`, `shim`, `program`: the modules' bytes (or compiled modules).
 * - `layout`: where the program's scratch, data and site tables are (`pages`, `table`, `out`,
 *   `err`, `record`, `words`, `dataFrom`, `dataTo`, `siteCount`, `sites`, `strings`), and
 *   whether it uses tasks (`tasks`).
 * - `observe(site, addr)`: a test's `// =>` observation, while the value is there to read.
 * - `log(level, text)`: an event of the ambient log.
 * - `promisingAlways`: run every entry as a promising call where there is JSPI (its stacks can
 *   grow further than a plain call's), not only those of a module with tasks.
 */
export async function instantiate({ runtime, shim, program, layout, observe, log, promisingAlways }) {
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
    promising: jspi && (layout.tasks || promisingAlways),
    os: { args: [], handles: [], events: [], last: [], signals: false, wake: null },
    tasks: { all: new Map(), current: 0, aborted: false, crashed: null, pool: [], start: null },
    rt: null,
    prog: null,
  };
  const host = {
    ...reportImports(ctx, observe, log),
    ...taskImports(ctx),
    ...osImports(ctx),
    ...fsImports(ctx),
    ...gpuImports(ctx),
    ...cryptoImports(ctx),
  };
  const exportsOf = (i) => (i.instance ?? i).exports;
  const shimI = await WebAssembly.instantiate(shim, { env: { table } });
  const rtI = await WebAssembly.instantiate(runtime, { env: { memory }, shim: exportsOf(shimI), host });
  ctx.rt = exportsOf(rtI);
  if (jspi) ctx.tasks.start = WebAssembly.promising(ctx.rt.moddil_wasm_task);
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
  // A run starts afresh: the stacks, the data, the runtime's state.
  const begin = () => {
    prog.sp.value = sp;
    prog.sp_limit.value = limit;
    rt.__stack_pointer.value = rsp;
    new Uint8Array(memory.buffer).set(data, L.dataFrom);
    rt.moddil_wasm_begin();
    if (L.siteCount) rt.moddil_wasm_sites(L.siteCount, L.sites, L.strings);
  };
  const suffix = (k) => (k === 0 ? '' : '_' + k);

  return {
    memory,
    bytes: ctx.bytes,
    /** Runs entry `k` afresh (the stacks, the data, a new run): its status. */
    run: async (k) => {
      begin();
      return call(ctx, prog['moddil_entry' + suffix(k)], [L.out, L.err]);
    },
    /**
     * Runs entry `k`, `main`, with the OS (`os.1`): `args` are the program's arguments; its
     * status.
     */
    runMain: async (k, args) => {
      begin();
      os.args = args;
      rt.moddil_wasm_os();
      // A promising call, so the runtime can wait for the OS (`moddil_host_os_poll`).
      const s = await call(ctx, prog['moddil_entry' + suffix(k)], [L.out, L.err], true);
      for (const h of os.handles) {
        if (h.kind === 'conn') h.socket.destroy();
        else if (h.kind === 'listener') h.server.close();
      }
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
    /** Lets go of the suppressed errors the record gave, once shown (`moddil_wasm_release`). */
    release: () => rt.moddil_wasm_release(),
    /** What the run recorded, as words (`moddil_wasm_record`). */
    record: () => {
      const n = rt.moddil_wasm_record(L.record, L.words);
      return Array.from(new Uint32Array(memory.buffer, L.record, n));
    },
    /** The exit code for `main`'s result (`main.exit.1`), for a built program. */
    exitCode: () => prog.moddil_exit_code(L.out),
    /** The run's trap, as its class and where it is reported (`file:line:column`). */
    trapText: () => {
      const n = rt.moddil_wasm_trap_text(L.record, L.words * 4);
      const s = ctx.text(L.record, n);
      const nl = s.indexOf('\n');
      return nl < 0 ? { class: s, at: '' } : { class: s.slice(0, nl), at: s.slice(nl + 1) };
    },
  };
}

// ---- What the runtime reports: a test's observations, and the log --------------------------

const LEVELS = ['debug', 'info', 'warn', 'error'];

function reportImports(ctx, observe, log) {
  // An observation may wait for its host (a run of `main`'s, `host.cjs`): a promise then.
  const seen = (site, addr) => observe(site, Number(addr));
  return {
    moddil_rt_observe: suspending(seen, seen),
    moddil_rt_log: (level, p, n) => log(LEVELS[level], ctx.text(Number(p), Number(n))),
  };
}

// ---- Tasks ----------------------------------------------------------------------------------
//
// The tasks of the run going on (`ctx.tasks.all`): each one's turn (a resolver, while it waits),
// its stacks' pointers and its program stack's limit (while it waits), and its call (a promise,
// once started). A task's stacks are a region taken by growing memory, and pooled when it ends.

function taskImports(ctx) {
  return {
    moddil_host_switch: suspending(
      (next) => switchTo(ctx, next),
      () => {
        throw new Error('tasks need JSPI');
      },
    ),
    moddil_host_resume: (next) => go(ctx, next),
    moddil_host_abort: () => abortAll(ctx),
  };
}

function abortAll(ctx) {
  ctx.tasks.aborted = true;
  for (const e of ctx.tasks.all.values()) {
    if (e.turn) {
      const r = e.turn;
      e.turn = null;
      queueMicrotask(() => r(1));
    }
  }
}

// A region for a task's two stacks: one a task that ended left, or more memory.
function stackRegion(ctx) {
  const { pool } = ctx.tasks;
  if (pool.length > 0) return pool.pop();
  return ctx.memory.grow((PSTACK + RSTACK) / 65536) * 65536;
}

// Task `t` goes on: resumed if it waits, started if it has not run.
function go(ctx, t) {
  const T = ctx.tasks;
  queueMicrotask(() => {
    const e = T.all.get(t);
    if (e) {
      if (e.turn) {
        const r = e.turn;
        e.turn = null;
        r(T.aborted ? 1 : 0);
      }
      return;
    }
    const base = stackRegion(ctx);
    const task = { turn: null, sp: 0, limit: 0, rsp: 0, call: null };
    T.all.set(t, task);
    T.current = t;
    ctx.prog.sp.value = base + PSTACK;
    ctx.prog.sp_limit.value = base;
    ctx.rt.__stack_pointer.value = base + PSTACK + RSTACK;
    task.call = T.start(t).then(
      () => T.pool.push(base),
      (err) => {
        // The engine stopped the task: the run cannot go on.
        T.crashed = T.crashed || String(err);
        abortAll(ctx);
      },
    );
  });
}

// The running task hands the turn to task `next`, and waits for its own to come again: 1 if
// the run was aborted meanwhile.
async function switchTo(ctx, next) {
  const { tasks: T, prog, rt } = ctx;
  const me = T.current;
  const e = T.all.get(me);
  e.sp = prog.sp.value;
  e.limit = prog.sp_limit.value;
  e.rsp = rt.__stack_pointer.value;
  const turn = new Promise((r) => {
    e.turn = r;
  });
  go(ctx, next);
  const r = await turn;
  T.current = me;
  prog.sp.value = e.sp;
  prog.sp_limit.value = e.limit;
  rt.__stack_pointer.value = e.rsp;
  return T.aborted ? 1 : r;
}

// Calls `f` as a promising call (or a plain one), then waits for every task it left
// suspended to be woken and to end.
async function call(ctx, f, args, alwaysPromising = false) {
  const T = ctx.tasks;
  T.all = new Map([[0, { turn: null, sp: 0, limit: 0, rsp: 0, call: null }]]);
  T.current = 0;
  T.aborted = false;
  T.crashed = null;
  const s =
    ctx.promising || (alwaysPromising && jspi) ? await WebAssembly.promising(f)(...args) : f(...args);
  const left = [...T.all.values()].filter((e) => e.call);
  if (left.some((e) => e.turn)) abortAll(ctx);
  await Promise.all(left.map((e) => e.call));
  if (T.crashed) throw new Error(T.crashed);
  return s;
}

// ---- The OS ---------------------------------------------------------------------------------
//
// The OS a run of `main` has (`core::os`, `os.1`): Node's `net` module, where there is one.
// Handles are numbers; what arrives is queued as events, which the runtime's scheduler polls
// for when no task is ready, suspending (JSPI) until one comes or its next timer is due.

// One more event of kind `kind` for the run of `main`, which is woken if it waits for one.
function osEvent(os, kind, a, b) {
  os.events.push([kind, a, b]);
  if (os.wake) {
    const w = os.wake;
    os.wake = null;
    w();
  }
}

function osImports(ctx) {
  const { os, memory, bytes, text, node, net } = ctx;
  const event = (kind, a, b) => osEvent(os, kind, a, b);
  const addConn = (socket) => {
    const h = { kind: 'conn', socket, buf: [], watched: false, ended: false };
    const id = os.handles.push(h) - 1;
    socket.on('data', (d) => {
      h.buf.push(Buffer.from(d));
      if (h.watched) event(1, id, d.length);
    });
    const end = () => {
      if (h.ended) return;
      h.ended = true;
      if (h.watched) event(2, id, 0);
    };
    socket.on('end', end);
    socket.on('close', end);
    socket.on('error', end);
    return id;
  };
  const argBytes = (i) => new TextEncoder().encode(os.args[i] ?? '');
  const poll = async (ms) => {
    if (os.events.length === 0) {
      await new Promise((r) => {
        os.wake = r;
        if (ms >= 0) setTimeout(r, ms);
      });
      os.wake = null;
    }
    os.last = os.events.splice(0);
    return os.last.length;
  };
  return {
    moddil_host_os_arg_count: () => os.args.length,
    moddil_host_os_arg_len: (i) => argBytes(i).length,
    moddil_host_os_arg_copy: (i, out) => new Uint8Array(memory.buffer).set(argBytes(i), out),
    moddil_host_os_write_stderr: (p, n) => {
      if (node) process.stderr.write(text(p, n));
      else console.error(text(p, n));
    },
    // 52 random bits from the host's CSPRNG (Web Crypto, in browsers and Node alike).
    moddil_host_os_random: () => {
      const w = crypto.getRandomValues(new Uint32Array(2));
      return (w[0] & 0xfffff) * 2 ** 32 + w[1];
    },
    moddil_host_os_now: () => performance.now(),
    // The real time in nanoseconds, to a fraction of a microsecond: `Date.now()` has only
    // milliseconds, too coarse to time a few microseconds' work.
    moddil_host_os_wall_clock: () => Math.round((performance.timeOrigin + performance.now()) * 1e6),
    moddil_host_os_listen: (port) => {
      if (!net) return -1;
      const h = { kind: 'listener', server: null, watched: false, pending: [] };
      const id = os.handles.push(h) - 1;
      h.server = net.createServer((socket) => {
        const c = addConn(socket);
        if (h.watched) event(0, id, c);
        else h.pending.push(c);
      });
      h.server.listen(port, '127.0.0.1');
      return id;
    },
    moddil_host_os_connect: (p, n, port) => {
      if (!net) return -1;
      return addConn(net.connect(port, text(p, n)));
    },
    moddil_host_os_take: (conn, out, n) => {
      const h = os.handles[conn];
      if (!h || h.kind !== 'conn') return 0;
      const mem = new Uint8Array(memory.buffer);
      let k = 0;
      while (k < n && h.buf.length > 0) {
        const b = h.buf[0];
        const m = Math.min(n - k, b.length);
        mem.set(b.subarray(0, m), out + k);
        k += m;
        if (m === b.length) h.buf.shift();
        else h.buf[0] = b.subarray(m);
      }
      return k;
    },
    moddil_host_os_write: (conn, p, n) => {
      const h = os.handles[conn];
      if (!h || h.kind !== 'conn' || h.ended) return 0;
      h.socket.write(Buffer.from(bytes(p, n)));
      return 1;
    },
    moddil_host_os_close: (id) => {
      const h = os.handles[id];
      if (!h) return;
      if (h.kind === 'conn') h.socket.end();
      else if (h.kind === 'listener') h.server.close();
      os.handles[id] = { kind: 'closed' };
    },
    moddil_host_os_watch: (id) => {
      const h = os.handles[id];
      if (!h || h.watched) return;
      h.watched = true;
      if (h.kind === 'listener') {
        for (const c of h.pending) event(0, id, c);
        h.pending = [];
      } else if (h.kind === 'conn') {
        const n = h.buf.reduce((s, b) => s + b.length, 0);
        if (n > 0) event(1, id, n);
        if (h.ended) event(2, id, 0);
      }
    },
    moddil_host_os_watch_signals: () => {
      os.signals = true;
    },
    moddil_host_os_waiting: () =>
      os.signals ||
      os.handles.some((h) => (h.kind === 'listener' && h.watched) || (h.kind === 'conn' && h.watched && !h.ended))
        ? 1
        : 0,
    moddil_host_os_event: (i, out) => {
      const [kind, a, b] = os.last[i];
      const f = new Float64Array(memory.buffer, out, 2);
      f[0] = a;
      f[1] = b;
      return kind;
    },
    moddil_host_os_poll: suspending(poll, () => {
      throw new Error('the OS needs JSPI');
    }),
  };
}

// ---- The file system ------------------------------------------------------------------------
//
// The file system (`os.file.1`): Node's `fs`, synchronous; none in a browser. Each call gives 0
// or more, or an error code (`os.file.2`). A file keeps its position here, as Node has no seek:
// each read and write says where. A path is resolved at a root (`os.file.root.1`): 0, as the OS
// resolves it, or a directory `root` named, beneath which a path is checked before it is used,
// by the real path of what it names (of its directory, where the last part is not followed): one
// that leads out is refused. The check and the use are two steps, so another process changing
// the directory between them is not excluded, as it is natively.
const FS = { NOT_FOUND: -1, DENIED: -2, EXISTS: -3, IS_DIR: -4, NOT_DIR: -5, NO_FS: -6, OTHER: -7, OUTSIDE: -8 };
const fsCode = (e) =>
  typeof e === 'number'
    ? e
    : ({ ENOENT: FS.NOT_FOUND, EACCES: FS.DENIED, EPERM: FS.DENIED, EEXIST: FS.EXISTS, EISDIR: FS.IS_DIR, ENOTDIR: FS.NOT_DIR })[
        e?.code
      ] ?? FS.OTHER;
// A path's parts, as `moddil/fs`'s `parts` makes them.
const fsParts = (path) => {
  const out = /^[\\/]/.test(path) ? ['/'] : [];
  for (const p of path.split(/[\\/]/)) if (p !== '' && p !== '.') out.push(p);
  return out;
};
const isAbsolute = (path) => /^([\\/]|[A-Za-z]:)/.test(path);
// The directory a path is in, and its last part.
const splitLast = (path) => {
  const m = /^(.*)[\\/]([^\\/]*)$/.exec(path.replace(/[\\/]+$/, ''));
  return m ? [m[1] === '' ? '/' : m[1], m[2]] : ['.', path];
};
const NO_TIME = -(2n ** 63n);

function fsImports(ctx) {
  const { fs, memory, bytes, text } = ctx;
  const files = [];
  const roots = [];
  const fsDo = (f) => {
    if (!fs) return FS.NO_FS;
    try {
      return f();
    } catch (e) {
      return fsCode(e);
    }
  };
  const file = (id) => {
    const f = files[id];
    if (f == null) throw FS.OTHER;
    return f;
  };
  const rootAt = (at) => {
    const r = roots[at - 1];
    if (r === undefined) throw at < 0 ? at : FS.OTHER;
    return r;
  };
  // Whether `path`'s parts are within `root`'s, with no `..`.
  const within = (ps, root) => !ps.includes('..') && root.parts.every((p, i) => ps[i] === p);
  // The real path of root `at`'s directory, itself beneath its own root's.
  const realRoot = (at) => {
    const r = rootAt(at);
    const real = fs.realpathSync(locate(r.at, r.path, true));
    if (r.at > 0) beneath(realRoot(r.at), real);
    return real;
  };
  const beneath = (root, real) => {
    const sep = root.includes('\\') ? '\\' : '/';
    if (real !== root && !real.startsWith(root.endsWith(sep) ? root : root + sep)) throw FS.OUTSIDE;
  };
  // `path` at root `at`, checked: what names it for Node. Its last part's link is followed if
  // `follow`.
  const locate = (at, path, follow) => {
    if (at === 0) return path;
    const r = rootAt(at);
    const ps = fsParts(path);
    if (!within(ps, r)) throw FS.OUTSIDE;
    if (ps.length === r.parts.length) return locate(r.at, r.path, follow);
    const root = realRoot(at);
    let real;
    const [dir, last] = splitLast(path);
    if (follow) {
      try {
        real = fs.realpathSync(path);
      } catch (e) {
        if (e?.code !== 'ENOENT') throw e;
      }
    }
    if (real === undefined) {
      const sep = root.includes('\\') ? '\\' : '/';
      real = fs.realpathSync(dir) + sep + last;
    }
    beneath(root, real);
    return path;
  };
  const view = (out) => new DataView(memory.buffer, out >>> 0, 56);
  return {
    moddil_host_fs_root: (at, p, n) =>
      fsDo(() => {
        const path = text(p, n);
        const ps = fsParts(path);
        if (at !== 0) {
          if (!within(ps, rootAt(at))) return FS.OUTSIDE;
        }
        const i = roots.findIndex((r) => r.at === at && r.parts.join('/') === ps.join('/'));
        if (i >= 0) return i + 1;
        return roots.push({ at, path, parts: ps });
      }),
    moddil_host_fs_open: (at, p, n, mode) =>
      fsDo(() => {
        const flags = ['r', 'w', 'a', 'wx'][mode];
        if (flags === undefined) return FS.OTHER;
        const fd = fs.openSync(locate(at, text(p, n), true), flags);
        if (fs.fstatSync(fd).isDirectory()) {
          fs.closeSync(fd);
          return FS.IS_DIR;
        }
        let i = files.indexOf(null);
        if (i < 0) i = files.push(null) - 1;
        files[i] = { fd, pos: 0, append: mode === 2 };
        return i;
      }),
    moddil_host_fs_read: (id, out, n) =>
      fsDo(() => {
        const f = file(id);
        const k = fs.readSync(f.fd, new Uint8Array(memory.buffer, out >>> 0, n >>> 0), 0, n >>> 0, f.pos);
        f.pos += k;
        return k;
      }),
    moddil_host_fs_write: (id, p, n) =>
      fsDo(() => {
        const f = file(id);
        const b = bytes(p >>> 0, n >>> 0);
        let k = 0;
        while (k < b.length) k += fs.writeSync(f.fd, b, k, b.length - k, f.append ? null : f.pos + k);
        f.pos = f.append ? fs.fstatSync(f.fd).size : f.pos + k;
        return 0;
      }),
    moddil_host_fs_close: (id) =>
      fsDo(() => {
        const f = file(id);
        files[id] = null;
        fs.closeSync(f.fd);
        return 0;
      }),
    moddil_host_fs_seek: (id, offset, from) =>
      fsDo(() => {
        const f = file(id);
        const base = [0, f.pos, from === 2 ? fs.fstatSync(f.fd).size : 0][from];
        if (base === undefined || base + offset < 0) return FS.OTHER;
        f.pos = base + offset;
        return f.pos;
      }),
    moddil_host_fs_sync: (id, dataOnly) =>
      fsDo(() => {
        const f = file(id);
        if (dataOnly) fs.fdatasyncSync(f.fd);
        else fs.fsyncSync(f.fd);
        return 0;
      }),
    moddil_host_fs_read_at: (id, offset, out, n) =>
      fsDo(() => {
        if (offset < 0) return FS.OTHER;
        return fs.readSync(file(id).fd, new Uint8Array(memory.buffer, out >>> 0, n >>> 0), 0, n >>> 0, offset);
      }),
    moddil_host_fs_write_at: (id, offset, p, n) =>
      fsDo(() => {
        const f = file(id);
        if (f.append || offset < 0) return FS.OTHER;
        const b = bytes(p >>> 0, n >>> 0);
        let k = 0;
        while (k < b.length) k += fs.writeSync(f.fd, b, k, b.length - k, offset + k);
        return 0;
      }),
    moddil_host_fs_size: (at, p, n) =>
      fsDo(() => {
        const s = fs.statSync(locate(at, text(p, n), true));
        return s.isDirectory() ? FS.IS_DIR : s.size;
      }),
    moddil_host_fs_stat: (at, p, n, follow, out) =>
      fsDo(() => {
        const path = locate(at, text(p, n), follow !== 0);
        const s = follow ? fs.statSync(path, { bigint: true }) : fs.lstatSync(path, { bigint: true });
        const kind = s.isSymbolicLink() ? 2n : s.isDirectory() ? 1n : s.isFile() ? 0n : 3n;
        const win = typeof process !== 'undefined' && process.platform === 'win32';
        const fields = [
          kind,
          s.size,
          s.mtimeNs,
          s.atimeNs,
          s.birthtimeNs === 0n ? NO_TIME : s.birthtimeNs,
          (s.mode & 0o222n) === 0n ? 1n : 0n,
          win ? -1n : s.mode & 0o7777n,
        ];
        const v = view(out);
        fields.forEach((f, k) => v.setBigInt64(k * 8, f, true));
        return 0;
      }),
    moddil_host_fs_remove: (at, p, n) =>
      fsDo(() => {
        const path = locate(at, text(p, n), false);
        if (fs.lstatSync(path).isDirectory()) fs.rmdirSync(path);
        else fs.unlinkSync(path);
        return 0;
      }),
    moddil_host_fs_rename: (at, p, n, q, m) =>
      fsDo(() => {
        fs.renameSync(locate(at, text(p, n), false), locate(at, text(q, m), false));
        return 0;
      }),
    moddil_host_fs_mkdir: (at, p, n) =>
      fsDo(() => {
        fs.mkdirSync(locate(at, text(p, n), false));
        return 0;
      }),
    moddil_host_fs_list: (at, p, n, out, cap) =>
      fsDo(() => {
        const names = fs.readdirSync(locate(at, text(p, n), true)).sort();
        const all = new TextEncoder().encode(names.map((s) => s + '\n').join(''));
        new Uint8Array(memory.buffer).set(all.subarray(0, Math.min(all.length, cap >>> 0)), out >>> 0);
        return all.length;
      }),
    moddil_host_fs_symlink: (at, p, n, q, m) =>
      fsDo(() => {
        const target = text(p, n);
        if (at !== 0 && isAbsolute(target)) return FS.OUTSIDE;
        const path = locate(at, text(q, m), false);
        // On Windows a link is to a file or to a directory: to a directory if one is there now.
        let type = 'file';
        try {
          const there = isAbsolute(target) ? target : splitLast(path)[0] + '/' + target;
          if (fs.statSync(there).isDirectory()) type = 'dir';
        } catch {}
        fs.symlinkSync(target, path, type);
        return 0;
      }),
    moddil_host_fs_read_link: (at, p, n, out, cap) =>
      fsDo(() => {
        const target = fs.readlinkSync(locate(at, text(p, n), false));
        if (at !== 0 && isAbsolute(target)) return FS.OUTSIDE;
        const all = new TextEncoder().encode(target);
        new Uint8Array(memory.buffer).set(all.subarray(0, Math.min(all.length, cap >>> 0)), out >>> 0);
        return all.length;
      }),
  };
}

// ---- The GPU and the window -----------------------------------------------------------------
//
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

const KEYS = { KeyW: 1, KeyA: 2, KeyS: 4, KeyD: 8, KeyQ: 16, KeyE: 32 };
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

// The page's screen: the GPU's device, the canvas and what is made once and kept, the input
// since the last frame, and what the overlay shows.
function newScreen() {
  const page = typeof document !== 'undefined';
  return {
    page,
    query: page ? new URLSearchParams(location.search) : null,
    device: undefined,
    format: null,
    canvas: null,
    context: null,
    overlay: null,
    pipelines: new Map(),
    blit: null,
    buffers: {},
    groups: new Map(),
    keys: 0,
    dx: 0,
    dy: 0,
    wheel: 0,
    last: null,
    frames: 0,
    fps: 0,
    gpuMs: null,
    size: '',
    dispatches: 0,
  };
}

// The canvas and the overlay, made (with the input's listeners) the first time they are needed.
function canvasOf(screen) {
  if (screen.canvas) return screen.canvas;
  const c = document.createElement('canvas');
  c.id = 'screen';
  c.style.cssText = 'position:fixed;left:0;top:0;z-index:-1;background:#000';
  document.body.prepend(c);
  const o = document.createElement('div');
  o.id = 'stats';
  o.style.cssText =
    'position:fixed;right:8px;top:8px;padding:4px 8px;font:12px ui-monospace,monospace;' +
    'color:#e8eef8;background:rgba(0,0,0,.45);border-radius:4px;pointer-events:none';
  document.body.append(o);
  screen.overlay = o;
  addEventListener('keydown', (e) => {
    screen.keys |= KEYS[e.code] ?? 0;
  });
  addEventListener('keyup', (e) => {
    screen.keys &= ~(KEYS[e.code] ?? 0);
  });
  c.addEventListener('click', () => c.requestPointerLock?.());
  addEventListener('mousemove', (e) => {
    if (document.pointerLockElement !== c && !(e.buttons & 1)) return;
    screen.dx += e.movementX;
    screen.dy += e.movementY;
  });
  addEventListener('wheel', (e) => {
    screen.wheel += Math.sign(e.deltaY);
  });
  screen.canvas = c;
  return c;
}

// The window's size: the page's `?size=WxH`, or the window's in device pixels, so an image of
// that size is shown a pixel for each of the screen's (`fit`).
function windowSize(screen) {
  const m = /^(\d+)x(\d+)$/.exec(screen.query.get('size') ?? '');
  if (m) return [Number(m[1]), Number(m[2])];
  const r = devicePixelRatio || 1;
  return [Math.max(8, Math.round(innerWidth * r)), Math.max(8, Math.round(innerHeight * r))];
}

// Sizes canvas `c` for a `width` x `height` image, shown with no scaling: its CSS size is the
// image's in device pixels.
function fit(c, width, height) {
  if (c.width !== width || c.height !== height) {
    c.width = width;
    c.height = height;
  }
  const r = devicePixelRatio || 1;
  const w = `${width / r}px`;
  const h = `${height / r}px`;
  if (c.style.width !== w) c.style.width = w;
  if (c.style.height !== h) c.style.height = h;
}

// The GPU's device, asked for once: `null` where there is no WebGPU.
async function deviceOf(screen) {
  if (screen.device !== undefined) return screen.device;
  screen.device = null;
  try {
    const adapter = await navigator.gpu?.requestAdapter();
    if (adapter) {
      screen.device = await adapter.requestDevice();
      screen.format = navigator.gpu.getPreferredCanvasFormat();
    }
  } catch {
    screen.device = null;
  }
  // For a test (and anyone curious): no WebGPU here, so the CPU simulator draws.
  if (!screen.device && screen.page) document.body.dataset.gpu = 'none';
  return screen.device;
}

// Buffer `name`, at least `bytes` long, with `usage`: kept, and made again (bigger) only when
// it is too small; a new one forgets the bind groups that named the old.
function bufferOf(screen, d, name, bytes, usage) {
  const size = Math.max(16, Math.ceil(bytes / 16) * 16);
  const b = screen.buffers[name];
  if (b && b.size >= size) return b;
  b?.destroy();
  screen.groups.clear();
  const made = d.createBuffer({ size, usage });
  screen.buffers[name] = made;
  return made;
}

// The bind group of `layout`'s `buffers`, kept by `key` until a buffer is made again.
function groupOf(screen, d, key, layout, buffers) {
  let g = screen.groups.get(key);
  if (!g) {
    g = d.createBindGroup({
      layout,
      entries: buffers.map((b, i) => ({ binding: i, resource: { buffer: b } })),
    });
    screen.groups.set(key, g);
  }
  return g;
}

// Encodes showing the pixel buffer (`width` x `height`) on the canvas.
function encodeShow(screen, d, enc, width, height) {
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
  const { pixels, size } = screen.buffers;
  pass.setBindGroup(0, groupOf(screen, d, 'blit', screen.blit.getBindGroupLayout(0), [pixels, size]));
  pass.draw(3);
  pass.end();
}

// The pixel and size buffers for a `width` x `height` image.
function imageBuffers(screen, d, width, height) {
  const pixels = bufferOf(screen, d, 'pixels', width * height * 4, STORAGE() | GPUBufferUsage.COPY_SRC);
  const size = bufferOf(screen, d, 'size', 16, STORAGE());
  d.queue.writeBuffer(size, 0, new Uint32Array([width, height, 0, 0]));
  return { pixels, size };
}

// The compute pipeline of the kernel `source`, made once.
function pipelineOf(screen, d, source) {
  let pipeline = screen.pipelines.get(source);
  if (!pipeline) {
    const module = d.createShaderModule({ code: source });
    pipeline = d.createComputePipeline({ layout: 'auto', compute: { module, entryPoint: 'main' } });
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

// The next animation frame's 8 words: the microseconds since the last frame, the window's
// size, the keys held, the mouse's and wheel's movement, and whether to stop.
async function nextFrame(screen) {
  canvasOf(screen);
  const now = await new Promise((r) => requestAnimationFrame(r));
  const dt = screen.last === null ? 0 : Math.round((now - screen.last) * 1000);
  if (screen.last !== null && dt > 0) {
    const fps = 1e6 / dt;
    screen.fps = screen.fps ? screen.fps * 0.9 + fps * 0.1 : fps;
  }
  screen.last = now;
  screen.frames += 1;
  const gpu = screen.gpuMs === null ? '' : ` · gpu ${screen.gpuMs.toFixed(1)} ms`;
  screen.overlay.textContent = `${screen.fps.toFixed(0)} fps · ${screen.size}${gpu}`;
  const limit = Number(screen.query.get('frames') ?? 0);
  const [w, h] = windowSize(screen);
  const stop = limit > 0 && screen.frames > limit ? 1 : 0;
  const words = [dt, w, h, screen.keys, screen.dx, screen.dy, screen.wheel, stop];
  screen.dx = 0;
  screen.dy = 0;
  screen.wheel = 0;
  return words;
}

function gpuImports(ctx) {
  const { memory, bytes, text } = ctx;
  const screen = newScreen();
  // Runs the kernel `source` over a `width` x `height` image: a workgroup of `tw` x `th`
  // invocations per tile of that size, the kernel's. `mode` 1 shows the image, 2 reads its
  // pixels back into `out`. 0 if it could not run, 1 if it ran, and `k + 2` if it trapped at its
  // check `k` (`gpu.trap.1`): read back with the pixels, or (showing only) at the frames whose
  // GPU time is measured.
  const dispatch = async (sp, sn, pp, pn, width, height, tw, th, op, on, mode) => {
    const d = screen.page ? await deviceOf(screen) : null;
    if (!d || width <= 0 || height <= 0) return 0;
    try {
      const source = text(sp >>> 0, sn >>> 0);
      const pipeline = pipelineOf(screen, d, source);
      const n = pn >>> 0;
      const params = bufferOf(screen, d, 'params', n, STORAGE());
      const padded = new Uint8Array(Math.ceil(n / 4) * 4);
      padded.set(bytes(pp >>> 0, n));
      d.queue.writeBuffer(params, 0, padded);
      const { pixels, size } = imageBuffers(screen, d, width, height);
      // The trap word, cleared: the site of a check that failed, plus one.
      const trap = bufferOf(screen, d, 'trap', 16, STORAGE() | GPUBufferUsage.COPY_SRC);
      d.queue.writeBuffer(trap, 0, new Uint32Array(4));
      const enc = d.createCommandEncoder();
      const pass = enc.beginComputePass();
      pass.setPipeline(pipeline);
      const layout = pipeline.getBindGroupLayout(0);
      pass.setBindGroup(0, groupOf(screen, d, source, layout, [params, pixels, size, trap]));
      pass.dispatchWorkgroups(Math.ceil(width / tw), Math.ceil(height / th));
      pass.end();
      if (mode & 1) encodeShow(screen, d, enc, width, height);
      const words = Math.min(on >>> 0, width * height);
      let read = null;
      if (mode & 2) {
        read = bufferOf(screen, d, 'read', words * 4, GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST);
        enc.copyBufferToBuffer(pixels, 0, read, 0, words * 4);
      }
      const timed = screen.dispatches++ % 30 === 0;
      let trapped = null;
      if (read || timed) {
        trapped = bufferOf(screen, d, 'trapped', 16, GPUBufferUsage.MAP_READ | GPUBufferUsage.COPY_DST);
        enc.copyBufferToBuffer(trap, 0, trapped, 0, 16);
      }
      const t0 = performance.now();
      d.queue.submit([enc.finish()]);
      screen.size = `${width}x${height}`;
      // The GPU's time, now and then: how long until the queue is done (this frame waits).
      if (timed) {
        await d.queue.onSubmittedWorkDone();
        screen.gpuMs = performance.now() - t0;
      }
      const site = trapped ? (await readWords(trapped, 16))[0] : 0;
      if (read) {
        const got = await readWords(read, words * 4);
        new Uint32Array(memory.buffer, op >>> 0, words).set(got);
      }
      // For a test (and anyone curious): the GPU drew a frame.
      document.body.dataset.gpu = 'used';
      return site === 0 ? 1 : site + 1;
    } catch (e) {
      console.error('the GPU could not run the kernel:', e);
      return 0;
    }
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
      encodeShow(screen, d, enc, width, height);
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
    moddil_host_gpu_dispatch: suspending(dispatch, () => 0),
    moddil_host_gpu_show: show,
    moddil_host_gpu_frame: suspending(frame, (out) => writeFrame(out, stopped)),
  };
}

// ---- Web Crypto -----------------------------------------------------------------------------
//
// Web Crypto (`os.web.1`): operation `op` on the bytes `a`, `b` and `c`, its result written to
// `out`; the bytes written, or -1 if it refused. Keys arrive as raw bytes: an Ed25519 or X25519
// private key is imported as PKCS #8 (its fixed prefix, then the 32 bytes), and a public key
// read back from the JWK its private key exports.
const PKCS8 = {
  Ed25519: [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20],
  X25519: [0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04, 0x20],
};
const SHA = { 1: 'SHA-256', 2: 'SHA-384', 3: 'SHA-512' };
const unb64 = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));
const privateKey = (name, raw, usages) =>
  crypto.subtle.importKey('pkcs8', new Uint8Array([...PKCS8[name], ...raw]), { name }, true, usages);
const publicOf = async (name, raw, usages) =>
  unb64((await crypto.subtle.exportKey('jwk', await privateKey(name, raw, usages))).x);
// An ECDSA key arrives as its scalar and its uncompressed point (`04`, x, y), its curve told by
// their lengths: it is imported as a JWK, and read back from one. A scalar alone is imported as
// PKCS #8 (its fixed prefix, then the scalar), from which the host computes the point.
const CURVE = { 32: 'P-256', 48: 'P-384' };
const CURVE_HASH = { 32: 'SHA-256', 48: 'SHA-384' };
const EC_PKCS8 = {
  32: [0x30, 0x41, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x27, 0x30, 0x25, 0x02, 0x01, 0x01, 0x04, 0x20],
  48: [0x30, 0x4e, 0x02, 0x01, 0x00, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22, 0x04, 0x37, 0x30, 0x35, 0x02, 0x01, 0x01, 0x04, 0x30],
};
const b64u = (b) => btoa(String.fromCharCode(...b)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const ecdsa = (n) => ({ name: 'ECDSA', namedCurve: CURVE[n] });
const ecPrivate = (d, p) => {
  const n = d.length;
  const jwk = { kty: 'EC', crv: CURVE[n], d: b64u(d), x: b64u(p.subarray(1, 1 + n)), y: b64u(p.subarray(1 + n)) };
  return crypto.subtle.importKey('jwk', jwk, ecdsa(n), true, ['sign']);
};
const ecPublic = (p) => crypto.subtle.importKey('raw', p, ecdsa((p.length - 1) / 2), true, ['verify']);
// The scalar and the point of private key `key`, one after the other (`point` alone without it).
const ecParts = async (key, point) => {
  const j = await crypto.subtle.exportKey('jwk', key);
  const xy = [0x04, ...unb64(j.x), ...unb64(j.y)];
  return new Uint8Array(point ? xy : [...unb64(j.d), ...xy]);
};

// `c` is `[ad length, 4 bytes little-endian][ad][text]`: AES-GCM's two inputs after the key
// and the nonce.
const split = (c) => {
  const n = new DataView(c.buffer, c.byteOffset, 4).getUint32(0, true);
  return [c.subarray(4, 4 + n), c.subarray(4 + n)];
};

// The result of operation `op` on the bytes `a`, `b` and `c`, at most `outn` bytes of it wanted;
// `undefined` for an operation there is none of.
async function cryptoOp(op, a, b, c, outn) {
  if (op >= 1 && op <= 3) return crypto.subtle.digest(SHA[op], a);
  if (op >= 11 && op <= 13) {
    const key = await crypto.subtle.importKey('raw', a, { name: 'HMAC', hash: SHA[op - 10] }, false, ['sign']);
    return crypto.subtle.sign('HMAC', key, b);
  }
  if (op === 21) {
    const key = await crypto.subtle.importKey('raw', a, 'HKDF', false, ['deriveBits']);
    return crypto.subtle.deriveBits({ name: 'HKDF', hash: 'SHA-256', salt: b, info: c }, key, outn * 8);
  }
  if (op === 31 || op === 32) {
    const key = await crypto.subtle.importKey('raw', a, 'AES-GCM', false, ['encrypt', 'decrypt']);
    const [ad, data] = split(c);
    const params = { name: 'AES-GCM', iv: b, additionalData: ad, tagLength: 128 };
    return op === 31 ? crypto.subtle.encrypt(params, key, data) : crypto.subtle.decrypt(params, key, data);
  }
  if (op === 41) return publicOf('Ed25519', a, ['sign']);
  if (op === 42) return crypto.subtle.sign('Ed25519', await privateKey('Ed25519', a, ['sign']), b);
  if (op === 43) {
    const key = await crypto.subtle.importKey('raw', a, 'Ed25519', false, ['verify']);
    return new Uint8Array([(await crypto.subtle.verify('Ed25519', key, c, b)) ? 1 : 0]);
  }
  if (op === 51) return publicOf('X25519', a, ['deriveBits']);
  if (op === 52) {
    const peer = await crypto.subtle.importKey('raw', b, 'X25519', false, []);
    const mine = await privateKey('X25519', a, ['deriveBits']);
    return crypto.subtle.deriveBits({ name: 'X25519', public: peer }, mine, 256);
  }
  if (op === 61) return crypto.getRandomValues(new Uint8Array(outn));
  // ECDSA: `outn` is the scalar's and the point's lengths together where it makes a key.
  if (op === 71) {
    const n = (outn - 1) / 3;
    const pair = await crypto.subtle.generateKey(ecdsa(n), true, ['sign', 'verify']);
    return ecParts(pair.privateKey, false);
  }
  if (op === 72) {
    const key = await crypto.subtle.importKey('pkcs8', new Uint8Array([...EC_PKCS8[a.length], ...a]), ecdsa(a.length), true, ['sign']);
    return ecParts(key, true);
  }
  if (op === 73) return crypto.subtle.sign({ name: 'ECDSA', hash: CURVE_HASH[a.length] }, await ecPrivate(a, b), c);
  if (op === 74) {
    const ok = await crypto.subtle.verify({ name: 'ECDSA', hash: CURVE_HASH[(a.length - 1) / 2] }, await ecPublic(a), c, b);
    return new Uint8Array([ok ? 1 : 0]);
  }
  if (op === 75) return crypto.subtle.exportKey('pkcs8', await ecPrivate(a, b));
  if (op === 76) {
    const n = (outn - 1) / 3;
    return ecParts(await crypto.subtle.importKey('pkcs8', a, ecdsa(n), true, ['sign']), false);
  }
  if (op === 77) return crypto.subtle.exportKey('spki', await ecPublic(a));
  if (op === 78) {
    const n = (outn - 1) / 2;
    return crypto.subtle.exportKey('raw', await crypto.subtle.importKey('spki', a, ecdsa(n), true, ['verify']));
  }
  return undefined;
}

function cryptoImports(ctx) {
  const { memory, bytes } = ctx;
  const webCrypto = async (op, ap, an, bp, bn, cp, cn, outp, outn) => {
    const a = bytes(ap >>> 0, an >>> 0);
    const b = bytes(bp >>> 0, bn >>> 0);
    const c = bytes(cp >>> 0, cn >>> 0);
    let got;
    try {
      got = await cryptoOp(op, a, b, c, outn >>> 0);
    } catch {
      return -1;
    }
    if (got === undefined) return -1;
    const res = new Uint8Array(got);
    const n = Math.min(res.length, outn >>> 0);
    // A view made after the awaits: memory may have grown meanwhile.
    new Uint8Array(memory.buffer, outp >>> 0, n).set(res.subarray(0, n));
    return n;
  };
  return { moddil_host_web_crypto: suspending(webCrypto, () => -1) };
}
