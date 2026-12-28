# Standard mods

The **standard mods**, written in Moddil: `collections`, `text`, `net`, `serde` and the
rest of the catalogue ([`specs/stdlib.md`](../specs/stdlib.md)).

**Status:** M2 slices M2c to M2e: the mods the tour and Mandelbulb flight reach, each with its tests in its own `tests/`
project (so a mod that depends on one does not run them), run natively, on the MIR interpreter
and as WASM by `crates/moddil/tests/projects.rs`, one test for each project and runtime. A program names them as `moddil::<mod>` through the
umbrella mod [`moddil`](moddil/README.md), which re-exports them.

| Mod | What it has | Capabilities |
|---|---|---|
| [`collections`](collections/src/lib.moddil) | `Map` and `Set` over the `core` mod's hash maps, `Deque`, `RingBuffer`, `BinaryHeap`, the sorted `TreeMap` and `TreeSet`, the insertion-ordered `OrderedMap` and `OrderedSet`, `Interner` with typed `Symbol`s, and the persistent `PersistentList`, `PersistentVec`, `PersistentMap`, `PersistentSet`, and the sorted `PersistentTreeMap` and `PersistentTreeSet` | |
| [`alloc`](alloc/src/lib.moddil) | `Arena`, a bump allocator chaining blocks from the default one, with `reset`, or `Arena::bounded`, one block that then has no room; `Scratch`, an arena reset after each `scope`; both installed with `with Alloc = …` | `unsafe` |
| [`sync`](sync/src/lib.moddil) | `Mutex` (with a `Guard` view, and `with`), `RwLock`, `Condvar`, `Once` and `AtomicRc`, over `UnsafeCell` and atomics; a waiting task parks (`task.park.1`) | `unsafe` |
| [`prop`](prop/src/lib.moddil) | property tests (`test.property.1`): `Arbitrary` (values made from a type, and smaller ones to try: numbers, `bool`, `char`, text, `Vec`, `Option`, tuples; derived for structs and enums), `Gen`, `check` and `check_with` (a closure run for many values, a failing one made small, `Failed`), `assume` | |
| [`rand`](rand/src/lib.moddil) | the `Rand` effect (`below`, uniform by rejection; `pick`; `fill`), and `Seeded` (`seeded`), a ChaCha20 stream keyed by the seed; production's is `moddil::root::Entropy`, the OS's CSPRNG | `unsafe` |
| [`serde`](serde/src/lib.moddil) | `Serialize` and `Deserialize` with their derives (impl templates) for structs, enums of unit variants and, under `#[serde(tag = "type")]`, enums whose variants have fields, beside the tag with `content = "value"` (positional fields as a list) or with no tag, `untagged`; a field's or a variant's `#[serde(rename = "key")]` and a type's or a variant's `rename_all = "camelCase"`; a field's `omit_none`, `omit_empty` and `skip`, its `default = f` for a member a value lacks, and `serialize_with = f` and `deserialize_with = g` for a field written and read by functions; lists (`Vec<T>`), maps with text keys (`HashMap<String, V>`), `f64`, `DecodeError`, JSON | |
| [`net`](net/src/lib.moddil) | the `Net` effect, `Port`, `Url`, `Conn` (bytes, over a simulated link or an OS connection, whose `write` waits while the connection holds more than a megabyte its peer has not taken), `Listener` (a selectable `accept`), `Stream` (either kind of connection); [`tls`](net/src/tls.moddil): `TlsConn`, TLS 1.3 over a `Conn` by aws-lc's libssl (natively and on the MIR interpreter), the hybrid post-quantum X25519MLKEM768 first, servers' certificates checked against `Roots` (the OS's, or given), a server's `Identity`; [`http`](net/src/http.moddil): HTTP/1.1 over a `Stream`, `Router`, `Request`, `Response`, `serve_connection`, `post` with retries, to `http://` or `https://` | `os` |
| [`sim`](sim/src/lib.moddil) | `Sim`, nodes, seeded randomness, a simulated network (`drop_messages`, `partition` and `heal`), a disk for a node with a disk's faults (`SimDisk`: what is not synced is lost at `crash`, torn writes, a `sync` that lies, a size past which a write is `Full`, the nth call failing, and each call pending while the ready tasks run, so that a task cancelled meanwhile unwinds with it not made), and a node's clock, which can be wrong | `unsafe` |
| [`crypto`](crypto/src/lib.moddil) | SHA-2 and SHA-3 (at once, or in parts: `Sha256`, …), HMAC (verified in constant time), HKDF, `AesGcm` and `ChaCha20Poly1305`, `X25519PrivateKey` and `Ed25519SigningKey` with their public keys, `EcdsaSigningKey` (P-256, P-384; on Web Crypto too), `RsaSigningKey` (PKCS #1 v1.5, PSS), `MlKem768DecapsulationKey` and `MlDsa65SigningKey` (contexts, external μ) with theirs, keys raw, DER and PEM, private keys as `Secret`s, refusals as `CryptoError`: over aws-lc (`aws-lc`) natively and on the MIR interpreter, over Web Crypto as WASM (`if const target`), and for SHA-3 and ChaCha20-Poly1305, which it lacks, over `portable`: SHA-256, SHA-512, SHA-3, BLAKE3 and ChaCha20-Poly1305 in Moddil, which run everywhere, not audited, not constant-time but for the tag check; `hex` | `os` |
| [`aws-lc`](aws-lc/README.md) | aws-lc, AWS's C cryptography library, fetched pinned and built by its own CMake, with safe functions over it: SHA-2 and SHA-3 (at once, or in parts: `Hasher`), HMAC, HKDF, the AEADs AES-GCM and ChaCha20-Poly1305 (`AeadKey`), X25519, Ed25519, keys over `EVP_PKEY` (`PKey`, `RawPKey`: ECDSA P-256 and P-384, RSA, ML-KEM-768, ML-DSA-65; raw, DER and PEM), PEM in Moddil (`pem`, on every target), TLS 1.3 by libssl over memory BIOs (`tls`: `TlsConfig`, `Tls`, the OS's trusted roots through a shim), random bytes, constant-time comparison and `wipe`; native code and the MIR interpreter only | `unsafe` |
| [`num`](num/src/lib.moddil) | `BigInt` and `Rational` | |
| [`time`](time/src/lib.moddil) | `Date` (proleptic Gregorian), `TimeOfDay`, `DateTime` and `Timestamp`, with ISO 8601 and RFC 3339 text, and time zones: the IANA database compiled into the mod (`tools/zonedata.py`), POSIX TZ rules, and wall times both ways; `Instant - Instant` is a `Duration`, which converts to and from `int[ns]`; the `Time` effect (`now()`), handled by the root's `Clock`, by `Fixed` (one instant) and by `Virtual` (the run's own time, `skewed` ahead or behind) | |
| [`text`](text/src/lib.moddil) | `Graphemes` for `str`: `graphemes()`, `grapheme_count()` and `grapheme_bounds()`, Unicode's extended grapheme clusters (UAX #29) from Unicode 16.0's data, compiled into the mod (`tools/grapheme_data.py`) | |
| [`units`](units/src/lib.moddil) | units of measure: the SI's dimensions and units (`si`, with `degC`), `information` (bytes, `KiB`), `angle` (`deg`, `turn`), `currency` (each its own dimension) and `imperial` (`ft`, `lb`, `degF`); the language checks and erases them | |
| [`fs`](fs/src/lib.moddil) | the `Fs` effect: `File` (reading, `seek`, `read_at`), `Writer` (buffered writing, `seek`, `write_at`, `sync`; linear: closed or aborted on every path), `read`, `write`, `list`, `rename`, `create_dir_all`, `metadata` (kind, size, times, permissions; an open file's too), `set_times`, `set_read_only`, `set_mode` (by path or of an open file), `symlink`, `read_link`, `hard_link`, …, `FsError`; `Narrowed` handlers (a directory, reading only; the OS's confined beneath the directory, so no symbolic link leads out), and `MemFs`, a file system in memory, with symbolic and hard links; the OS's is `moddil::root::FsRoot` | `os` (closing the OS's file of a `File` dropped unclosed) |
| [`simd`](simd/src/lib.moddil) | slices `N` elements at a time in `Simd` lanes: `sum`, `dot`, `axpy`, `scale`, `add`, over the `Lane` types (`f32`, `f64`, `i32`, `int`), the same bits on every target | |
| [`regex`](regex/src/lib.moddil) | `Regex`: linear-time matching (a Pike VM), groups and named groups, `find_all`, `replace_all`; backreferences and lookaround refused | |
| [`reflect`](reflect/src/lib.moddil) | `Reflect` and `ReflectMut` with their derives (impl templates): a type's `TypeInfo`, its `pub` fields given to a `Visit` by kind, and set by name | |
| [`decimal`](decimal/src/lib.moddil) | `Fixed<S>` (the scale in the type) and `BigDecimal`, rounding by the prelude's `Round` | |
| [`runtime`](runtime/src/lib.moddil) | the root capabilities (`root`: `Args`, `Stdio`, `NetRoot`, `Entropy`, `Introspect` and its `tasks`, …), the terminal (`io`), the `Cpus` capability and the executors made from it (`cpus`), `serve_until_stopped` and `Signal` | `os` |
| [`gpu`](gpu/src/lib.moddil) | `Rgba8`, `Tile` (with `each`: a pixel per GPU thread), `Image`, the `Gpu` effect, the CPU `simulator()`, the root capability `GpuRoot` (WebGPU in a browser), `launch` (draws an image and reads it back) and `present` (shows it, with no copy back) | `os` |
| [`web`](web/src/lib.moddil) | the root capability `Window`: each animation frame's input (keys, mouse, wheel) and size | `os` |
| [`moddil`](moddil/src/lib.moddil) | the umbrella: every mod above, re-exported as `moddil::<mod>`, with `moddil::root` and `moddil::io` from `runtime` | |

`Vec`, `String` and the hash maps are in the prelude and the `core` mod
([`reference/2027/`](../reference/2027/README.md)).

## Layout and releases

- One directory per mod (`mods/collections/`, `mods/net/`, …), each a real mod with its own manifest.
- **`core-*` ships inside the toolchain** and changes only with editions. **Every other mod** is an
  ordinary dependency: released with a path-prefixed tag (`mods/net/v0.3.1`), reached through a vanity
  name (`moddil.com/net`), and subject to cooldowns and capability ceilings like any third-party mod
  ([`specs/stdlib.md`: Distribution and versioning](../specs/stdlib.md#distribution-and-versioning)).
- Standard mods follow the extra rules in [`specs/governance.md`: Standard mods](../specs/governance.md#standard-mods):
  RFCs for new mods, capability review, reproducible signed releases.
