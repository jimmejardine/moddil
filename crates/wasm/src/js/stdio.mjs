// Standard output and standard error (`os.stdio.1`, `os.stdio.2`). What the program writes to
// standard output is held, and written when there is a block of it, at each line if it goes to
// a terminal (or a console, or the host asked), when it is flushed, at the end of the run,
// and before anything is written to standard error, so the two keep their order. In Node it
// is written to the descriptor, before the call returns; in a page, to the console, a line a
// call. Standard output that takes no more ends a Node process with 74 (`EX_IOERR`), quietly
// if its reader is gone.

const OUT_BLOCK = 1 << 16;
const OUT_GONE = 74;

export function standardOutput(ctx, stdout, stderr, byLine) {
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
export function nodeStdin() {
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
export function termSocket(ctx) {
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
