# Names

**names.resolve.1** A name used as an expression refers to the innermost local binding of that
name in scope ([Blocks](expressions/blocks.md)); if there is none, to what the name means in the
module ([Modules](modules.md)) or the prelude (a function, a struct, or a variant named on its own
such as `Some`: [Tuples, structs and variants](expressions/structs.md)). Otherwise it is an error
(E0101).

**names.resolve.2** `Enum::Variant` names a variant of an enum the module can name (or, after a
path through modules, `mod::shapes::Shape::Circle`). An enum or variant that does not exist is an
error (E0101).

**names.prelude.1** The prelude holds the items every module sees without importing them
([Prelude](prelude.md)), and `assert` ([`assert`](expressions/assert.md)), `unreachable` and
`todo` ([`unreachable` and `todo`](expressions/unreachable.md)).

**names.item.1** The functions of a module have distinct names, and so do its tests (E0103). A
function and a test may share a name.

**names.item.2** Functions, structs, enums, traits and imports share one namespace: no two of them
in a module have the same name (E0103). An item with the name of one of the prelude's shadows it
in the module ([Modules](modules.md)).

**names.reserved.1** A name that starts with `__` is reserved to the compiler and the prelude:
only they declare one. A program that declares one is an error (E0114): an item, a variant, a
field, a method, a parameter, a type or const parameter, a local (a field pattern's shorthand
included), a label, an effect's name in a signature, a module (its file or directory) or a
dependency, in its code or in a doc comment's example. Only a mod whose manifest lists the
`runtime` capability (**mod.caps.1**) may name one the prelude declares, such as `__park`
(**task.park.1**): they are what the mods the language's runtimes are made of are built on;
anywhere else naming one is an error too (E0114). `__prelude`, `__core` and `__deps`, which
start the paths of the code the compiler writes (at the prelude's module, at the built-in `core`
mod, and at the dependencies of the mod it is written in), are not a program's to write (E0114).

**names.reserved.2** Three of the prelude's reserved names no mod names, whatever its
capabilities (E0114). Two are for the glue the compiler makes for a type alone: `__rebias`, which
hands a task the `Rc`s a value it is moved owns (**rc.task.2**), and `Buf`'s `__free`, which gives
a buffer's storage back once its elements are dropped. The third is the prelude's own: `Buf`'s
`__set_len`, which says how many of a buffer's places are its elements, whether they hold values
or not.

**names.type.1** A type name must name a type (E0102). The built-in types are `int` and `bool`
([Types](types.md)); the structs and enums the module can name and the prelude's are types too
(written with a path through modules if need be: `mod::shapes::Point`), as are the type
parameters in scope ([Generics](generics.md)) and, in an impl or trait, `Self`.
