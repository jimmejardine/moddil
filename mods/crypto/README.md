# crypto

## What it is for

Cryptography with typed keys: hashes, HMAC, HKDF, AEADs, key agreement, signatures, ML-KEM and
ML-DSA.

## What it does not do

- It implements little itself: natively it is `mods/aws-lc`, and as WASM the host's Web Crypto.
- `portable` is not audited, and only its tag check is constant-time.

## Where to start reading

- `src/lib.moddil`: the API, and which implementation each target has.
- `src/key.moddil` and `src/asn1.moddil`: keys as bytes, DER and PEM.
- `src/web.moddil`: Web Crypto.
- `src/portable.moddil`: what is written in Moddil, for where the others lack it.

## What must stay true

- A private key is a `Secret`, wiped when dropped.
- A tag is compared in constant time.
- What is refused is `fail(CryptoError)`, the same on every target.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^crypto::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
- Three projects test it: `tests/`, `api-tests/` (each key and algorithm, with Wycheproof's cases),
  and `vectors/` (published answers).
