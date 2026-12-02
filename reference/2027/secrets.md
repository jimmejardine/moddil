# Secrets

A credential, a key or a token, held so that it is not shown, not copied by accident, not compared
by a timing that gives it away, and not left in memory after its use ([`specs/security.md`: Secret
handling](../../specs/security.md#secret-handling)). `Secret<T>`, `Zeroize` and `ConstantTimeEq`
are the prelude's, written in Moddil ([source](prelude/secrets.moddil)).

**secret.1** `Secret::new(value)` keeps `value` secret, for a `T` that implements `Zeroize`. Its
value is in memory of its own: moving the secret moves no copy of it. `s.expose()` gives a borrow
of the value and `s.expose_mut()` a mutable one, names to search a program for. A `Secret` is
never `Copy`: using it again after moving it is an error (E0303). Cloning one, for a `T` that is
`Clone`, is explicit and gives another secret.

**secret.debug.1** A secret has no `Display` (showing one with `{s}` is E0402), and its `Debug`
shows `Secret(<redacted>)`, so a struct deriving `Debug` shows a `Secret` field as redacted. A
`client` component never receives one (**dist.trust.2**).

**secret.zero.1** `Zeroize`'s `x.zeroize()` wipes a value in place, with writes compiled code keeps
(`core::ptr::write_volatile`, **core.ptr.3**): the integers and `bool` become zero, an array has
each element wiped, a `Vec` each element and then none, and a `String` every byte it has room for
and then none. A `Secret` wipes its value when it is dropped, and `s.zeroize()` wipes it earlier,
leaving it empty or zero, to keep a secret no longer than it is needed. What is not wiped: where
the value was before `Secret::new` took it, a `Vec`'s memory past its length, and the buffers a
`String` or a `Vec` grew out of; a program gives them their room first. Nor does a trap wipe
anything: the run ends without dropping its values (**trap.1**), so a program that must not leave a
secret in a process that traps keeps it in a process of its own, or wipes it as soon as it is done
with it.

**secret.eq.1** `ConstantTimeEq`'s `a.ct_eq(b)`, on byte slices and arrays, a `Vec<u8>` and a
`String`, compares every byte whatever the first difference, with no branch on them; different
lengths are unequal at once (a length is not secret). `==` on two secrets is their values'
`ct_eq`.
