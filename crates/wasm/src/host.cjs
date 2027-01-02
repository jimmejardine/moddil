// moddil-wasm's test host: runs programs' modules, one after another, with the shared core
// (`core.mjs`, beside it), in a worker thread whose stack is deep enough for the calls a run may
// make, as the Rust side says. The runtime and the shim are compiled once; each program has its
// own instances of them and its own memory and table, so nothing of one program is there for
// the next.
//
// The exchange. The host reads a command a line from standard input and answers a JSON object a
// line. The values a run gives are shown by the Rust side, from their bytes: it says which are
// shown from their own bytes alone, and the host sends those bytes without being asked, so a
// run of such values is one command and one answer; for the others it waits and answers reads.
// Bytes are in hex; `-` is a field left out.
//   load l seed sites hex
//                  the next program, in place of the last: its layout `l` (`pages`, `table`,
//                  `out`, `err`, `record`, `words`, `data_from`, `data_to`, `site_count`,
//                  `sites`, `strings`, `tasks`, with commas between), the hash seed of its
//                  runs, the observations shown from their own bytes (`site:bytes`, with commas
//                  between) and its module's bytes: {"s": 0}
//   run k n        entry k's trampoline: {"s": status}. With `n`, its result is shown from its
//                  own `n` bytes: if it returns, the answer is those bytes and `drop k`'s,
//                  {"v": bytes, "s": status, "n": live}
//   main k n args  as `run k n`, as `main`, with the OS and the program's arguments (a JSON
//                  array); while it runs, `signal n` lines are signals for it (`os.1`), and
//                  each {"in": 1} it sends asks for more of standard input, answered with a
//                  line `stdin bytes`, or `stdin end` (`os.stdio.3`), unless {"in": 0} says
//                  it is wanted no more; {"sig": 1} says the run watches for signals, so
//                  a `stop` line on the Rust side's standard input is one
//   drop k         entry k's drop of its result: {"s": status}, and with status 0 how many
//                  allocations are not freed, {"s": 0, "n": live}
//   release        lets go of the suppressed errors a record gave: {"s": 0}
//   read a n       n bytes of memory from a: {"hex": bytes}
//   go             (while an observation waits) the run goes on
//   quit           the host ends
// An answer with a status other than 0 has what the run recorded too, {"w": "word,word,..."}
// (`moddil_wasm_record`); if the engine stopped the run, the answer is {"crash": why}.
// An observation, while a run goes on, is {"o": site, "a": address, "v": bytes} for a site
// `load` listed, and the run goes on; for any other it is {"o": site, "a": address}, and the
// host answers reads until `go`. What a run writes to standard output and standard error is
// {"p": bytes} and {"e": bytes}, which the Rust side writes to its own, in their order
// (`os.stdio.1`): standard output's at each line if `MODDIL_STDOUT_LINES` is set (the Rust
// side's is a terminal), a block at a time otherwise. It starts with {"ready": 1, "jspi": 0 or
// 1}, or {"fatal": why}.
//
// Usage: node host.cjs runtime.wasm shim.wasm
'use strict';
const fs = require('fs');
const path = require('path');
const { pathToFileURL } = require('url');
const { Worker, isMainThread, parentPort, workerData } = require('worker_threads');

if (isMainThread) {
  // A task's stack (JSPI's, each promising call's) as deep as a run's calls may go: fixed at
  // about 1 MB, it would overflow before the interpreter's limit. Growable, it grows up to the
  // stack size (in KiB), within the worker's. Set before the worker's isolate exists, and only
  // with JSPI: a Node without it does not know the flag, and says so on standard error.
  const v8 = require('v8');
  if (typeof WebAssembly.Suspending === 'function') {
    v8.setFlagsFromString('--experimental-wasm-growable-stacks');
  }
  v8.setFlagsFromString('--stack-size=200000');
  const w = new Worker(__filename, {
    workerData: process.argv.slice(2),
    resourceLimits: { stackSizeMb: 256 },
    stdin: false,
    stdout: false,
    stderr: false,
  });
  w.on('error', (err) => {
    fs.writeSync(1, JSON.stringify({ fatal: String(err) }) + '\n');
    process.exit(1);
  });
  w.on('exit', (code) => process.exit(code));
  w.on('message', (m) => process.exit(m.exit ?? 0));
} else {
  // All of `text` to standard output. A pipe that does not block takes what it has room for, or
  // nothing (`EAGAIN`) until its reader has read: a line cut short runs into the next, and
  // both are lost.
  const pause = new Int32Array(new SharedArrayBuffer(4));
  const whole = (text) => {
    const b = Buffer.from(text, 'utf8');
    let at = 0;
    while (at < b.length) {
      try {
        at += fs.writeSync(1, b, at, b.length - at);
      } catch (e) {
        if (e.code !== 'EAGAIN') throw e;
        Atomics.wait(pause, 0, 0, 1);
      }
    }
  };

  // An answer nobody reads (the Rust side has ended) ends the host, quietly: the main thread
  // ends the process while this one waits.
  const say = (o) => {
    try {
      whole(JSON.stringify(o) + '\n');
    } catch (e) {
      if (e.code !== 'EPIPE' && e.code !== 'EOF') throw e;
      parentPort.postMessage({ exit: 0 });
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0);
    }
  };
  // The main thread ends the process: a read of standard input this thread has pending would
  // keep it from ending.
  const quit = () => parentPort.postMessage({ exit: 0 });

  // Standard input, a line at a time.
  let pending = '';
  const buf = Buffer.alloc(1 << 16);
  const line = () => {
    for (;;) {
      const nl = pending.indexOf('\n');
      if (nl >= 0) {
        const l = pending.slice(0, nl).trim();
        pending = pending.slice(nl + 1);
        return l;
      }
      let n;
      try {
        n = fs.readSync(0, buf, 0, buf.length, null);
      } catch (e) {
        if (e.code === 'EAGAIN') continue;
        if (e.code === 'EOF') return 'quit';
        throw e;
      }
      if (n === 0) return 'quit';
      pending += buf.toString('utf8', 0, n);
    }
  };

  // Once a run of `main` has begun, standard input is read without blocking, so the run's
  // sockets go on: its lines queue here, and `signal n` lines go to the run.
  let lines = null;
  let waiting = null;
  // The run of `main`'s standard input is the Rust side's (`os.stdio.3`): asked for with
  // {"in": 1} each time the run has taken what it was given, and answered with a `stdin` line.
  let stdinWaiting = null;
  const stdin = {
    read: () =>
      new Promise((r) => {
        stdinWaiting = r;
        say({ in: 1 });
      }),
    close: () => {
      if (stdinWaiting) say({ in: 0 });
      stdinWaiting = null;
    },
  };
  // The program loaded, once one is; where its entries' results are; and the observations
  // shown from their own bytes, each site's count of them.
  let p = null;
  let out = 0;
  let inPlace = new Map();
  const readAsync = () => {
    lines = [];
    let partial = pending;
    pending = '';
    // A buffer of its own: the synchronous `line` reads into `buf`.
    const abuf = Buffer.alloc(1 << 16);
    const more = () =>
      fs.read(0, abuf, 0, abuf.length, null, (e, n) => {
        if (e || n === 0) {
          lines.push('quit');
        } else {
          partial += abuf.toString('utf8', 0, n);
          let nl;
          while ((nl = partial.indexOf('\n')) >= 0) {
            lines.push(partial.slice(0, nl).trim());
            partial = partial.slice(nl + 1);
          }
          more();
        }
        for (;;) {
          const i = lines.findIndex((l) => l.startsWith('signal '));
          if (i < 0) break;
          const [, n] = lines.splice(i, 1)[0].split(' ');
          if (p) p.signal(Number(n));
        }
        for (;;) {
          const i = lines.findIndex((l) => l.startsWith('stdin '));
          if (i < 0) break;
          const [, hex] = lines.splice(i, 1)[0].split(' ');
          const w = stdinWaiting;
          stdinWaiting = null;
          if (w) w(hex === 'end' ? null : new Uint8Array(Buffer.from(hex, 'hex')));
        }
        if (waiting && lines.length > 0) {
          const w = waiting;
          waiting = null;
          w(lines.shift());
        }
      });
    more();
  };
  const nextLine = async () => {
    if (!lines) return line();
    if (lines.length > 0) return lines.shift();
    return new Promise((r) => {
      waiting = r;
    });
  };

  (async () => {
    const [rtPath, shimPath] = workerData;
    const core = await import(pathToFileURL(path.join(__dirname, 'core.mjs')).href);
    const runtime = await WebAssembly.compile(fs.readFileSync(rtPath));
    const shim = await WebAssembly.compile(fs.readFileSync(shimPath));
    const hex = (a, n) => Buffer.from(p.bytes(Number(a), Number(n))).toString('hex');
    // Answers reads while an observation waits, until `go`. Once a run of `main` reads standard
    // input without blocking (a failed `assert` in it shows its parts), the lines come from
    // that queue, and the observation is a promise the program waits for (JSPI): one reader
    // of standard input at a time.
    const answer = (l) => {
      const [cmd, a, b] = l.split(' ');
      if (cmd === 'go') return true;
      if (cmd === 'quit') {
        quit();
        return true;
      }
      if (cmd === 'read') say({ hex: hex(a, b) });
      else say({ fatal: 'an unknown command while observing: ' + cmd });
      return false;
    };
    const observe = (site, addr) => {
      const n = inPlace.get(site);
      if (n !== undefined) {
        say({ o: site, a: addr, v: hex(addr, n) });
        return;
      }
      say({ o: site, a: addr });
      if (!lines) {
        while (!answer(line()));
        return;
      }
      return (async () => {
        while (!answer(await nextLine()));
      })();
    };
    // Through the Rust side, as what the run writes to standard error is, so that it comes
    // after what the run wrote to standard output before it.
    const log = (level, text) => say({ e: Buffer.from(`[${level}] ${text}\n`, 'utf8').toString('hex') });
    // Loads the program of module `module` (its bytes in hex), laid out as `layout` says:
    // instantiated afresh, with a memory and a table of its own, its runs' hash seed `seed`
    // and its observations `sites` shown from their own bytes.
    const load = async (layout, seed, sites, module) => {
      const [pages, table, result, err, record, words, dataFrom, dataTo, siteCount, siteTable, strings, tasks] =
        layout.split(',').map(Number);
      out = result;
      inPlace = new Map(
        sites === '-' ? [] : sites.split(',').map((s) => s.split(':').map(Number)),
      );
      p = await core.instantiate({
        runtime,
        shim,
        program: Buffer.from(module, 'hex'),
        layout: {
          pages,
          table,
          out,
          err,
          record,
          words,
          dataFrom,
          dataTo,
          siteCount,
          sites: siteTable,
          strings,
          tasks: tasks === 1,
        },
        observe,
        log,
        stdout: (text) => say({ p: Buffer.from(text, 'utf8').toString('hex') }),
        stderr: (text) => say({ e: Buffer.from(text, 'utf8').toString('hex') }),
        lines: !!process.env.MODDIL_STDOUT_LINES,
        stdin,
        signals: () => say({ sig: 1 }),
        // Every entry a promising call, so an observation may wait for its host (`observe`).
        promisingAlways: true,
      });
      // The seed is the instance's, so each load starts without one.
      if (seed !== '-') p.hashSeed(seed);
    };
    // Drops entry `k`'s result: the status, and how many allocations are then not freed.
    const drop = async (k) => {
      const s = await p.drop(k);
      return s === 0 ? { s, n: p.live() } : { s };
    };
    // Runs entry `k` as `entry` does: the status, or, if it returns a result shown from its
    // own `n` bytes, those and how its drop went.
    const run = async (k, n, entry) => {
      const s = await entry();
      if (s !== 0 || n === '-') return { s };
      const v = hex(out, n);
      return { v, ...(await drop(k)) };
    };
    // Answers how a run or a drop `ending` ended: with what was recorded, unless all is well.
    const end = async (ending) => {
      let o;
      try {
        o = await ending();
      } catch (e) {
        say({ crash: String(e) });
        return;
      }
      if (o.s !== 0) o.w = p.record().join(',');
      say(o);
    };
    say({ ready: 1, jspi: core.jspi ? 1 : 0 });
    for (;;) {
      const l = await nextLine();
      const [cmd, a, b, c, d] = l.split(' ');
      const k = Number(a);
      if (cmd === 'quit') return quit();
      if (cmd === 'load') {
        await load(a, b, c, d);
        say({ s: 0 });
      } else if (cmd === 'read') {
        say({ hex: hex(a, b) });
      } else if (cmd === 'release') {
        p.release();
        say({ s: 0 });
      } else if (cmd === 'settings') {
        for (const n of a.split(',')) p.testSetting(n);
      } else if (cmd === 'seed') {
        p.seed(a);
      } else if (cmd === 'run') {
        await end(() => run(k, b, () => p.run(k)));
      } else if (cmd === 'main') {
        const args = JSON.parse(l.split(' ').slice(3).join(' ') || '[]');
        if (!lines) readAsync();
        await end(() => run(k, b, () => p.runMain(k, args)));
      } else if (cmd === 'drop') {
        await end(() => drop(k));
      } else if (cmd === 'signal') {
        p.signal(k);
      } else {
        say({ fatal: 'an unknown command: ' + cmd });
      }
    }
  })().catch((e) => {
    say({ fatal: String(e) });
    process.exit(1);
  });
}
