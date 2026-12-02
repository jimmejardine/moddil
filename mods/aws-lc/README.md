# aws-lc

[aws-lc](https://github.com/aws/aws-lc), AWS's cryptography library (a fork of BoringSSL,
FIPS 140-3 validated), as a Moddil mod: the C library and safe functions over it.
`moddil.com/crypto` builds its typed API on these.

- **The C library** is not in the repository. The manifest's `[c.fetch]` pins a release archive
  by its SHA-256, and `[c.cmake]` builds it with aws-lc's own `CMakeLists.txt`, without assembly
  (`OPENSSL_NO_ASM`), so CMake and a C compiler are all it needs ([`ffi.c.1`](../../reference/2027/interop.md)).
  It is fetched and built into moddil's cache the first time a program calls it, once per
  machine; a program that never calls it does not fetch it.
- **The functions** take and give slices and `Vec`s, never aws-lc's pointers: `digest` (SHA-224
  to SHA-512, SHA3-256 to SHA3-512) and `Hasher` (the same, fed in parts), `hmac`, `hkdf`,
  `AeadKey` (AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, freed and wiped when dropped), X25519
  (`x25519_keypair`, `x25519_public`, `x25519`) and Ed25519 (`ed25519_keypair`,
  `ed25519_from_seed`, `ed25519_sign`, `ed25519_verify`), `random`, `constant_time_eq` and `wipe`.
  What aws-lc refuses is `fail(AwsLcError)`.
- **Where it runs:** natively and on the MIR interpreter. C does not run as WASM or on the
  reference interpreter.

Its tests ([`tests/`](tests/src/lib.moddil)) check each function against published vectors.
