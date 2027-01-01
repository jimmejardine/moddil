// In OPFS a path's parts are directories from the origin's root, which is both `/` and the
// working directory; `.` and `..` are resolved by the text. OPFS has no symbolic links, so
// `symlink` gives `NO_FS` (which `moddil/fs` reads as `Unsupported`, as its `MemFs`'s) and
// `read_link` of what is there `OTHER`; it keeps a file's time of modification only, no Unix
// mode, and nothing read-only. In a dedicated worker a file open for writing is written through
// a synchronous access handle, which OPFS gives one at a time (a second gives `DENIED`); in a
// page, through a writable stream, whose bytes reach the file when it is synced or closed.

import { FS, NO_TIME } from './fs-codes.mjs';

// The driver over OPFS: `root()` gives its root directory's handle; `sync`, whether files open
// for writing are written through synchronous access handles (in a dedicated worker).
export function opfsDriver({ root, sync }) {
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
