# net

## What it is for

The network as an effect, `Net`: connections that carry bytes, listeners and URLs; TLS 1.3; and
HTTP/1.1, a server and a client.

## What it does not do

- It does not reach the OS's network itself: the root capability `NetRoot`, in `mods/runtime`,
  handles `Net`; `mods/sim` handles it with a simulated one.
- TLS is libssl's, through `mods/aws-lc`, so it runs natively and on the interpreter; as WASM,
  `https` is the host's `fetch`.

## Where to start reading

- `src/lib.moddil`: `Net`, `Conn`, `Listener`, `Stream` and `Url`.
- `src/http.moddil`: `Router`, `serve_connection`, `Client`.
- `src/tls.moddil`: `TlsConn`, `Roots` and `Identity`.

## What must stay true

- Code written over a `Stream` runs the same over a plain connection, a TLS one and a simulated one.
- A write waits while its connection holds more than its peer takes, so a slow peer bounds memory.
- A client is always given the `Roots` a server's certificate is checked against.

## How to check a change

- `python tools/ci.py quick` runs what a change here reaches; `cargo nextest run -p moddil-cli -E
  'test(/^net::/)'` runs `tests/` natively, in parallel, on the interpreter and as WASM.
- `tests/` runs on the simulated network, and `tls-tests/` runs TLS.
