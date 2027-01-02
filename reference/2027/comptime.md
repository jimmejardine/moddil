# Compile-time evaluation

Compile-time code is ordinary Moddil that the compiler runs: a const item's value, a `const fn`
called from one, and a `const { }` block.

**comptime.const.1** `const NAME: T = e;` declares a const item, of the type written; `pub`
exports it as for other items ([Modules](modules.md)). `e`, its initialiser, is compile-time code,
and `NAME` used as an expression is its value. The initialiser runs once, when compiling.

**comptime.const-fn.1** `const fn` declares a function that compile-time code may call. It is an
ordinary function otherwise, callable at run time too.

**comptime.const-fn.2** Compile-time code (a const's initialiser, the body of a `const fn`, a
`const { }` block) may call the functions of the program's files only if they are `const fn`s
(E1001), and the prelude's functions. A const's initialiser and a `const fn` have no effect and no
error (E1002).

**comptime.block.1** `const { e }` is an expression whose value is `e`'s, and `e` is compile-time
code: it names no local, type parameter or const parameter of the body it is in.

**comptime.block.2** In a test, or in a function that is not a const item nor a trait's, a
`const { }` block is evaluated once, when compiling. In a generic function (its own type
parameters or its impl's), one whose type names none of them, as the block names none
(**comptime.block.1**), has one value for every instance; one whose type does (`const {
Vec::new() }` as a `Vec<T>`, `const { Default::default() }` as a `T`) is evaluated when compiling
for each instance the program reaches, and has one value for each. Its value is static data, as
a const's is (**comptime.static.1**): borrowed in place (`&const { … }`, a method called on it,
indexing it), or copied if its type is `Copy`, or cloned if it is `Clone` (**comptime.block.3**).
One whose type is neither, used by value, is still evaluated where it is, each time, so the value
it gives is owned. A block that traps or runs out of steps when compiling is an error there
(E1004), as is one whose value cannot be data (E1008), naming the instance it does so for.

**comptime.block.3** A `const { }` block whose type is `Clone` but not `Copy`, used by value, is a
clone of its static data: computed once, when compiling, each use owns a value of its own, and
changing one changes no other (`let mut a = const { table() }; a.push(1)`).

**comptime.static.1** A const's value is static data: `&NAME` borrows nothing and may be returned
from a function with no borrowed parameter ([Borrows](borrows.md)). So a const's type holds no
borrow other than shared ones of static data (E1003, **comptime.static.3**). A const without type parameters (its own or its impl's, and
not a trait's) is evaluated once, when compiling, and its value, with what its `Vec`s, `String`s,
`Box`es and `Rc`s hold, is written into the program as data that is never freed: the code does
not run its initialiser again. A generic one, or a trait's (`T::MAX`, a default computed with
`Self` the implementing type), is evaluated when compiling for each instance the program reaches,
an error there naming the instance (E1004, `Q::<Zero>`); it is static data for each instance when
it is borrowed or its type is `Copy`, and otherwise computed where it is used, so each use owns its
value.

**comptime.static.2** Such a const is borrowed, or copied if its type is `Copy`: `&NAME`,
`NAME.method()` (borrowing it), `NAME[i]` and `NAME.field` read it in place. Using one whose type
is not `Copy` by value, `let v = NAME`, would move static data, and is an error (E1009); `clone`
gives an owned copy. A function pointer is data, its function's address
([Interop](interop.md), **type.fnptr.1**): `const OPS: Ops = Ops { first: double, … }`. A value
that cannot be data (one holding a closure, a `dyn` value, or a pointer C gave) is an error at the
const (E1008).
An `Rc` in a const keeps its own count, so it is never freed.

**comptime.static.3** A const's type may hold shared borrows (`&T`, `&[T]`), of values that hold
no other borrows but such ones; what they borrow is static data with it: another const
(`const SLICE: &[int] = &DATA;`), or a value its initialiser makes (`const LIT: &[int] =
&[4, 5];`), which is kept rather than dropped. A `&mut`, or a view, is still an error (E1003).

**comptime.eval.1** Evaluating a const when compiling that traps, or takes more than 10,000,000
steps, is an error at the const (E1004). So is a const whose value needs its own (`const A: int =
B + 1; const B: int = A + 1;`).

**comptime.tag.1** A **tagged literal** `name"…"` (or a `name"""` block) whose tag is not `fmt`
calls `name`, a `const fn` marked `#[tag]` in scope taking a `&str`, with the literal's text as
written: as a raw string's, its `\` kept (a block dedented as a raw block is), and with no holes:
its braces are text. The call is a `const { }` block (**comptime.block.2**): computed when
compiling, so its value is static data, and an error in it is a compile error. A tag that is not
such a function in scope, or that takes anything but one `&str` or one `&[&str]`
(**comptime.tag.2**), is an error (E1011). The `moddil/regex` mod's `re` is one: `re"^\d+$"` is a
`Regex` compiled when compiling. A **raw** tagged literal, `namer#"…"#` with any number of `#`s
(**text.lit.raw.1**), is the tag `name`'s, its text between the `#"` and the `"#`: so the text
may hold a `"`. `fmt` has none (E0902).

**comptime.tag.2** A tag taking `&[&str]` has **holes**: in its literal, `{e}` is an expression
`e` (E0902 if empty) and `{{` and `}}` are braces (a lone `}` is E0902). The text, as written but
for those braces, is split at the holes into one part more than there are holes, and the tag is
called with them in a `const { }` block. With no holes the literal is the tag's value; with holes
it is `const { tag(&[parts]) }.bind((e1, e2, …,))`: the value's `bind` method is called with a
tuple of the holes' values, evaluated left to right where the literal is, and its parameter's type
types them, as for any call. So a hole is a value given to the tag's value, never text spliced into
the literal: `sql"… WHERE id = {user}"` gives the query and `user` apart. A hole cannot hold a `"`,
which would end the literal, except in a raw one (`sqlr#"… {name("x")}"#`).

**comptime.tag.fields.1** A tagged literal whose tag gives a value that implements the
prelude's `TagFields` has **fields**: one for each name its value's `field_names()` gives, a
`String` (or the type the tag gives it, **comptime.tag.fields.3**) if that name's flag says
every reading has it, or else an `Option` of one. A tag taking `&[&str]` gives them from the
literal's parts (**comptime.tag.2**), a block's its lines dedented, each ending in a newline, as
the call is given them. The literal is then its value in a wrapper that
dereferences to it, so its own methods are the value's (a literal with holes is what its value's
`bind` gives through it), and that has `read(text: &str)`: an `Option` of a struct with those
fields, whose values are the value's `field_values(text)`, `None` if that is `None`. A field every
reading has that a reading lacks traps. The wrapper and the struct are hidden types, named only
through a const holding the literal (**comptime.tag.fields.3**); the struct is `Clone` and
`PartialEq` field by field, and `Debug` writes its fields with no type's name
(`{ year: "2026", month: "11", day: None }`). The `moddil/regex` mod's `Regex` implements it, a field for each named group, of the type its
name gives after a `:` (`(?<year:int>…)`, **comptime.tag.fields.3**):

```rust
let date = re"(?<year>\d{4})-(?<month>\d{2})(-(?<day>\d{2}))?";
let d = date.read("2026-11") ?! "a date";
d.year                     // => "2026"
d.day                      // => None
```

**comptime.tag.fields.2** A literal's fields are known before its program's bodies are checked,
so its tag's `field_names()` is called while the program is collected: on the literal's text, in
a program of only the tag's mod and the mods it depends on, in which no literal has fields. So a
tag of the literal's own mod runs in that mod as it is without them: what the tag calls must not
use them, and the code that does is not checked there. The field names must be distinct names,
as a struct's fields are (E1012). Evaluating it is compile-time code as any other: a
`compile_error` in it is reported in the literal's text (**comptime.error.1**, E1010), and a
trap, running out of fuel, or code it calls that does not compile, is E1004.

**comptime.tag.fields.3** A tag's value gives each field's type with `field_types()`, a type's text
for each name in order (a field given none is a `String`): `String`; `Match`, where the field is in
the text read, a `core::text::Match` from the value's `field_spans(text)`; an integer or float type,
`bool` or `char`, the field's text read with the prelude's `FromStr` (**text.fromstr.1**), so that
`read` gives `None` if a field's text is not one; or a type declared in the tag's module that
implements `FromStr`, read the same way, which the literal's module names through the tag's mod.
Another type is an error (E1012). A const holding the literal as its value, `const DATE: Regex =
re"…";`, is of the literal's wrapper around the type written, and `DATE::Fields` names the struct
its `read` gives (E0102 for a const holding no such literal), so a function can take or give one:

```rust
const DATE: Regex = re"(?<year:int>\d{4})-(?<month:u8>\d{2})";
fn parse(text: &str) -> Option<DATE::Fields> { DATE.read(text) }
(parse("2026-11") ?! "a date").year + 1        // => 2027
```

**comptime.error.1** `compile_error(message, start, end)`, a prelude function, ends compile-time
code with an error, reported when compiling with `message` (E1010): at bytes `start` to `end` of
the text of the tagged literal being evaluated, or at the const or block. For a tag taking
`&[&str]`, the text is its parts joined, and each byte is reported where it is in the literal,
past the holes and the `{{`s between. Called when the program runs, it traps (`unreachable`).

**comptime.eval.2** `#[fuel(n)]` on a const item, or on a statement (a `let` or an expression
statement), gives the const, or each `const { }` block in the statement, `n` steps in place of
10,000,000: more for a costly table, fewer to bound one. An evaluation that runs out of them is
E1004, as before.

## Derives written in Moddil

A trait can name a derive function, written in Moddil, whose body is a template: an impl, written
once, that `#[derive]` instantiates for each struct it is written on.

**comptime.type.1** `type` is the type of types. For now it is the type of a derive function's
parameter, and of a const a template's block declares (**comptime.type.2**); anywhere else it
is E1006.

**comptime.type.2** In a template, `const W: type = e;` among a block's statements names a
type: `W` is the type `e` is, from there to the end of the block, and is written wherever a
type is, as the template's parameter is: a `let`'s type, a type argument (`Vec<W>`,
`decode::<W>(d)`), a closure's parameter, a struct's value (`W { name: e, … }`, of a struct with
named fields, E1007 of another type), the start of a path (`W::new()`, a function of an
impl of the type or of a trait it implements) and `W::Name`, the associated type so called of
the one trait without type parameters that the type implements and that has one (E0413 if
there is none, or more than one). `e` is a type as a value, one of (E1007):

- `f.ty`, the type of a reflected field (**comptime.template.field.1**);
- `x.attr("k")` of a key declared `type` (**comptime.derive.reads.7**), for `x` the template's
  parameter, a reflected field or a reflected variant, and `x.attr_or("k", e)`, which is the
  type `e` is where the key is not written: `f.attr_or("via", f.ty)`;
- a type's name: the template's parameter, `Self`, a name another such const gave, or a type
  its module names without type arguments;
- `e.arg(k)`, for `e` one of these and `k` an integer literal: the type's `k`th type argument,
  counted from 0, so `f.ty.arg(0)` is the `T` of a field of type `Option<T>` or `Vec<T>`, and
  of a tuple its `k`th element's type (E1007 if the type has no such argument).

A type is a value nowhere else: `f.ty` or such a key's `attr("k")` in any other expression is
E1007. The name is its block's, and one in an inner block hides it there. The impl is checked
with the type in its place, as it is with the type the template is instantiated for
(**comptime.template.1**). Outside a template a block has no such const (I0001).

```rust
#[reads(serde(via: type on field))]
pub const fn deserialize(t: type) -> Impl<Deserialize> {
    impl Deserialize for t {
        fn deserialize(d: Decoder) -> Self with fail(DecodeError) {
            t { inline for f in fields(t) { [f]: {
                const W: type = f.attr_or("via", f.ty);  // `Wire` where `#[serde(via = Wire)]`
                let read: W = d.field(f.name)?;
                read.into()
            }, } }
        }
    }
}
```

**comptime.derive.1** A derive function is written `const fn f(t: type) -> Impl<Tr> { impl Tr
for t { … } }`: one parameter of type `type`, the result `Impl<Tr>`, and a body that is one impl
of `Tr` for `t`, its template (E1006). It is never called (E1006): `#[derive(Tr)]` instantiates it
([attr.derive-by.1](attributes.md)).

**comptime.template.1** Instantiating a derive function's template for a struct `S` makes the
impl the template is, with these rules:

- The template's names mean what they mean where the derive function is written, not where `S` is.
- Both `t` (the parameter) and `Self` name `S`.
- Its methods may read and make `S`'s fields, even private ones: `#[derive]` is `S`'s opt-in.
- Its associated types, `type Name = T;`, are the impl's, resolved where the template is (an
  associated type of the trait it names none of is E0413); one may be chosen by `if const`
  (**comptime.template.type.1**).
- The impl is then checked like one written by hand, and an error in it is reported in the
  template.

For a generic struct, the impl bounds each of its type parameters by the trait (`impl<T: Tr> Tr for
S<T>`), as the built-in derives do, so it applies only where every type argument implements the
trait. An enum is reflected by its variants (**comptime.template.variant.1**). In a template, `t.name`
is the name of the type it is instantiated for, as its declaration writes it, as text.

**comptime.template.2** An error in a template's impl is reported where the template has it,
and says which type the impl was made for: `` in the impl made for `S` ``. The same error in the
impls of several types is reported once, naming the first of them and how many others there are
(`` in the impls made for `S` and 2 other types ``). A refusal (`f.error("why")`,
**comptime.template.field.4**) names what it refuses itself, and is reported for each type.

**comptime.template.inline.1** In a template, `inline for f in fields(t) { … }` is its block once
for each of `S`'s fields, in the order they are declared, with `f` naming that field. It is a
statement, and it may also be among a struct literal's fields: `t { inline for f in fields(t) {
[f]: e, } }` gives one field of the literal for each field of `S`. Elsewhere, or written another
way, it is an error (E1007).

**comptime.template.field.1** In an `inline for`, `f` is a reflected field, used only these ways
(E1007):

- `f.name` is the field's name, as text;
- `x.[f]` is the field of `x`, and `[f]: e` gives it in a struct literal;
- `f.is_refined()` says whether the field's type is a refinement ([Refinements](refinements.md));
- `f.new(e)` is that refinement's `X::new(e)`, for a refined field only;
- `f.type_name` and `f.is_pub()` (**comptime.template.field.2**);
- `f.ty`, the field's type, which a block names (**comptime.type.2**): `const F: type = f.ty;`
  makes `F::default()`, `Vec<F>` and, of a refinement, `F::Base` and `F::refine(v)`
  ([refine.trait.1](refinements.md)) what they are for that field;
- `f.is_option()` and `f.is_default()` (**comptime.template.field.3**);
- `f.has_default()` and `f.default()` (**comptime.template.field.5**);
- `f.inherited_default()` (**comptime.template.field.6**);
- `f.doc`, its doc comment (**comptime.template.doc.1**);
- `f.has_attr("k")`, `f.attr("k")`, `f.attr_or("k", e)` and `f.error("why")`
  (**comptime.template.field.4**).

**comptime.template.field.2** `f.type_name` is the field's type as text, as the compiler writes
it (`int`, `Vec<String>`): an alias is written as the type it stands for (`Cents` as `int`), a
refined type by its name; a generic type's are written with its parameters (`Option<T>`), as
its impl is one for every argument. `f.is_pub()` says whether code outside the type's module may name the field: a struct's
field marked `pub`; an enum's variants' fields and a tuple's elements are as visible as their
type, so it holds for them. A derive that describes a type to other mods, as `moddil/reflect`'s
`Reflect` does, keeps to those fields.

**comptime.template.field.3** `f.is_option()` says whether the field's type is the prelude's
`Option`, and `f.is_default()` whether the field is marked `#[default]` (**dist.contract.2**):
what a decoder asks to know a field it may find absent.

**comptime.template.field.5** `f.has_default()`, in `if const` or as a `bool`, says whether the
field has a default value (**item.struct.default.1**), and `f.default()` is that value, computed
where the template's code is as a literal that leaves the field out computes it; of a field
without one it is an error (E1007). A derive that makes a value from less than all of its
fields, as `moddil/serde`'s `Deserialize` and `moddil/cli`'s `Cli` do, gives such a field its
default.

**comptime.template.field.6** `f.inherited_default()`, of a field `f.inherits(Default)` holds of,
is the default its type has from its base, made with the refinement's `new`: so it fails with a
`RefinementError`, where `Default::default()` would trap, if the base's default breaks the
refinement. Of a refinement of a refinement that has its `Default` from its own base too, it is
made with each one's `new`, the innermost first. Of any other field it is an error (E1007).

**comptime.template.new.1** `t.new(t { … })` makes the template's struct where its invariants
(**contract.invariant.1**) hold of the fields' values, and else says which does not: it is a
`Result<Self, &str>`, `Ok` of the struct or `Err` of the first invariant they break, as it is
written (`*lo <= *hi`). `t { … }` alone traps there. The struct is made only once they hold, so its
`drop` does not run for values that break one; the values are dropped. Of a type with no invariants
it is `Ok`. Its argument is a literal of `t` that gives each field once, in the order they are
declared (`inline for f in fields(t) { [f]: e, }`), and the type is not linear (E1007). A derive
that reads a value from outside the program, as `moddil/serde`'s `Deserialize` does, makes it so.

**comptime.template.field.4** A template reads the attributes its derive function declares
(**comptime.derive.reads.1**) on a reflected field `f`, and the same way on a reflected variant
`v` (**comptime.template.variant.1**). The key is a string literal, one of the keys the
function declares (E1007 otherwise):

- `f.has_attr("k")`, in `if const` or as a `bool`, is whether key `k` is written on the field,
  with a value or without;
- `f.attr("k")` is the key's value, a literal of the type it was written as (text, an `int`, a
  `bool` or a `char`), the function its path names (**comptime.derive.reads.3**), which the
  template calls, `f.attr("default")()`, or the value of the const its path names
  (**comptime.derive.reads.6**); of a key declared `type` it is a type, which a block names
  (**comptime.type.2**); a field without the key, or with it written without
  a value, is E1007;
- `f.attr_or("k", e)` is the key's value if it is written, and `e` if not, so
  `f.attr_or("rename", f.name)` is the name a field is written under;
- `f.error("why")`, a statement, refuses the type: deriving it is an error (E1013) saying
  `why` and naming the field, for an attribute on a field it cannot apply to. It is written in
  the `if const` branch that finds so.

**comptime.template.attrs.1** A template reads the attributes written on the type it is
instantiated for (**comptime.derive.reads.2**) through its parameter `t`, as it reads a field's:
`t.has_attr("k")`, `t.attr("k")`, `t.attr_or("k", e)` and `t.error("why")`, under the rules of
**comptime.template.field.4**, the error naming the type. A built-in type has none. They are
read in compile-time code too, so a `const { }` block in a template computes with them: a name
in the style the type asks for, `const { styled(t.attr_or("style", "plain"), f.name) }`, is
static data of the impl (**comptime.static.1**).

**comptime.template.doc.1** `t.doc`, `f.doc` and `v.doc` are the doc comment written before the
type the template is instantiated for, before a reflected field and before a reflected variant
(**comptime.template.variant.1**), as text: its `///` lines in order, each without its `///`,
the one space after that and the spaces that end it, joined by line breaks. It is the empty text
where none is written; a built-in type, a tuple and a tuple's elements have none. A derive that
describes a type to who uses the program, as `moddil/cli`'s `Cli` does for `--help`, reads it.

```rust
/// Greets someone.
#[derive(Cli)]
struct Greet {
    /// How many times.
    count: int,                    // `f.doc` is "How many times.", `t.doc` "Greets someone."
}
```

**comptime.template.if.1** In a template, `if const c { a } else { b }` is `a` if `c` holds and `b`
if not (`()` without `else`). Only the branch taken is part of the impl, so only it is checked. `c`
is reflection: `f.is_refined()`, `f.is_pub()`, `f.is_option()`, `f.is_default()`,
`f.has_default()`,
`W.is_refined()`, `W.is_option()`, `W.implements(Trait)` and `W.inherits(Trait)` of a type `W` a
block named (**comptime.type.2**), as of a field's type,
`f.has_attr("k")`, `v.has_attr("k")` or `t.has_attr("k")` (**comptime.template.field.4**,
**comptime.template.attrs.1**), the text of an attribute's key compared with a string literal by
`==` or `!=` (`t.attr("k") == "…"`, or `attr_or("k", "…")` with the text it is where the key is
not written; of `t`, a field or a variant),
`f.implements(Trait)` (whether the field's type, as
declared, implements `Trait`, by an impl or a derive; a type parameter does only where every type
does), `f.inherits(Trait)` (whether the field's type is a refinement that has `Trait` from its
base and by no impl of its own, **refine.own.1**, so that what the trait makes of it is the
base's, and checked, **refine.base.2**), `f.name == "…"` or `f.type_name == "…"` (or `!=`), `t.is_enum()` (whether the template is
instantiated for an enum), `t.variant_count()` (an enum's number of variants) compared with an
integer by `==`, `!=`, `<`, `<=`, `>` or `>=` (E1007 for a struct), `t.field_count()` (a
struct's number of fields, or a tuple's of elements; E1007 for an enum) and `v.field_count()`
(a variant's number of fields) compared the same way, `t.is_unit()` and
`t.is_positional()` (whether a struct `t` has no fields, or positional ones), the same of a
variant `v`, `v.is_default()` (whether `v` is marked
`#[default]`), `v == w` or `!=` of two reflected variants, `true` and `false`, joined by `!`, `&&`
and `||` (E1007). The right side of `&&` or `||` is asked only if the left does not decide, so
`f.has_attr("k") && f.attr("k") == "…"` asks for no value of a key that is not written. Outside a template, `if const` decides by the target (**comptime.target.1**).

**comptime.template.part.1** A `const fn` with a parameter written `type`, `field` or `variant`,
and a result other than an `Impl`, is a *part* of a template: code that several templates, or
several places of one, have in common. A template, or another part, calls it, with its own type
parameter for a `type`, a field an `inline for` names for a `field`, a variant for a `variant`,
and values for its other parameters, whose types may name its `type` parameter (E1007). The call
is the part's body, in the call's place, each value bound first, in order:

- in the body the parameters are reflected as in a template (**comptime.template.field.1**,
  **comptime.template.variant.1**, **comptime.template.attrs.1**), so `f.error("why")` refuses
  the type from there, and `if const` and `inline for` are decided for each call;
- the attributes it reads are those the calling template's derive function declares;
- its other names mean what they mean where it is written: it sees no local of its caller, and no
  `Self`;
- the code is the calling method's: `?` passes an error on from the method, whose effects allow
  it, and a `return` or an `escape` is an error (E1007).

A part is in the file of the templates that call it and does not call itself (E1007). It has no
type parameters, effects or contracts of its own (E1006), and is no value (E1006). What is wrong
in it is reported in it, as in a template (**comptime.template.2**); one never called is not
checked but for its parameters' types.

```rust
/// Refuses a field that has both keys.
const fn checked(f: field) {
    if const f.has_attr("skip") && f.has_attr("rename") {
        f.error("a field left out has no name");
    }
}
```

**comptime.template.type.1** In a template, `if const c { A } else { B }` is a type, wherever
a type is written: `A` if `c` holds and `B` if not, `else if const` continuing the chain. `c`
asks only about the template's type: `t.variant_count()` or `t.field_count()` compared with an
integer, `t.is_enum()`, `t.is_unit()`, `t.is_positional()`, `true` and `false`, joined by `!`, `&&` and `||` (E1007).
The `else` is required, and only the type chosen is part of the impl. Outside a template the
condition is one on the target and the configuration (**comptime.config.type.1**).

```rust
impl Variant for t {
    type Bits = if const t.variant_count() <= 8 { u8 } else { u128 };
    …
}
```

**comptime.target.1** Outside a template, `if const c { a } else { b }` decides by what the
program is compiled for: `c` compares `target.os` (`Os::Linux`, `Os::Windows`, `Os::Macos`,
`Os::Browser`, a JavaScript host running WASM) or `target.arch` (`Arch::X86_64`, `Arch::Aarch64`,
`Arch::Wasm32`) with `==` or `!=`, on either side, or is `target.debug`, true but in a native
`--release` build; and joins such conditions, `true` and `false` with `!`, `&&`, `||` and
parentheses; anything else is E1007. It is a `bool` known for each target:
both branches are checked, as any `if`'s are (their types agree, E0201; each names what it uses),
and only the branch for the target is compiled, so the other may call what that target lacks (C,
`ffi.native.1`). Native code and the MIR interpreter are compiled for the machine they run on, `--wasm`
for `Os::Browser` and `Arch::Wasm32`. `moddil build` is for that machine's `os` and `arch` and its
target's baseline processor (x86-64-v2; ARMv8.0, an Apple M1 on macOS), so what it builds runs on
every machine of the target; `--target native` is for the building machine's own processor. A
program does not see the processor: `target` has no field for it, and no code is chosen by it. A
const's value, evaluated when compiling, is the target's and the build's
(**comptime.config.check.1**): what compile-time code finds of `target.debug` is what the code that
runs finds, and a literal is of a refinement as the build's predicate says (**refine.lit.1**).

**comptime.config.1** A mod's manifest may declare a configuration: `[config]` gives each of its
values a name and a default, `true`, `false`, a whole number or a string (`TRACING = false`,
`PRECISION = 32`, `STORE = "disk"`), and each `[configurations.<name>]` table names a configuration, the values it
gives otherwise, each of its default's kind (E0704). A mod is checked, run and built with its
defaults, or with the configuration `--configuration <name>` names, for the mod being built
(the command fails if it declares none of that name). That mod's manifest may choose one for a
dependency, `phys = { path = "../phys", configuration = "double" }`; another mod's may not
(E0704), so a mod's configuration is never chosen by a mod others depend on.

**comptime.config.2** An `if const` condition outside a template (**comptime.target.1**) may
name a value of its own mod's configuration: `config.TRACING`, a `bool` value, as it is, or
compared with `true` or `false` by `==` or `!=`; and a number compared with a whole-number
literal by `==`, `!=`, `<`, `<=`, `>` or `>=` (`config.PRECISION >= 64`), and text with a
string literal by `==` or `!=`, on either side. A name
the configuration does not have, a number or text used as a `bool`, or a comparison of another kind is
E1007. Such conditions join those on the target, and both branches are checked, as theirs are.

**comptime.config.3** Elsewhere `config.NAME` is an expression, the value of the mod's own
configuration: a `bool`, an `int` or a `&str`, by its kind. It is known when compiling, so it may
be what a const item or a `const fn` is made of, a length (`[int; config.LIMIT]`) or a const
argument (`Table<{ config.LIMIT }>`). It is a value of its type and no literal: a number of it is
not a `u8`, nor of a refinement, where one is expected (E0201). A name the configuration does not
have is E1007. Where a local, or a const item of the module's, is called `config`, that is what is
named, but in an `if const` condition, which names no local.

**comptime.config.type.1** Outside a template, `if const c { A } else { B }` is a type wherever
a type is written, `else if const` continuing the chain: `A` if `c` holds for what the program
is compiled for, and `B` if not. `c` is a condition on the target's `os` and `arch`
(**comptime.target.1**) and the mod's configuration (**comptime.config.2**); `target.debug`
decides code, not a type (E1007). Only the branch taken is a type of the program:
`type Real = if const config.PRECISION == 64 { f64 } else { f32 };` is `f32` unless the
configuration says 64, and `if const target.arch == Arch::Wasm32 { u32 } else { u64 }` is `u32`
as WebAssembly and `u64` in native code and on the MIR interpreter.

**comptime.config.item.1** Among a module's items, `if const c { … } else { … }` holds items
in each branch, `else if const` continuing the chain and the `else` left out if there is nothing
in its place. `c` is a condition as a type's is (**comptime.config.type.1**). Only the items of
the branch taken are the program's: they are declared, checked and compiled as if written where
the `if const` stands, and those of the other branches are not there, so each branch may declare
an item of one name, and a name only one branch declares is unknown (E0101) where another is
taken. It takes no attributes or `pub` of its own; its items have theirs.

**comptime.config.member.1** An `if const` may stand in the same way among a struct's or a view's
named fields, an enum's variants, a trait's or an impl's members, and the arms of a `match` or a
`catch`, each branch holding more of them. The struct, the enum, the trait, the impl or the
`match` is then as if written with only those of the branch taken: a derive is given the fields
the build has, a value is made with them, and a `match` covers the variants the build has. An arm
for a variant the build does not have is an error, so it is in an `if const` of its own:

```moddil
enum Event {
    Start,
    if const config.TRACING {
        Step(int),
    }
}

fn size(e: Event) -> int {
    match e {
        Event::Start => 1,
        if const config.TRACING {
            Event::Step(n) => n,
        }
    }
}
```

Commas separate the fields, variants or arms of a branch as they do elsewhere, the one after the
last being optional; one stands between a field or a variant and an `if const` after it, and none
follows an `if const`. The condition is an item's
(**comptime.config.item.1**), in a template too: what a template is given the type of does not
choose its arms.

**comptime.config.check.1** A program whose types, items, members or arms `if const` chooses, or whose
compile-time code (a `const fn`, a const item, a `const { }` block, a refinement's predicate, an
invariant, a parameter's or a field's default value) has an `if const`, whose
value may be a length or a const argument, or say that a literal is of a refinement, or whose own
code uses a value of its configuration (**comptime.config.3**), is checked
once for each *setting* that decides any
of these differently: a target (Linux, Windows and macOS on
x86-64 and on AArch64, and a JavaScript host on WASM), a debug build and, where such a condition
asks for `target.debug`, a release one of each but WASM, and a configuration of the mod being built
(its defaults, and each its manifest names). Every command that checks reports the diagnostics
of every setting, each once: one that not every setting has says which do (`in configuration
`double``, ``for `Os::Browser` on `Arch::Wasm32` ``, `in a release build`), and an error in any
setting is the program's. A function that is no `const fn` and has an `if const` of its own, which
compile-time code reaches through a trait, is an error there (E1001): the `if const` goes in a
`const fn` it calls. A branch of the mod being built that no setting takes is E1007: nothing would check
it. What runs or is built is the program for the machine or the target it is built for, and the kind
of build, in the configuration chosen (**comptime.config.1**).

**comptime.template.variant.1** In a template instantiated for an enum, `inline for v in
variants(t) { … }` is its block once for each of the enum's variants, in the order they are
declared, with `v` naming that variant. It is a statement. `v` is a reflected variant, used only
these ways (E1007):

- `v.has_attr("k")`, `v.attr("k")`, `v.attr_or("k", e)` and `v.error("why")` read the attributes
  written on the variant, as a field's are (**comptime.template.field.4**);
- `v.name` is the variant's name, as text, `v.index` its place in that order, from 0, as an
  `int`, and `v.doc` its doc comment (**comptime.template.doc.1**);
- `v.field_count()`, in `if const`, is its number of fields, compared with an integer
  (**comptime.template.if.1**): a derive writes a variant of one positional field as that
  field's value, as `moddil/serde` does, and one of several as a list;
- `v.is(x)`, for `x` a `t` or a borrow of one, says whether `x` is that variant. Of an enum's
  only variant it holds for every value, so the `else` of an `if v.is(x) { … } else { … }` is
  then no part of the impl, as the branch an `if const` does not take is none
  (**comptime.template.if.1**);
- `inline for f in fields(v) { … }` is its block once for each of the variant's fields (named
  `0`, `1`, … if they are positional), with `f` a reflected field (**comptime.template.field.1**);
- `x.[f]`, for such an `f` and `x` a borrow of a `t`, is that field of the value `x` points to,
  if it is variant `v`, and traps if it is another variant;
- `v { inline for f in fields(v) { [f]: e, } }` is that variant's value, whatever its shape, and
  `v.make()` the value of a unit variant (a variant with fields is E1007).

An enum has no `fields(t)`, and `t { … }` is not one of its values; a struct, a tuple or a
built-in type has no `variants(t)` (E1007).

**comptime.derive.reads.1** `#[reads(name(k₁, …, kₙ), …)]` before a derive function names the
attributes its template reads on the fields and variants of the types that derive its trait,
each with its keys, each key once (E1006 if it is not written so). Several derive functions may read the same
attribute, as a mod's two derives of one format do. On a field of a struct, or a variant of an
enum, `#[name(key = literal, flag, …)]` then gives the keys: each a key with a string, integer,
`bool` or `char` literal, or a key alone. It is an error (E1013) if no derive of the type reads
`name`, if a key is not one a derive of the type declares for it, if a key or the attribute is
written twice, or if a value is not a literal. The compiler gives the keys no meaning: the
template does (**comptime.template.field.4**).

```rust
#[reads(serde(rename, omit_none))]
pub const fn serialize(t: type) -> Impl<Serialize> { … }

#[derive(Serialize, Deserialize)]
struct Observation {
    #[serde(rename = "target")]
    name: String,
    #[serde(omit_none)]
    crater: Option<String>,
}
```

**comptime.derive.reads.2** A struct or an enum that derives the trait carries the attribute
too, before its declaration: `#[name(key = literal, flag, …)]`, with the keys the derive
function declares and under the same rules (E1013), read through `t`
(**comptime.template.attrs.1**). The keys are one set for the type, its fields and its
variants: a key is written on any of them unless the function's `#[reads]` says which
(**comptime.derive.reads.5**), and the template refuses one where it has no meaning
(`t.error("why")`). An attribute on a type that is written without keys in parentheses, or
under one of the compiler's own names (`repr`, `export`), is not one a derive reads (I0001).

```rust
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Observation {
    first_seen: int,                   // written as "firstSeen"
}
```

**comptime.derive.reads.3** A key in `#[reads]` may declare the type of its value, `key: ty`
(E1006 for another type):

| `ty` | The key's value |
|---|---|
| `str`, `int`, `bool`, `char` | a literal of that type |
| `fn` | the path of a function, `default = mod::defaults::port` |
| `const` | the path of a const, `limit = MAX_PORT` (**comptime.derive.reads.6**) |
| `type` | a type, `via = Wire` (**comptime.derive.reads.7**) |
| `()` | none: the key is written alone |

A key so declared is written with a value of that type, and no other way (E1013); a key with no
type declared is written with any literal, or alone, as **comptime.derive.reads.1** says, and
not with a path (E1013). Where several derives of a type declare a key, its value is of the type
each declares. A function's path means what it means where the attribute is written, in the
type's module, and names a function that module can name, a private one of its own too, or a
function of a type (**comptime.derive.reads.6**): one that names nothing, or something that is
no function, is an error (E1013). The template's `attr("k")` is that function
(**comptime.template.field.4**), generic or not, and the call is checked with the impl: a
function of a key declared `fn` and no more that does not take what the template gives it, or
give what the template uses it as, is an error in the template, as any other the impl has
(**comptime.template.1**); a key that declares its function's signature has it refused where
the attribute is written (**comptime.derive.reads.4**). A key whose value is refused is read as
not written.

```rust
#[reads(serde(rename: str, omit_none: (), default: fn))]
pub const fn deserialize(t: type) -> Impl<Deserialize> { … }

fn standard_port() -> int { 8080 }

#[derive(Deserialize)]
struct Server {
    host: String,
    #[serde(default = standard_port)]
    port: int,
}
```

**comptime.derive.reads.4** A `fn` key may declare the signature of the function it takes,
written as a function's is without its name and its parameters' names:
`key: fn(P₁, …, Pₙ) -> R`, without `-> R` for one that gives `()`, and with its effects after
it as a function lists them, none of them named: `with fail(E)` for one that fails with `E`
([Errors](errors.md)), and any other the function may have, `with fail(E), Log, suspend`
([Effects](effects.md)). Its types mean what they mean where the
derive function is written, in its module, and `Self` in them is the type of what the key is
written on: the field's type on a field, and the type itself on a type or a variant. A
signature written another way, with an effect that is named or is none, or with a type that
module does not name, is E1006. The function a key so declared names has that signature: those
parameters' types, that result, failing as declared, with that error or not at all, and with no effect the
signature does not list; it need not have those it lists. A trait's method lists only `fail`
and the control effects ([eff.method.1](effects.md)), so a template handles any other where it
calls the function (`with Log = … { f.attr("k")(x) }`). A generic function has it if its type parameters can be types that make
it so (`fn empty<T>() -> Vec<T>` for `fn() -> Self` on a field of type `Vec<int>`); its bounds
are checked with the impl, where the template calls it. Another function is an error where the
attribute is written (E1013), and its key is read as not written, so the template reports
nothing after it. Where several derives of a type declare a key, the function has the signature
each declares.

```rust
#[reads(serde(default: fn() -> Self, serialize_with: fn(&Self, &mut Encoder),
              deserialize_with: fn(Decoder) -> Self with fail(DecodeError)))]
pub const fn deserialize(t: type) -> Impl<Deserialize> { … }

fn standard_host() -> String { "localhost".to_string() }

#[derive(Deserialize)]
struct Server {
    #[serde(default = standard_host)]
    host: String,
    #[serde(default = standard_host)]  // E1013: `fn() -> int` is declared, for this field
    port: int,
}
```

**comptime.derive.reads.6** The path a `fn` key takes is also:

- a function of a type, `default = String::new`: the type as the attribute's module names it,
  `Self` the type the attribute is written on or in, and its type arguments written
  (`Vec<String>::new`) or left to be what fits (`Vec::new`), then the name of a function of an
  inherent impl of it that takes no `self`, or else of the one trait the type implements that
  has such a function (`int::default`, a refinement's from its base too): its signature is
  the trait's for that type, its associated types the type's. A type with no such function or
  with one from several traits, a method or an enum's variant is E1013;
- a function a trait declares, named by the trait, `default = Default::default`: the type it
  is a function of is what the template's use of it infers. Where the key declares a
  signature, that gives the type, which has the trait (E1013), and the function is held to the
  signature as any other is;
- a function with type arguments for its own parameters, `default = empty::<int>`, of a type
  too (`Port::of::<int>`): each a type as the attribute's module names it, with the type's own
  parameters, and as many as the function has (E1013).

A key declared `const` takes the path of a const item, `limit = MAX_PORT`, or of a const of a
type, an impl's own or one a trait gives it (`limit = Port::MOST`,
[item.const.assoc.1](items/traits.md)), found as a function of a type is, and the template's
`attr("k")` is its value. `key: const T` declares its type, written as a signature's types are
(**comptime.derive.reads.4**, `Self` among them), and a const of another type is E1013 where
the attribute is written; with `const` alone the template's use of it is what is checked. A
function where a const is taken, or a const where a function is, is E1013, and a key declared
with a literal's type takes no const. A signature a key declares is checked for each of these
as for a function's path, with the type arguments given. The value of such a key is not known
to `if const` (**comptime.template.if.1**).

```rust
#[reads(make(by: fn() -> Self, most: const int))]
const fn fallback(t: type) -> Impl<Fallback> { … }

const MOST: int = 40;

#[derive(Fallback)]
struct Reading {
    #[make(by = String::new)]
    who: String,
    #[make(by = empty::<bool>, most = MOST)]
    flags: Vec<bool>,
}
```

**comptime.derive.reads.7** A key declared `type` takes a type, `via = Wire`: a type's path as
the attribute's module names it, with the type's own parameters, `Self` the type the attribute
is written on or in, and every type argument written (`Pair<int>`), so that it is one type
wherever the template uses it. A path that names no type there, or a generic type without its
arguments, is E1013 where the attribute is written, and the key is read as not written. The
template's `attr("k")` is that type, a value of type `type` that a block names and uses where
a type is written (**comptime.type.2**); what the template does with it is checked with the
impl. Its value is not known to `if const` (**comptime.template.if.1**).

```rust
#[derive(Deserialize)]
struct Reading {
    #[serde(via = Celsius)]            // read as a `Celsius`, then made the field's `f64`
    level: f64,
}
```

**comptime.derive.reads.5** A key in `#[reads]` may say what it is written on, after its type
if it declares one: `key: ty on place`, or `key on place`, with `place` one of `type` (a struct
or an enum), `struct`, `enum`, `field` (a field of a struct or of a variant) and `variant`, or
several with `|` between, `rename: str on field | variant`, each once, and `type` not beside
`struct` or `enum`, which it already is (E1006). A key so declared written on anything else is
an error where it is written (E1013), found before its value is looked at, and is read as not
written. A key that does not say is written on any of them. Where several derives of a type
declare a key, it is written on what each allows.

```rust
#[reads(serde(tag: str on enum, rename: str on field | variant, skip: () on field))]
pub const fn serialize(t: type) -> Impl<Serialize> { … }

#[derive(Serialize)]
#[serde(tag = "kind")]             // E1013: `tag` is a key on an enum, and this is a struct
struct Server {
    #[serde(skip)]
    port: int,
}
```

**comptime.derive.for.1** `#[derive_for(T1, T2, …)]` before a derive function instantiates its
template once for each built-in type listed: an impl of the trait its `Impl<Tr>` names, for each
`Ti`, with `t` and `Self` naming `Ti`, under the rules of **comptime.template.1**. The impls and
the types they are for are written in one place, with no `#[derive]` on the types. A function with
`#[derive_for]` is not named by other code. `tuples(m..=n)` in the list stands for the tuples of
`m` to `n` elements, `(A, B, …)`, each impl bounding every element type by the trait
(`impl<A: Tr, B: Tr> Tr for (A, B)`). A tuple's elements are its fields, named `0`, `1`, … in
order, for `inline for`, `f.name` and `x.[f]`, and `t { [f]: e, … }` makes the tuple, each element
given once (E1007). Another built-in type has no fields, so a template instantiated for one uses
no field reflection (E1007). A struct or an enum is listed by its name, and is reflected as one
with a `#[derive]` is. What an impl written by hand may not be, these may not: a second impl for
a type is an error (E0406). The prelude writes the impls of the sized integers and the floats
this way ([`prelude/numbers.moddil`](prelude/numbers.moddil)), and tuples' `Clone`, `Debug` and
`Hash`; its `odd_ints`, `odd_signed` and `odd_unsigned`, the integers of odd widths a program
names, are its own (I0001 elsewhere).

```rust
#[derive_for(u8, u16, u32)]
const fn checksum(t: type) -> Impl<Checksum> {
    impl Checksum for t {
        fn checksum(self) -> int { self.checked_to::<int>().unwrap_or(0) % 97 }
    }
}
```

**comptime.derive.for.2** A derive function with `#[derive_for(…)]` may make the listed types'
own methods: its result is `Impl`, and its body one `impl t { … }`, of methods and consts. The
types are then the mod's own structs and enums (E0414), as for any impl of methods; the prelude
writes the numbers' methods this way ([`prelude/convert.moddil`](prelude/convert.moddil)).
Without `#[derive_for]`, a derive function's result is `Impl<Tr>` (E1006).
