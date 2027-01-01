// Web Crypto (`os.web.1`): operation `op` on the bytes `a`, `b` and `c`, its result written to
// `out`; the bytes written, or -1 if it refused. Keys arrive as raw bytes: an Ed25519 or X25519
// private key is imported as PKCS #8 (its fixed prefix, then the 32 bytes), and a public key
// read back from the JWK its private key exports.

import { suspending } from './engine.mjs';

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

export function cryptoImports(ctx) {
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
