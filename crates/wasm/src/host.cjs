// moddil-wasm's test host: runs programs' modules, one after another, with the shared core
// (`core.mjs`, beside it), in a worker thread whose stack is deep enough for the calls a run may
// make, as the Rust side says. The runtime and the shim are compiled once; each program has its
// own instances of them and its own memory and table, so nothing of one program is there for
// the next. It reads a command a line from standard input and answers a JSON object a line:
//   load l hex     the next program, in place of the last: its layout `l` (`pages`, `table`,
//                  `out`, `err`, `record`, `words`, `data_from`, `data_to`, `site_count`,
//                  `sites`, `strings`, `tasks`, with commas between) and its module's bytes
//                  in hex: {"s": 0}
//   run k          entry k's trampoline: {"s": status}, or {"crash": why}
//   main k args    entry k, `main`, with the OS and the program's arguments (a JSON array):
//                  {"s": status}; while it runs, `signal n` lines are signals for it (`os.1`)
//   drop k         entry k's drop of its result: {"s": status}, or {"crash": why}
//   live           how many allocations are not freed: {"n": n}
//   hashseed n     the run's hash seed is n: {"s": 0}
//   record         what the run recorded: {"w": "word,word,..."}
//   release        lets go of the suppressed errors the record gave: {"s": 0}
//   read a n       n bytes of memory from a: {"hex": "..."}
//   go             (while an observation waits) the run goes on
//   quit           the host ends
// An observation, while a run goes on, is {"o": site, "a": address}; the host then answers
// commands (reads) until `go`. It starts with {"ready": 1, "jspi": 0 or 1}, or {"fatal": why}.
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
  const say = (o) => fs.writeSync(1, JSON.stringify(o) + '\n');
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
  // The program loaded, once one is.
  let p = null;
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
      say({ o: site, a: addr });
      if (!lines) {
        while (!answer(line()));
        return;
      }
      return (async () => {
        while (!answer(await nextLine()));
      })();
    };
    const log = (level, text) => fs.writeSync(2, `[${level}] ${text}\n`);
    // The program of module `module` (its bytes in hex), laid out as `layout` says: instantiated
    // afresh, with a memory and a table of its own.
    const load = (layout, module) => {
      const [pages, table, out, err, record, words, dataFrom, dataTo, siteCount, sites, strings, tasks] =
        layout.split(',').map(Number);
      return core.instantiate({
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
          sites,
          strings,
          tasks: tasks === 1,
        },
        observe,
        log,
        // Every entry a promising call, so an observation may wait for its host (`observe`).
        promisingAlways: true,
      });
    };
    say({ ready: 1, jspi: core.jspi ? 1 : 0 });
    for (;;) {
      const l = await nextLine();
      const [cmd, a, b] = l.split(' ');
      if (cmd === 'quit') return quit();
      if (cmd === 'load') {
        p = await load(a, b);
        say({ s: 0 });
      } else if (cmd === 'read') {
        say({ hex: hex(a, b) });
      } else if (cmd === 'live') {
        say({ n: p.live() });
      } else if (cmd === 'hashseed') {
        p.hashSeed(a);
        say({ s: 0 });
      } else if (cmd === 'record') {
        say({ w: p.record().join(',') });
      } else if (cmd === 'release') {
        p.release();
        say({ s: 0 });
      } else if (cmd === 'main') {
        const args = JSON.parse(l.split(' ').slice(2).join(' ') || '[]');
        // Without JSPI an observation cannot wait for a promise: it reads its answers as it
        // always has, and `main` runs to its end before a line is read again.
        if (!lines && core.jspi) readAsync();
        try {
          say({ s: await p.runMain(Number(a), args) });
        } catch (e) {
          say({ crash: String(e) });
        }
      } else if (cmd === 'signal') {
        p.signal(Number(a));
      } else if (cmd === 'run' || cmd === 'drop') {
        try {
          const s = cmd === 'run' ? await p.run(Number(a)) : await p.drop(Number(a));
          say({ s });
        } catch (e) {
          say({ crash: String(e) });
        }
      } else {
        say({ fatal: 'an unknown command: ' + cmd });
      }
    }
  })().catch((e) => {
    say({ fatal: String(e) });
    process.exit(1);
  });
}
