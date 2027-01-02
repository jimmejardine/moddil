# aws-lc

## What it is for

[aws-lc](https://github.com/aws/aws-lc), AWS's audited cryptography library (a fork of BoringSSL),
as a Moddil mod: the C library, and safe functions over it.

## What it does not do

- It has no typed keys: `moddil.com/crypto` builds its API on these functions.
- It does not run as WASM, where no C does: only `pem`, which is written in Moddil.
- It opens no connection: `moddil.com/net` runs its TLS over one.

## Where to start reading

- `src/lib.moddil`: the errors, the AEADs, HMAC, HKDF and random bytes.
- `src/hash.moddil`, `src/curve25519.moddil` and `src/pkey.moddil`: digests, X25519 and Ed25519, and
  the keys aws-lc holds.
- `src/tls.moddil`, with the shims `c/tls.c` and `c/roots.c`: TLS, and the OS's trusted roots.

## What must stay true

- The library is pinned by its SHA-256 in `moddil.toml`, and built by its own `CMakeLists.txt`.
- No function takes or gives a pointer of aws-lc's: slices, `Vec`s, and handles that free what they
  hold when dropped.
- A call aws-lc refuses is `fail(AwsLcError)`: no result of C's is left unlooked at.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^aws_lc::/)'` runs `tests/`, which hold each function to published vectors.
- `mods/crypto` and `mods/net` are built on it: run their tests too.

## In more detail

- **The C library** is not in the repository. The manifest's `aws-lc` part (`[[c]]`) pins a release
  archive by its SHA-256 and builds it with aws-lc's own `CMakeLists.txt`, with its assembly,
  which the release carries generated: CMake, a C compiler and, on Windows, NASM are all it needs
  ([`ffi.c.1`](../../reference/2027/interop.md)).
  It is fetched and built into moddil's cache the first time a program calls it, once per
  machine; a program that never calls it does not fetch it.
- **The functions** take and give slices and `Vec`s, never aws-lc's pointers: `digest` (SHA-224
  to SHA-512, SHA3-256 to SHA3-512) and `Hasher` (the same, fed in parts), `hmac`, `hkdf`,
  `AeadKey` (AES-128-GCM, AES-256-GCM and ChaCha20-Poly1305, freed and wiped when dropped), X25519
  (`x25519_keypair`, `x25519_public`, `x25519`) and Ed25519 (`ed25519_keypair`,
  `ed25519_from_seed`, `ed25519_sign`, `ed25519_verify`), `random`, `constant_time_eq` and `wipe`.
  What aws-lc refuses is `fail(AwsLcError)`.
- **Keys** ([`pkey.moddil`](src/pkey.moddil)) are aws-lc's `EVP_PKEY`s, of a `KeyKind`: ECDSA over
  P-256 and P-384, RSA (of 2048 bits or more), ML-KEM-768 and ML-DSA-65. `RawPKey` makes them
  (`generate`, `generate_rsa` of 2048, 3072 or 4096 bits, `from_seed` for ML-KEM's and ML-DSA's
  seeds), reads and writes them raw (`from_public`, `from_private`, `public_bytes`, `private_bytes`,
  `seed`), as DER and as PEM (SPKI for public keys, PKCS #8 for private ones, version 1 or 2,
  through a memory `BIO` that copies), signs and verifies by a `Scheme` (ECDSA in DER, RSA's PKCS #1
  v1.5 and PSS, ML-DSA, also under a context and of an external μ: `sign_with_context`, `sign_mu`),
  and encapsulates and decapsulates. `ecdsa_der` and `ecdsa_fixed` turn an ECDSA signature between
  DER and r‖s. A `PKey` frees its key when dropped; a `RawPKey` is freed by its owner (`free`), so a
  type that also compiles to WASM, where no C runs, can hold one.
- **PEM** ([`pem.moddil`](src/pem.moddil), RFC 7468) is written in Moddil, not by aws-lc's C:
  `pem::encode` and `pem::decode` run on every target, WASM included, where `moddil.com/crypto`
  uses them.
- **TLS** ([`tls.moddil`](src/tls.moddil)) is libssl's TLS 1.3 (and 1.2, with forward secrecy
  and an AEAD only, where a context allows it) with no IO of its own: a `Tls`
  connection keeps its records in two memory `BIO`s, so its owner `put`s what the peer sent and
  `take`s what to send it, and each step (`handshake`, `read`, `write`, `shutdown`) says whether it
  is done, wants more from the peer, or failed and why. A `TlsConfig` is a client's trusted roots
  (DER, and the OS's) or a server's chain and key; the key exchanges offered are X25519MLKEM768,
  X25519, P-256 and P-384. Either may name the protocols spoken over it (ALPN) and present a
  certificate, and a server may ask clients for one; a connection says which protocol was
  agreed, whether it resumed, and whose certificate the peer presented. A server's context may
  present another chain to a client that asks for another name (SNI; a connection says which
  name), and each chain may be replaced while it serves. A client's context keeps the sessions
  servers give it, each under a name its maker gives (the host, or the host and port; 64 names'
  unless it says), and its next connection of that name resumes one; a server's resumes those
  it gave. The OS's roots come from a shim of ours
  ([`c/roots.c`](c/roots.c)): Windows's certificate store through CryptoAPI, else the OS's
  bundle file (`SSL_CERT_FILE` first), read once a process and shared by every context. What
  aws-lc calls back for is a shim too ([`c/tls.c`](c/tls.c)): a server's choice of protocol
  and of what it presents, and a client's sessions. `moddil.com/net`'s `TlsConn` runs one over a connection.
- **Where it runs:** natively and on the MIR interpreter (PEM everywhere). C does not run as
  WASM.

Its tests ([`tests/`](tests/src/lib.moddil)) check each function against published vectors, and
each kind of key made, written and read back ([`pkey.moddil`](tests/src/pkey.moddil)).
