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

import { suspending } from './engine.mjs';
import { FS, NO_TIME } from './fs-codes.mjs';
import { opfsDriver } from './opfs.mjs';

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

export function fsImports(ctx, opfs) {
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
