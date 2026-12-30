# Effects

```rust
trait Time {
    fn now(&self) -> int;
}

struct Clock { t: int }
impl Time for Clock {
    fn now(&self) -> int { self.t }
}

fn deadline(after: int) -> int with time: Time {   // calls it, so names it
    time.now() + after
}

fn schedule() -> int { deadline(5) * 2 }           // needs `Time` too, inferred

pub fn plan() -> int with Time { schedule() }      // `pub`: written out

let clock = Clock { t: 10 };
with Time = clock {                                // installs a handler for the block
    plan()                                         // 30
}
```

An **effect** is something a function needs from whoever calls it, found by its type rather than
passed as an argument: a trait whose handler the caller installs, or **context data**, a value of a
struct or enum of the program.

**eff.1** An effect is listed after `with` in a function's signature, with its errors
([Errors](errors.md)): `with time: Time, Config, fail(E)`. It is a trait, or a struct or enum of the
program without type parameters (E0601). A trait is an effect if it can be used as `dyn`
([Types](types.md)), each of its methods, its supertraits' included, takes `&self`, and it has at
least one (E0601). An effect is listed once (E0606).

**eff.name.1** `with time: Time` names the effect for the body: `time` is a `&dyn Time`, a borrow
of the handler. Context data is read-only, so its name is a shared borrow: `with config: &Config`
(E0601). `with Time`, with no name, only says the function needs it. A name is a parameter's, and
is not declared twice (E0104).

**eff.with.1** `with E = h, … { block }` evaluates each handler `h` in order, then runs the block
with them installed, and has the block's value. A handler for a trait is a value of a type that
implements it, or a borrow of one, or a `dyn` borrow of a subtrait (E0402); for context data, a
value of its type or a borrow of one (E0201). A handler that is a value is dropped when the block
ends ([Ownership](ownership.md)). A `with` gives an effect one handler (E0606); a struct
expression as a handler is written in parentheses, as after `if`.

**eff.need.1** A call needs the effects of the function it calls, with the call's type arguments
(`Store<T>` needs `Store<User>` for `T = User`). Each need is met by the innermost `with` around
the call that installs exactly that effect, or else by the calling function's own: never by a
handler of a subtrait or a supertrait.

**eff.infer.1** A private or `pub(mod)` function's effects are inferred, across the modules of its
mod ([Modules](modules.md)): those it lists, and those its body needs and does not meet. So are its
errors: those it lists, and those that reach the end of its body. A `pub` function's are written
out, and a need it does not list is an error (E0603), as is an error
it does not list (E0502); so are a trait's method's and its impls' methods', and every function's
of the prelude, which a program names as it does a dependency's `pub` ones. Effects that grow
without end (a generic function calling itself with ever larger type arguments) are an error
(E0607).

**eff.method.1** A trait's method, and a method of an impl of a trait, lists no effect but `fail`
and the control effects (E0604), so it uses none it does not meet itself (E0603): a handler gets
what else it needs when it is built. A destructor, as a trait's method, uses no effects.

**eff.capture.1** A handler is built with the handlers it needs: a function that returns a view
(or an `impl Trait`) may keep a handler it was given, `fn new() -> SqlLinks with db: Db {
SqlLinks { db } }`, and its caller treats the result as borrowing the handler its `with`
installed, so the result is used only inside that `with` (E0308). Installed as a handler itself,
it uses the one it keeps: a handler of an effect built inside another of the same effect wraps
the one it replaces (a recorder, a fault injector).

**obs.log.1** `log` is the prelude's write-only log: `log.debug(msg)`, `log.info(msg)`,
`log.warn(msg)` and `log.error(msg)`, each with a `String` (as `fmt"…"` gives), need no effect and
change nothing the program computes. With no logger installed (**obs.log.2**), each event goes to
standard error with its level. A local or item called `log` shadows it.

**obs.log.2** `with Logger = h { … }` sends the log's events of the code its block runs to `h`,
the prelude's `Logger` (`fn event(&self, level: LogLevel, text: &str)`, `LogLevel` being `Debug`,
`Info`, `Warn` or `Error`): the innermost installed takes them, in the task and in the tasks it
starts in the block. The log stays ambient: no signature names `Logger`, and a logger returns
nothing.

**obs.span.1** `span(name, body)` is `body()`, a closure with no parameters, run as a **span**
named `name`: a part of the run that begins before the body runs and ends when the body is left,
however it is (its end, a `return`, an error, an `escape`, a trap that unwinds it).
`span_with(name, fields, body)` has it carry `fields`, a slice of `(&str, String)` pairs: each a
name and a text, as a request's number. Both have the body's value, fail as it does, need no
effect of their own, and change nothing the body computes. A span has a number, its own in the
run; the span it began in is its **parent**: the innermost one its task is in, and for a task in
none, the one its starter was in when it started it. So spans follow the tasks: a task's spans
begin in the span the task was started in.

**obs.span.2** `with Tracer = t { … }` tells `t`, the prelude's `Tracer`, of each span the code
its block runs begins and ends (`fn begin(&self, span: &Span)`, `fn end(&self, span: &Span)`),
as a logger is told of the log's events (**obs.log.2**): the innermost installed is told, in the
task and in the tasks it starts in the block. A `Span` is `{ id, parent, task, name, fields }`:
its number, its parent's if it has one, the number of the task it runs in, its name and what it
carries. Spans stay ambient: no signature names `Tracer`, a tracer returns nothing, and with none
installed a span costs its number.

**obs.span.3** A logger is told the span an event is logged in: the log calls
`Logger::event_in(span, level, text)`, `span` being the number of the innermost span the task is
in, or `None`; unless a logger defines it, it is `event(level, text)`.

**obs.span.4** A trap in a span has a note (**trap.note.1**), unless it has another: `in span`,
then the spans its task is in, outermost first, with ` > ` between: each by its name between
backquotes, and the one the task was started in by its number.

**eff.entry.1** An entry point (`main`, a test) has no effects: each need of its calls is met by a
`with` inside it (E0602). It has the control effects, from the runtime.

**eff.control.1** `suspend` and `spawn` are the **control effects** ([Concurrency](concurrency.md)),
listed after `with` as keywords, each once (E0606) and without a name (E0601): `with suspend,
spawn`. A call needs the control effects of the function it calls, and no handler meets them:
they are the function's own, inferred like its other effects (**eff.infer.1**), or listed on a
`pub` function's signature, which is an error to leave out (E0603).
