// The OS a run of `main` has (`core::os`, `os.1`): Node's `net` module, where there is one.
// Handles are numbers; what arrives is queued as events, which the runtime's scheduler polls
// for when no task is ready, suspending (JSPI) until one comes or its next timer is due.

import { suspending } from './engine.mjs';
import { termSocket } from './stdio.mjs';

// How many bytes a connection may hold unsent before a program that writes to it waits
// (`core::os::WRITE_BOUND`).
const WRITE_BOUND = 1 << 20;

// How many bytes a connection holds untaken before its socket is left unread, until the program
// has taken all but half that.
const READ_BOUND = 1 << 20;

// One more event of kind `kind` for the run of `main`, which is woken if it waits for one.
export function osEvent(os, kind, a, b) {
  os.events.push([kind, a, b]);
  if (os.wake) {
    const w = os.wake;
    os.wake = null;
    w();
  }
}

// Resolves once each of `sockets`, ended by the program, has given the OS what it held, or has
// failed, or its peer has taken nothing for ten seconds.
export async function sent(sockets) {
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

export function osImports(ctx) {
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
