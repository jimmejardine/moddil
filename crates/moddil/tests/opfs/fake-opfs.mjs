// An origin-private file system in memory, as a browser's `navigator.storage.getDirectory()`
// gives one, for Node: what `tests/web.rs` runs `opfs.mjs`'s OPFS driver against. It has what
// the driver uses, and no `move`, so a rename copies.

const fail = (name) => new DOMException(name, name);

class FileHandle {
  kind = 'file';
  constructor(name) {
    this.name = name;
    this.bytes = new Uint8Array(0);
    this.modified = Date.now();
    this.locked = false;
  }
  async getFile() {
    return new File([this.bytes.slice()], this.name, { lastModified: this.modified });
  }
  async createWritable({ keepExistingData = false } = {}) {
    if (this.locked) throw fail('NoModificationAllowedError');
    const f = this;
    let swap = keepExistingData ? this.bytes.slice() : new Uint8Array(0);
    return {
      async write(chunk) {
        const at = chunk?.type === 'write' ? (chunk.position ?? swap.length) : swap.length;
        const data = new Uint8Array(chunk?.type === 'write' ? chunk.data : chunk);
        if (at + data.length > swap.length) {
          const n = new Uint8Array(at + data.length);
          n.set(swap);
          swap = n;
        }
        swap.set(data, at);
      },
      async close() {
        f.bytes = swap;
        f.modified = Date.now();
      },
    };
  }
  async createSyncAccessHandle() {
    if (this.locked) throw fail('NoModificationAllowedError');
    this.locked = true;
    const f = this;
    return {
      read(buf, { at = 0 } = {}) {
        const got = f.bytes.subarray(at, at + buf.length);
        buf.set(got);
        return got.length;
      },
      write(buf, { at = 0 } = {}) {
        if (at + buf.length > f.bytes.length) {
          const n = new Uint8Array(at + buf.length);
          n.set(f.bytes);
          f.bytes = n;
        }
        f.bytes.set(buf, at);
        f.modified = Date.now();
        return buf.length;
      },
      truncate(n) {
        const b = new Uint8Array(n);
        b.set(f.bytes.subarray(0, n));
        f.bytes = b;
      },
      getSize: () => f.bytes.length,
      flush() {},
      close() {
        f.locked = false;
      },
    };
  }
}

class DirHandle {
  kind = 'directory';
  constructor(name) {
    this.name = name;
    this.children = new Map();
  }
  get(name, create, Kind) {
    const c = this.children.get(name);
    if (c) {
      if (!(c instanceof Kind)) throw fail('TypeMismatchError');
      return c;
    }
    if (!create) throw fail('NotFoundError');
    const made = new Kind(name);
    this.children.set(name, made);
    return made;
  }
  async getDirectoryHandle(name, { create = false } = {}) {
    return this.get(name, create, DirHandle);
  }
  async getFileHandle(name, { create = false } = {}) {
    return this.get(name, create, FileHandle);
  }
  async removeEntry(name) {
    const c = this.children.get(name);
    if (!c) throw fail('NotFoundError');
    if (c instanceof DirHandle && c.children.size > 0) throw fail('InvalidModificationError');
    this.children.delete(name);
  }
  async *keys() {
    yield* [...this.children.keys()];
  }
}

export const root = new DirHandle('');

/** Each file's path and text, and each directory's path with a `/`. */
export function tree(d = root, at = '') {
  const out = {};
  for (const [name, c] of d.children) {
    if (c instanceof DirHandle) {
      out[at + name + '/'] = '';
      Object.assign(out, tree(c, at + name + '/'));
    } else out[at + name] = new TextDecoder().decode(c.bytes);
  }
  return out;
}
