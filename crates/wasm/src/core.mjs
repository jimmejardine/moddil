// moddil-wasm's core: what runs a Moddil program's module, in Node or in a browser. The test
// host (`host.cjs`) and the glue `moddil build --wasm` writes both use it.
//
// - Three modules: the program's, the runtime's (`moddil-rt` built for wasm32, sharing the
//   program's memory), and the shim (sharing the program's table, so the runtime calls the
//   program's task code and drop glue wasm to wasm).
// - Tasks (JSPI, which the engine must have: Node 26, a current browser): an entry, and each task, is a promising call. A task that hands over the
//   turn calls the runtime's import `moddil_host_switch`, which suspends it until its turn comes
//   again. Each task has its own two shadow stacks (the program's and the runtime's), swapped on
//   each switch, taken by growing memory and pooled.

/** Whether this engine has JSPI. */
export const jspi =
  typeof WebAssembly.Suspending === 'function' && typeof WebAssembly.promising === 'function';

const PSTACK = 4 << 20;
const RSTACK = 256 << 10;

/** `f` as an import that may suspend its caller (JSPI). */
const suspending = (f) => new WebAssembly.Suspending(f);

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
     * The run's trap, as its class, where it is reported (`file:line:column`) and, for a
     * deadlock, what each task waits for, a line each.
     */
    trapText: () => {
      const n = rt.moddil_wasm_trap_text(L.record, L.words * 4);
      const [cls = '', at = '', ...waits] = ctx.text(L.record, n).split('\n');
      return { class: cls, at, waits: waits.filter((w) => w !== '') };
    },
  };
}

// ---- What the runtime reports: a test's observations, and the log --------------------------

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

// ---- Tasks ----------------------------------------------------------------------------------
//
// The tasks of the run going on (`ctx.tasks.all`): each one's turn (a resolver, while it waits),
// its stacks' pointers and its program stack's limit (while it waits), and its call (a promise,
// once started). A task's stacks are a region taken by growing memory, and pooled when it ends.

function taskImports(ctx) {
  return {
    moddil_host_switch: suspending((next) => switchTo(ctx, next)),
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
    ctx.promising || alwaysPromising ? await WebAssembly.promising(f)(...args) : f(...args);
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

// How many bytes a connection may hold unsent before a program that writes to it waits
// (`core::os::WRITE_BOUND`).
const WRITE_BOUND = 1 << 20;
// How many bytes a connection holds untaken before its socket is left unread, until the program
// has taken all but half that.
const READ_BOUND = 1 << 20;

// One more event of kind `kind` for the run of `main`, which is woken if it waits for one.
function osEvent(os, kind, a, b) {
  os.events.push([kind, a, b]);
  if (os.wake) {
    const w = os.wake;
    os.wake = null;
    w();
  }
}

// Resolves once each of `sockets`, ended by the program, has given the OS what it held, or has
// failed, or its peer has taken nothing for ten seconds.
async function sent(sockets) {
  await Promise.all(
    sockets.splice(0).map(
      (socket) =>
        new Promise((done) => {
          if (socket.writableFinished || socket.destroyed) return done();
          let left = socket.writableLength;
          const over = () => {
            clearInterval(stalled);
            done();
          };
          const stalled = setInterval(() => {
            if (socket.writableLength < left) left = socket.writableLength;
            else over();
          }, 10000);
          socket.once('finish', over);
          socket.once('close', over);
          socket.once('error', over);
        }),
    ),
  );
}

// What a socket is to a connection, for the answer to a request the host's `fetch` makes
// (`os.web.2`): it gives the answer as one HTTP/1.1 message, whose `Content-Length` is its
// body's as received (the host has decoded it), then ends; with nothing if the request failed.
// A redirect is not followed: it is the answer (a browser gives a page none of it but that it
// was one, so there it reads as a failure). Ending it gives the request up.
// Standard output and standard error (`os.stdio.1`, `os.stdio.2`). What the program writes to
// standard output is held, and written when there is a block of it, at each line if it goes to
// a terminal (or a console, or the host asked), when it is flushed, at the end of the run,
// and before anything is written to standard error, so the two keep their order. In Node it
// is written to the descriptor, before the call returns; in a page, to the console, a line a
// call. Standard output that takes no more ends a Node process with 74 (`EX_IOERR`), quietly
// if its reader is gone.
const OUT_BLOCK = 1 << 16;
const OUT_GONE = 74;

function standardOutput(ctx, stdout, stderr, byLine) {
  const { node } = ctx;
  // All of `text` to descriptor `fd`, which may take a part at a time, or none just now.
  const toFd = (fd, text) => {
    const b = Buffer.from(text, 'utf8');
    let at = 0;
    while (at < b.length) {
      try {
        at += ctx.fs.writeSync(fd, b, at, b.length - at);
      } catch (e) {
        if (e.code !== 'EAGAIN') throw e;
      }
    }
  };
  // A console's call ends the line itself.
  const unended = (text) => (text.endsWith('\n') ? text.slice(0, -1) : text);
  const out =
    stdout ??
    (node
      ? (text) => {
          try {
            toFd(1, text);
          } catch (e) {
            if (e.code !== 'EPIPE' && e.code !== 'EOF') {
              try {
                ctx.fs.writeSync(2, `moddil: standard output: ${e.message}\n`);
              } catch {}
            }
            process.exit(OUT_GONE);
          }
        }
      : (text) => console.log(unended(text)));
  const err =
    stderr ??
    (node
      ? (text) => {
          // Written before this returns: a worker's `process.stderr` is written by the main
          // thread, later, and what it has not written when the process ends is lost.
          try {
            toFd(2, text);
          } catch {
            process.stderr.write(text);
          }
        }
      : (text) => console.error(unended(text)));
  let held = [];
  let size = 0;
  const flush = () => {
    if (held.length === 0) return;
    const text = held.join('');
    held = [];
    size = 0;
    out(text);
  };
  return {
    write: (text) => {
      held.push(text);
      size += text.length;
      if (size >= OUT_BLOCK || (byLine && text.includes('\n'))) flush();
    },
    flush,
    error: (text) => {
      flush();
      err(text);
    },
  };
}

// Node's standard input, as what gives a program's handle on it its bytes (`os.stdio.3`):
// `read()` resolves with the next bytes Node has of it, or `null` at its end, and `close()`
// leaves it as it was found, so the process can end. Node reads it ahead of the program.
function nodeStdin() {
  const { stdin } = process;
  let waiting = null;
  const look = () => {
    if (!waiting) return;
    const d = stdin.read();
    const done = d !== null ? new Uint8Array(d) : stdin.readableEnded ? null : undefined;
    if (done === undefined) return;
    const r = waiting;
    waiting = null;
    r(done);
  };
  stdin.on('readable', look);
  stdin.on('end', look);
  // Waited for again, if a handle before this one gave it up.
  stdin.ref?.();
  return {
    read: () =>
      new Promise((r) => {
        waiting = r;
        look();
      }),
    close: () => {
      waiting = null;
      stdin.off('readable', look);
      stdin.off('end', look);
      stdin.pause();
      // A read Node has under way is not waited for: the process ends with it open.
      stdin.unref?.();
    },
  };
}

// The terminal as what a connection's socket is: standard input's bytes are its data, and what
// is written to it goes to standard output. Ended, it leaves standard input as it found it, so
// the process can end.
function termSocket(ctx) {
  const { stdin, stdout } = process;
  const heard = {};
  const emit = (name, d) => (heard[name] ?? []).forEach((f) => f(d));
  const listen = (name, f) => {
    (heard[name] ??= []).push(f);
  };
  const data = (d) => emit('data', d);
  const over = () => emit('end');
  stdin.on('data', data);
  stdin.on('end', over);
  stdin.resume();
  return {
    get writableLength() {
      return stdout.writableLength;
    },
    writableFinished: true,
    destroyed: false,
    on: listen,
    once: listen,
    pause: () => stdin.pause(),
    resume: () => stdin.resume(),
    write(b) {
      // After what the program wrote to standard output before it (`os.stdio.1`).
      ctx.out.flush();
      if (!stdout.write(b)) stdout.once('drain', () => emit('drain'));
    },
    end() {
      this.destroy();
    },
    destroy() {
      stdin.off('data', data);
      stdin.off('end', over);
      if (stdin.isTTY) stdin.setRawMode(false);
      stdin.pause();
    },
  };
}

function fetchSocket(method, url, headerLines, body) {
  // The request's headers, a line each; one the host refuses to set fails the request.
  const headers = headerLines
    .split('\r\n')
    .filter((l) => l.includes(':'))
    .map((l) => [l.slice(0, l.indexOf(':')).trim(), l.slice(l.indexOf(':') + 1).trim()]);
  const heard = {};
  const emit = (name, d) => (heard[name] ?? []).forEach((f) => f(d));
  const stop = new AbortController();
  const listen = (name, f) => {
    (heard[name] ??= []).push(f);
  };
  const socket = {
    writableLength: 0,
    writableFinished: true,
    destroyed: false,
    on: listen,
    once: listen,
    pause() {},
    resume() {},
    write() {},
    end() {
      stop.abort();
    },
  };
  (async () => {
    try {
      const bodiless = method === 'GET' || method === 'HEAD';
      const r = await fetch(url, { method, headers, body: bodiless ? undefined : body, redirect: 'manual', signal: stop.signal });
      const got = new Uint8Array(await r.arrayBuffer());
      if (r.status >= 100) {
        let head = `HTTP/1.1 ${r.status} ${r.statusText || 'OK'}\r\n`;
        for (const [k, v] of r.headers) {
          if (!['content-length', 'content-encoding', 'transfer-encoding', 'connection'].includes(k.toLowerCase())) head += `${k}: ${v}\r\n`;
        }
        head += `Content-Length: ${got.length}\r\nConnection: close\r\n\r\n`;
        const start = new TextEncoder().encode(head);
        const all = new Uint8Array(start.length + got.length);
        all.set(start);
        all.set(got, start.length);
        emit('data', all);
      }
    } catch {
      // No answer: the connection ends with nothing.
    }
    emit('end');
  })();
  return socket;
}

function osImports(ctx) {
  const { os, memory, bytes, text, node, net } = ctx;
  const event = (kind, a, b) => osEvent(os, kind, a, b);
  const addConn = (socket) => {
    const h = { kind: 'conn', socket, buf: [], size: 0, held: false, watched: false, ended: false, over: false };
    const id = os.handles.push(h) - 1;
    socket.on('data', (d) => {
      h.buf.push(new Uint8Array(d));
      h.size += d.length;
      // What the program does not take is left with the OS, so the peer is slowed.
      if (!h.held && h.size >= READ_BOUND) {
        h.held = true;
        socket.pause();
      }
      if (h.watched) event(1, id, d.length);
    });
    // Room to write again, for a connection that held more than the bound.
    const room = () => {
      if (!h.over) return;
      h.over = false;
      event(4, id, 0);
    };
    socket.on('drain', room);
    const end = () => {
      room();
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
  // The value of an environment variable: Node has them, a browser none.
  const envBytes = (p, n) => {
    const v = node ? process.env[text(p, n)] : undefined;
    return v === undefined ? null : new TextEncoder().encode(v);
  };
  // The program's handle on standard input (`os.stdio.3`): what was read and not yet taken
  // (`held`), and a token (event 1) whenever a take has something to give, which is out
  // (`out`) until the next take. It is read on, once, each time the program has taken all
  // that was read.
  const stdinToken = (h, id) => {
    if (h.out) return;
    h.out = true;
    if (h.watched) event(1, id, 1);
  };
  const stdinEnd = (h, id) => {
    if (!h.ended || h.held.length > 0 || h.out || h.told || !h.watched) return;
    h.told = true;
    event(2, id, 0);
  };
  const stdinMore = (h, id) => {
    if (h.reading || h.ended || h.held.length > 0) return;
    h.reading = true;
    h.source.read().then((d) => {
      h.reading = false;
      if (os.handles[id] !== h) {
        // Closed meanwhile: what was read is the handle's that is opened next.
        if (d !== null) os.unread = d;
        return;
      }
      if (d === null) {
        h.ended = true;
        stdinEnd(h, id);
      } else {
        h.held = d;
        stdinToken(h, id);
      }
    });
  };
  const stdinTake = (id, out, n, line) => {
    const h = os.handles[id];
    if (!h || h.kind !== 'stdin') return 0;
    let k = Math.min(n, h.held.length);
    const at = line ? h.held.subarray(0, k).indexOf(10) : -1;
    if (at >= 0) k = at + 1;
    new Uint8Array(memory.buffer).set(h.held.subarray(0, k), out);
    h.held = h.held.subarray(k);
    h.out = false;
    if (h.held.length > 0) stdinToken(h, id);
    else {
      stdinEnd(h, id);
      stdinMore(h, id);
    }
    return k;
  };
  const poll = async (ms) => {
    if (os.events.length === 0) {
      // A run that waits with standard input open may wait for an answer: what it asked is
      // written first (`os.stdio.3`).
      if (os.stdin !== null) ctx.out.flush();
      await new Promise((r) => {
        // An event that comes first ends the timer too: one left running would keep Node from
        // exiting until its time, long after the program is done.
        const timer = ms >= 0 ? setTimeout(r, ms) : null;
        os.wake = () => {
          if (timer !== null) clearTimeout(timer);
          r();
        };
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
    moddil_host_os_env_len: (p, n) => envBytes(p, n)?.length ?? -1,
    moddil_host_os_env_copy: (p, n, out) =>
      new Uint8Array(memory.buffer).set(envBytes(p, n) ?? new Uint8Array(0), out),
    moddil_host_os_write_stderr: (p, n) => ctx.out.error(text(p, n)),
    moddil_host_os_write_stdout: (p, n) => ctx.out.write(text(p, n)),
    moddil_host_os_flush_stdout: () => ctx.out.flush(),
    // Standard input (`os.stdio.3`), one handle at a time: Node's, or what the host gave.
    moddil_host_os_stdin_open: () => {
      if (!ctx.stdin || os.stdin !== null) return -1;
      const h = {
        kind: 'stdin',
        source: ctx.stdin(),
        held: os.unread ?? new Uint8Array(0),
        out: false,
        watched: false,
        reading: false,
        ended: false,
        told: false,
      };
      os.unread = null;
      const id = os.handles.push(h) - 1;
      os.stdin = id;
      // Nothing is read for it until it is watched: a program that only opens it reads none.
      if (h.held.length > 0) stdinToken(h, id);
      return id;
    },
    moddil_host_os_take_line: (id, out, n) => stdinTake(id, out, n, true),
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
    // The terminal (`os.term.1`): Node's standard input and output, as a connection's socket.
    moddil_host_os_term_open: () => (ctx.terminal ? addConn(termSocket(ctx)) : -1),
    moddil_host_os_term_size: () =>
      ctx.terminal && process.stdout.isTTY ? process.stdout.columns * 65536 + process.stdout.rows : 0,
    moddil_host_os_term_raw: (on) => {
      if (!ctx.terminal || !process.stdin.isTTY) return -1;
      process.stdin.setRawMode(!!on);
      return 0;
    },
    moddil_host_os_connect: (p, n, port) => {
      if (!net) return -1;
      return addConn(net.connect(port, text(p, n)));
    },
    moddil_host_os_fetch: (mp, mn, up, un, hp, hn, bp, bn) => {
      if (typeof fetch !== 'function') return -1;
      return addConn(fetchSocket(text(mp, mn), text(up, un), text(hp, hn), bytes(bp, bn).slice()));
    },
    moddil_host_os_take: (conn, out, n) => {
      const h = os.handles[conn];
      if (h?.kind === 'stdin') return stdinTake(conn, out, n, false);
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
      h.size -= k;
      if (h.held && h.size <= READ_BOUND / 2) {
        h.held = false;
        h.socket.resume();
      }
      return k;
    },
    moddil_host_os_write: (conn, p, n) => {
      const h = os.handles[conn];
      if (!h || h.kind !== 'conn' || h.ended) return 0;
      h.socket.write(Buffer.from(bytes(p, n)));
      // Past the bound: an event (4) once the socket has taken it all, or ends (`addConn`).
      if (h.socket.writableLength > WRITE_BOUND) h.over = true;
      return 1;
    },
    moddil_host_os_unsent: (conn) => {
      const h = os.handles[conn];
      return h && h.kind === 'conn' && !h.ended ? h.socket.writableLength : 0;
    },
    moddil_host_os_close: (id) => {
      const h = os.handles[id];
      if (!h) return;
      if (h.kind === 'conn') {
        h.socket.end();
        if (!h.ended && h.socket.writableLength > 0) os.closing.push(h.socket);
      } else if (h.kind === 'listener') h.server.close();
      else if (h.kind === 'stdin') {
        if (h.held.length > 0) os.unread = h.held;
        h.source.close();
        os.stdin = null;
      }
      os.handles[id] = { kind: 'closed' };
    },
    moddil_host_os_watch: (id) => {
      const h = os.handles[id];
      if (h?.kind === 'stdin') {
        // Watched anew, with another channel: what it was told and has not acted on, it is
        // told again, once.
        h.watched = true;
        os.events = os.events.filter(([kind, a]) => !(a === id && (kind === 1 || kind === 2)));
        if (h.out) event(1, id, 1);
        h.told = false;
        stdinEnd(h, id);
        stdinMore(h, id);
        return;
      }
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
      if (!os.signals) ctx.signals?.();
      os.signals = true;
    },
    moddil_host_os_waiting: () =>
      os.signals ||
      os.handles.some(
        (h) =>
          (h.kind === 'listener' && h.watched) ||
          (h.kind === 'conn' && ((h.watched && !h.ended) || h.over)) ||
          (h.kind === 'stdin' && h.watched && !h.told),
      )
        ? 1
        : 0,
    moddil_host_os_event: (i, out) => {
      const [kind, a, b] = os.last[i];
      const f = new Float64Array(memory.buffer, out, 2);
      f[0] = a;
      f[1] = b;
      return kind;
    },
    moddil_host_os_poll: suspending(poll),
  };
}

// ---- The file system ------------------------------------------------------------------------
//
// The file system (`os.file.1`): Node's `fs`, or a browser's origin-private file system (OPFS).
// Each call gives 0 or more, or an error code (`os.file.2`). Each is a suspending import
// (JSPI): the run waits for the host's promise (Node's asynchronous `fs`, or OPFS's), so the
// page or Node goes on meanwhile, though no other task of the run's does (one task runs at a
// time here, as under the deterministic runtime). A browser without an origin-private file
// system has none (`NO_FS`).
//
// Each operation is a generator over a driver (`fsDriver`), whose functions give a value or a
// promise of one: `fsRun` goes on at once from a value, and from a promise once it settles. A
// file keeps its position here, as each read and write says where. A path is resolved at a root
// (`os.file.root.1`): 0, as the host resolves it, or a directory `root` named, beneath which a
// path is checked before it is used, by the real path of what it names (of its directory, where
// the last part is not followed): one that leads out is refused. The check and the use are two
// steps, so another process changing the directory between them is not excluded, as it is
// natively.
//
// In OPFS a path's parts are directories from the origin's root, which is both `/` and the
// working directory; `.` and `..` are resolved by the text. OPFS has no symbolic links, so
// `symlink` gives `NO_FS` (which `moddil/fs` reads as `Unsupported`, as its `MemFs`'s) and
// `read_link` of what is there `OTHER`; it keeps a file's time of modification only, no Unix
// mode, and nothing read-only. In a dedicated worker a file open for writing is written through
// a synchronous access handle, which OPFS gives one at a time (a second gives `DENIED`); in a
// page, through a writable stream, whose bytes reach the file when it is synced or closed.
const FS = { NOT_FOUND: -1, DENIED: -2, EXISTS: -3, IS_DIR: -4, NOT_DIR: -5, NO_FS: -6, OTHER: -7, OUTSIDE: -8, FULL: -9 };
const fsCode = (e) =>
  typeof e === 'number'
    ? e
    : ({ ENOENT: FS.NOT_FOUND, EACCES: FS.DENIED, EPERM: FS.DENIED, EEXIST: FS.EXISTS, EISDIR: FS.IS_DIR, ENOTDIR: FS.NOT_DIR, ENOSPC: FS.FULL, EDQUOT: FS.FULL })[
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

// Runs operation `g`, a generator yielding the driver's results: at once while each is a value,
// as a promise once one is a promise. Its value, or the code of what it threw.
function fsRun(g) {
  const step = (v, thrown) => {
    for (;;) {
      let r;
      try {
        r = thrown ? g.throw(v) : g.next(v);
      } catch (e) {
        return fsCode(e);
      }
      if (r.done) return r.value;
      if (r.value instanceof Promise) {
        return r.value.then(
          (x) => step(x, false),
          (e) => step(e, true),
        );
      }
      [v, thrown] = [r.value, false];
    }
  };
  return step(undefined, false);
}

// The driver over Node's `fs`: its callbacks as promises.
function nodeDriver(fs) {
  const p =
    (f) =>
    (...a) =>
      new Promise((ok, fail) => f(...a, (e, r) => (e ? fail(e) : ok(r))));
  return {
    open: p(fs.open),
    close: p(fs.close),
    fstat: p(fs.fstat),
    read: (fd, buf, pos) => p(fs.read)(fd, buf, 0, buf.length, pos),
    write: (fd, buf, pos) => p(fs.write)(fd, buf, 0, buf.length, pos),
    fsync: p(fs.fsync),
    fdatasync: p(fs.fdatasync),
    stat: (path) => p(fs.stat)(path, { bigint: true }),
    lstat: (path) => p(fs.lstat)(path, { bigint: true }),
    realpath: p(fs.realpath),
    unlink: p(fs.unlink),
    rmdir: p(fs.rmdir),
    rename: p(fs.rename),
    mkdir: p(fs.mkdir),
    readdir: p(fs.readdir),
    symlink: p(fs.symlink),
    readlink: p(fs.readlink),
    fstatAll: (fd) => p(fs.fstat)(fd, { bigint: true }),
    link: p(fs.link),
    utimes: p(fs.utimes),
    chmod: p(fs.chmod),
    futimes: p(fs.futimes),
    fchmod: p(fs.fchmod),
  };
}

// The driver over OPFS: `root()` gives its root directory's handle; `sync`, whether files open
// for writing are written through synchronous access handles (in a dedicated worker).
function opfsDriver({ root, sync }) {
  let top = null;
  const fail = (code) => Object.assign(new Error(code), { code });
  const CODES = {
    NotFoundError: 'ENOENT',
    QuotaExceededError: 'ENOSPC',
    TypeMismatchError: 'ENOTDIR',
    NotAllowedError: 'EACCES',
    NoModificationAllowedError: 'EACCES',
    SecurityError: 'EACCES',
  };
  // OPFS's errors (`DOMException`s) as Node's, by their codes.
  const guard =
    (f) =>
    async (...a) => {
      try {
        return await f(...a);
      } catch (e) {
        if (typeof e === 'number' || typeof e?.code === 'string') throw e;
        throw fail(CODES[e?.name] ?? 'EIO');
      }
    };
  // A path's parts from the root, `.` and `..` resolved by the text.
  const parts = (path) => {
    const out = [];
    for (const p of path.split(/[\\/]/)) {
      if (p === '' || p === '.') continue;
      if (p === '..') out.pop();
      else out.push(p);
    }
    return out;
  };
  const dirAt = async (ps) => {
    let d = (top ??= await root());
    for (const p of ps) d = await d.getDirectoryHandle(p);
    return d;
  };
  // What is at `ps`: a file's handle or a directory's.
  const entry = async (ps) => {
    if (ps.length === 0) return dirAt([]);
    const d = await dirAt(ps.slice(0, -1));
    const name = ps[ps.length - 1];
    try {
      return await d.getFileHandle(name);
    } catch (e) {
      if (e?.name !== 'TypeMismatchError') throw e;
    }
    return d.getDirectoryHandle(name);
  };
  const exists = async (d, name) => {
    for (const get of ['getFileHandle', 'getDirectoryHandle']) {
      try {
        await d[get](name);
        return true;
      } catch (e) {
        if (e?.name !== 'NotFoundError' && e?.name !== 'TypeMismatchError') throw e;
      }
    }
    return false;
  };
  const stats = async (path) => {
    const e = await entry(parts(path));
    const dir = e.kind === 'directory';
    const file = dir ? null : await e.getFile();
    return {
      isSymbolicLink: () => false,
      isDirectory: () => dir,
      isFile: () => !dir,
      size: BigInt(file?.size ?? 0),
      mtimeNs: file ? BigInt(file.lastModified) * 1000000n : NO_TIME,
      atimeNs: NO_TIME,
      birthtimeNs: 0n,
      mode: undefined,
    };
  };
  const remove = guard(async (path) => {
    const ps = parts(path);
    if (ps.length === 0) throw fail('EACCES');
    await entry(ps);
    try {
      await (await dirAt(ps.slice(0, -1))).removeEntry(ps[ps.length - 1]);
    } catch (e) {
      // A directory not empty.
      if (e?.name === 'InvalidModificationError') throw fail('ENOTEMPTY');
      throw e;
    }
  });
  return {
    open: guard(async (path, flags) => {
      const ps = parts(path);
      if (ps.length === 0) throw fail('EISDIR');
      const d = await dirAt(ps.slice(0, -1));
      const name = ps[ps.length - 1];
      let h;
      try {
        h = await d.getFileHandle(name);
        if (flags === 'wx') throw fail('EEXIST');
      } catch (e) {
        if (e?.name === 'TypeMismatchError') throw fail('EISDIR');
        if (e?.name !== 'NotFoundError' || flags === 'r') throw e;
        h = await d.getFileHandle(name, { create: true });
      }
      const f = { h, size: 0, access: null, writable: null };
      if (flags === 'r') {
        f.size = (await h.getFile()).size;
      } else if (sync) {
        f.access = await h.createSyncAccessHandle();
        if (flags === 'w') f.access.truncate(0);
        f.size = f.access.getSize();
      } else {
        f.writable = await h.createWritable({ keepExistingData: flags === 'a' });
        f.size = flags === 'a' ? (await h.getFile()).size : 0;
      }
      return f;
    }),
    close: guard(async (f) => {
      if (f.access) f.access.close();
      else if (f.writable) await f.writable.close();
    }),
    fstat: async (f) => ({ isDirectory: () => false, size: f.access ? f.access.getSize() : f.size }),
    // What the file is now: its size is the open file's, which a writer has not closed yet.
    fstatAll: guard(async (f) => {
      const file = await f.h.getFile();
      return {
        isSymbolicLink: () => false,
        isDirectory: () => false,
        isFile: () => true,
        size: BigInt(f.access ? f.access.getSize() : f.writable ? f.size : file.size),
        mtimeNs: BigInt(file.lastModified) * 1000000n,
        atimeNs: NO_TIME,
        birthtimeNs: 0n,
        mode: undefined,
      };
    }),
    read: guard(async (f, buf, pos) => {
      if (f.access) return f.access.read(buf, { at: pos });
      if (f.writable) throw fail('EBADF');
      const got = new Uint8Array(await (await f.h.getFile()).slice(pos, pos + buf.length).arrayBuffer());
      buf.set(got);
      return got.length;
    }),
    write: guard(async (f, buf, pos) => {
      const at = pos ?? f.size;
      if (f.access) {
        const n = f.access.write(buf, { at });
        f.size = Math.max(f.size, at + n);
        return n;
      }
      if (!f.writable) throw fail('EBADF');
      await f.writable.write({ type: 'write', position: at, data: buf });
      f.size = Math.max(f.size, at + buf.length);
      return buf.length;
    }),
    // What a writable stream has taken reaches the file when it closes: so a sync closes it,
    // and opens another, keeping what is there.
    fsync: guard(async (f) => {
      if (f.access) f.access.flush();
      else if (f.writable) {
        await f.writable.close();
        f.writable = await f.h.createWritable({ keepExistingData: true });
      }
    }),
    get fdatasync() {
      return this.fsync;
    },
    stat: guard(stats),
    lstat: guard(stats),
    realpath: guard(async (path) => {
      const ps = parts(path);
      await entry(ps);
      return '/' + ps.join('/');
    }),
    unlink: remove,
    rmdir: remove,
    rename: guard(async (from, to) => {
      const e = await entry(parts(from));
      const tp = parts(to);
      if (tp.length === 0) throw fail('EACCES');
      const td = await dirAt(tp.slice(0, -1));
      const name = tp[tp.length - 1];
      if (e.kind === 'file') {
        // A file there is replaced; a directory there is not.
        try {
          await td.getDirectoryHandle(name);
          throw fail('EISDIR');
        } catch (x) {
          if (x?.name !== 'NotFoundError' && x?.name !== 'TypeMismatchError') throw x;
        }
        if (typeof e.move === 'function') return e.move(td, name);
        const bytes = new Uint8Array(await (await e.getFile()).arrayBuffer());
        const w = await (await td.getFileHandle(name, { create: true })).createWritable();
        await w.write(bytes);
        await w.close();
        return (await dirAt(parts(from).slice(0, -1))).removeEntry(e.name);
      }
      // A directory moves only where OPFS moves one.
      if (typeof e.move !== 'function') throw fail('EPERM');
      if (await exists(td, name)) throw fail('EEXIST');
      return e.move(td, name);
    }),
    mkdir: guard(async (path) => {
      const ps = parts(path);
      if (ps.length === 0) throw fail('EEXIST');
      const d = await dirAt(ps.slice(0, -1));
      const name = ps[ps.length - 1];
      if (await exists(d, name)) throw fail('EEXIST');
      await d.getDirectoryHandle(name, { create: true });
    }),
    readdir: guard(async (path) => {
      const d = await entry(parts(path));
      if (d.kind !== 'directory') throw fail('ENOTDIR');
      const names = [];
      for await (const k of d.keys()) names.push(k);
      return names;
    }),
    symlink: () => {
      throw FS.NO_FS;
    },
    readlink: guard(async (path) => {
      await entry(parts(path));
      throw fail('EINVAL');
    }),
  };
}

// The run's driver: `opfs` if the host gives one (a test's), Node's `fs`, or the browser's OPFS;
// none otherwise.
function fsDriver(ctx, opfs) {
  if (opfs) return opfsDriver(opfs);
  if (ctx.fs) return nodeDriver(ctx.fs);
  const storage = typeof navigator !== 'undefined' ? navigator.storage : undefined;
  if (typeof storage?.getDirectory !== 'function') return null;
  const worker =
    typeof WorkerGlobalScope !== 'undefined' && typeof self !== 'undefined' && self instanceof WorkerGlobalScope;
  return opfsDriver({ root: () => storage.getDirectory(), sync: worker });
}

function fsImports(ctx, opfs) {
  const { memory, bytes, text } = ctx;
  const D = fsDriver(ctx, opfs);
  const files = [];
  const roots = [];
  // Operation `op` (a generator function) on `args`, suspending.
  const fsOp = (op) => suspending((...args) => (D ? fsRun(op(...args)) : FS.NO_FS));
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
  function* realRoot(at) {
    const r = rootAt(at);
    const real = yield D.realpath(yield* locate(r.at, r.path, true));
    if (r.at > 0) beneath(yield* realRoot(r.at), real);
    return real;
  }
  const beneath = (root, real) => {
    const sep = root.includes('\\') ? '\\' : '/';
    if (real !== root && !real.startsWith(root.endsWith(sep) ? root : root + sep)) throw FS.OUTSIDE;
  };
  // `path` at root `at`, checked: what names it for the driver. Its last part's link is
  // followed if `follow`.
  function* locate(at, path, follow) {
    if (at === 0) return path;
    const r = rootAt(at);
    const ps = fsParts(path);
    if (!within(ps, r)) throw FS.OUTSIDE;
    if (ps.length === r.parts.length) return yield* locate(r.at, r.path, follow);
    const root = yield* realRoot(at);
    let real;
    const [dir, last] = splitLast(path);
    if (follow) {
      try {
        real = yield D.realpath(path);
      } catch (e) {
        if (e?.code !== 'ENOENT') throw e;
      }
    }
    if (real === undefined) {
      const sep = root.includes('\\') ? '\\' : '/';
      real = (yield D.realpath(dir)) + sep + last;
    }
    beneath(root, real);
    return path;
  }
  // `all`, as much as fits in the `cap` bytes at `out`: how many bytes it is.
  const give = (all, out, cap) => {
    new Uint8Array(memory.buffer).set(all.subarray(0, Math.min(all.length, cap >>> 0)), out >>> 0);
    return all.length;
  };
  // Reads into the `n` bytes at `out` at `pos`, through a buffer of the host's own: the
  // program's memory may grow while the read is under way.
  function* readInto(f, out, n, pos) {
    const buf = new Uint8Array(n >>> 0);
    const k = yield D.read(f.fd, buf, pos);
    new Uint8Array(memory.buffer).set(buf.subarray(0, k), out >>> 0);
    return k;
  }
  // Writes all of `b` at `pos` (at the end, for `null`).
  function* writeAll(f, b, pos) {
    let k = 0;
    while (k < b.length) k += yield D.write(f.fd, b.subarray(k), pos === null ? null : pos + k);
  }
  const win = typeof process !== 'undefined' && process.platform === 'win32';
  // What `s`, a `stat`'s result, says, as the 56 bytes at `out`.
  const writeStat = (s, out) => {
    const kind = s.isSymbolicLink() ? 2n : s.isDirectory() ? 1n : s.isFile() ? 0n : 3n;
    const mode = s.mode === undefined ? undefined : BigInt(s.mode);
    const fields = [
      kind,
      s.size,
      s.mtimeNs,
      s.atimeNs,
      s.birthtimeNs === 0n ? NO_TIME : s.birthtimeNs,
      mode !== undefined && (mode & 0o222n) === 0n ? 1n : 0n,
      win || mode === undefined ? -1n : mode & 0o7777n,
    ];
    const v = new DataView(memory.buffer, out >>> 0, 56);
    fields.forEach((f, k) => v.setBigInt64(k * 8, f, true));
  };
  return {
    moddil_host_fs_root: (at, p, n) => {
      if (!D) return FS.NO_FS;
      const path = text(p, n);
      const ps = fsParts(path);
      try {
        if (at !== 0 && !within(ps, rootAt(at))) return FS.OUTSIDE;
      } catch (e) {
        return fsCode(e);
      }
      const i = roots.findIndex((r) => r.at === at && r.parts.join('/') === ps.join('/'));
      if (i >= 0) return i + 1;
      return roots.push({ at, path, parts: ps });
    },
    moddil_host_fs_open: fsOp(function* (at, p, n, mode) {
      const flags = ['r', 'w', 'a', 'wx'][mode];
      if (flags === undefined) return FS.OTHER;
      const fd = yield D.open(yield* locate(at, text(p, n), true), flags);
      if ((yield D.fstat(fd)).isDirectory()) {
        yield D.close(fd);
        return FS.IS_DIR;
      }
      let i = files.indexOf(null);
      if (i < 0) i = files.push(null) - 1;
      files[i] = { fd, pos: 0, append: mode === 2 };
      return i;
    }),
    moddil_host_fs_read: fsOp(function* (id, out, n) {
      const f = file(id);
      const k = yield* readInto(f, out, n, f.pos);
      f.pos += k;
      return k;
    }),
    moddil_host_fs_write: fsOp(function* (id, p, n) {
      const f = file(id);
      const b = bytes(p >>> 0, n >>> 0);
      yield* writeAll(f, b, f.append ? null : f.pos);
      f.pos = f.append ? (yield D.fstat(f.fd)).size : f.pos + b.length;
      return 0;
    }),
    moddil_host_fs_close: fsOp(function* (id) {
      const f = file(id);
      files[id] = null;
      yield D.close(f.fd);
      return 0;
    }),
    moddil_host_fs_seek: fsOp(function* (id, offset, from) {
      const f = file(id);
      const base = [0, f.pos, from === 2 ? (yield D.fstat(f.fd)).size : 0][from];
      if (base === undefined || base + offset < 0) return FS.OTHER;
      f.pos = base + offset;
      return f.pos;
    }),
    moddil_host_fs_sync: fsOp(function* (id, dataOnly) {
      const f = file(id);
      yield dataOnly ? D.fdatasync(f.fd) : D.fsync(f.fd);
      return 0;
    }),
    moddil_host_fs_read_at: fsOp(function* (id, offset, out, n) {
      if (offset < 0) return FS.OTHER;
      return yield* readInto(file(id), out, n, offset);
    }),
    moddil_host_fs_write_at: fsOp(function* (id, offset, p, n) {
      const f = file(id);
      if (f.append || offset < 0) return FS.OTHER;
      yield* writeAll(f, bytes(p >>> 0, n >>> 0), offset);
      return 0;
    }),
    moddil_host_fs_size: fsOp(function* (at, p, n) {
      const s = yield D.stat(yield* locate(at, text(p, n), true));
      return s.isDirectory() ? FS.IS_DIR : Number(s.size);
    }),
    moddil_host_fs_stat: fsOp(function* (at, p, n, follow, out) {
      const path = yield* locate(at, text(p, n), follow !== 0);
      writeStat(yield follow ? D.stat(path) : D.lstat(path), out);
      return 0;
    }),
    moddil_host_fs_fstat: fsOp(function* (id, out) {
      writeStat(yield D.fstatAll(file(id).fd), out);
      return 0;
    }),
    // Another name for a file: OPFS has none (`NO_FS`).
    moddil_host_fs_link: fsOp(function* (at, p, n, q, m) {
      if (!D.link) return FS.NO_FS;
      const from = yield* locate(at, text(p, n), false);
      yield D.link(from, yield* locate(at, text(q, m), false));
      return 0;
    }),
    // What is at a path's times (`what` 0: modified and accessed, in nanoseconds, `NO_TIME` for
    // one left), whether it is read-only (1) or its mode (2), from the two numbers at `ab`.
    // OPFS keeps none of them to set (`NO_FS`), and Windows has no mode.
    moddil_host_fs_set: fsOp(function* (what, at, p, n, ab) {
      const v = new DataView(memory.buffer, ab >>> 0, 16);
      const [a, b] = [v.getBigInt64(0, true), v.getBigInt64(8, true)];
      const path = yield* locate(at, text(p, n), true);
      if (!D.utimes || (what === 2 && win)) return FS.NO_FS;
      const s = yield D.stat(path);
      if (what === 0) {
        // Node sets both at once, in seconds: one left is set to what it is.
        const secs = (t, now) => Number(t === NO_TIME ? now : t) / 1e9;
        yield D.utimes(path, secs(b, s.atimeNs), secs(a, s.mtimeNs));
      } else if (what === 1) {
        const mode = Number(s.mode & 0o7777n);
        yield D.chmod(path, a !== 0n ? mode & ~0o222 : mode | 0o200);
      } else {
        if (a < 0n) return FS.OTHER;
        yield D.chmod(path, Number(a & 0o7777n));
      }
      return 0;
    }),
    moddil_host_fs_fset: fsOp(function* (what, id, ab) {
      const v = new DataView(memory.buffer, ab >>> 0, 16);
      const [a, b] = [v.getBigInt64(0, true), v.getBigInt64(8, true)];
      if (!D.futimes || (what === 2 && win)) return FS.NO_FS;
      const fd = file(id).fd;
      const s = yield D.fstatAll(fd);
      if (what === 0) {
        const secs = (t, now) => Number(t === NO_TIME ? now : t) / 1e9;
        yield D.futimes(fd, secs(b, s.atimeNs), secs(a, s.mtimeNs));
      } else if (what === 1) {
        const mode = Number(s.mode & 0o7777n);
        yield D.fchmod(fd, a !== 0n ? mode & ~0o222 : mode | 0o200);
      } else {
        if (a < 0n) return FS.OTHER;
        yield D.fchmod(fd, Number(a & 0o7777n));
      }
      return 0;
    }),
    moddil_host_fs_remove: fsOp(function* (at, p, n) {
      const path = yield* locate(at, text(p, n), false);
      if ((yield D.lstat(path)).isDirectory()) yield D.rmdir(path);
      else yield D.unlink(path);
      return 0;
    }),
    moddil_host_fs_rename: fsOp(function* (at, p, n, q, m) {
      const from = yield* locate(at, text(p, n), false);
      yield D.rename(from, yield* locate(at, text(q, m), false));
      return 0;
    }),
    moddil_host_fs_mkdir: fsOp(function* (at, p, n) {
      yield D.mkdir(yield* locate(at, text(p, n), false));
      return 0;
    }),
    moddil_host_fs_list: fsOp(function* (at, p, n, out, cap) {
      const names = (yield D.readdir(yield* locate(at, text(p, n), true))).sort();
      return give(new TextEncoder().encode(names.map((s) => s + '\n').join('')), out, cap);
    }),
    moddil_host_fs_symlink: fsOp(function* (at, p, n, q, m) {
      const target = text(p, n);
      if (at !== 0 && isAbsolute(target)) return FS.OUTSIDE;
      const path = yield* locate(at, text(q, m), false);
      // On Windows a link is to a file or to a directory: to a directory if one is there now.
      let type = 'file';
      try {
        const there = isAbsolute(target) ? target : splitLast(path)[0] + '/' + target;
        if ((yield D.stat(there)).isDirectory()) type = 'dir';
      } catch {}
      yield D.symlink(target, path, type);
      return 0;
    }),
    moddil_host_fs_read_link: fsOp(function* (at, p, n, out, cap) {
      let target = yield D.readlink(yield* locate(at, text(p, n), false));
      if (at !== 0 && isAbsolute(target)) return FS.OUTSIDE;
      // On Windows Node makes a link to a relative target with `\` for each `/`: a program
      // reads the target it wrote, as it does natively.
      if (globalThis.process?.platform === 'win32' && !isAbsolute(target)) target = target.replaceAll('\\', '/');
      return give(new TextEncoder().encode(target), out, cap);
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
//
// A kernel launch does not wait for the GPU (`gpu.launch.1`): it is started, with a set of
// buffers of its own (kept, and used again by a later launch once it is given up), and its
// completion is an event of the OS's, which the scheduler's poll brings to the task waiting.
//
// A kernel reads the `Vec`s of its parameters from one buffer (`gpu.memory.2`): a launch's
// start is given their memory, a slice each, beside the parameters' bytes, and copies it, as
// it copies the parameters, one after another to the launch's buffer at `@binding(4)`
// (`packed`). The host reads no address from the parameters and knows no layout of theirs.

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
    // The buffers of an image the CPU drew, and their bind groups (a set, as a launch's).
    buffers: {},
    groups: new Map(),
    // The launches in flight or not yet given up, by number, and the sets of buffers free.
    launches: new Map(),
    nextLaunch: 1,
    free: [],
    // How many launches are in flight, and the most there have been at once.
    flying: 0,
    most: 0,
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

function gpuImports(ctx) {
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
  return { moddil_host_web_crypto: suspending(webCrypto) };
}
