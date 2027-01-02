//! Values, and the pointers borrows hold.

use moddil_cast::{Fit, Low};
use moddil_sema::{AdtId, FnId, ItemTree, LangType, Shape, Ty};

/// A value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Value {
    /// An `int`.
    Int(i64),
    /// A sized integer or a float (`num.types.1`): its type and its bits.
    Num(moddil_sema::Num, u128),
    /// A `bool`.
    Bool(bool),
    /// `()`.
    Unit,
    /// A `char`.
    Char(char),
    /// A `&str`: the text it points to. A shared borrow keeps what it points to from changing,
    /// so the text is held, not where it is.
    Str(std::sync::Arc<str>),
    /// A tuple of one or more elements.
    Tuple(Vec<Value>),
    /// An array's elements, in order. A slice borrow points to one, or to a `Buf`.
    Array(Vec<Value>),
    /// A `Buf`: its capacity (and the allocator it came from), and the elements it holds.
    Buf(Cap, Vec<Value>),
    /// A struct (variant 0) or an enum's variant, with its fields in order.
    Adt {
        /// The struct or enum, by its index in the file's item tree.
        adt: AdtId,
        /// The variant.
        variant: u32,
        /// The fields' values.
        fields: Vec<Value>,
    },
    /// A borrow, while the program runs: where it points, and whether it is `&mut`.
    Ref(Pointer, bool),
    /// A `dyn` borrow (`&dyn Time`): where it points, whether it is `&mut`, and the type of what
    /// it points to, which chooses the methods called through it (its **vtable**).
    Dyn(Pointer, bool, Box<Ty>),
    /// A closure: what it captures, in order. Its type says which body it runs.
    Closure(Vec<Value>),
    /// A `dyn` value a `Box<dyn Trait>` owns (`type.box.dyn.1`): the value, and its type, which
    /// chooses the methods called on it. A pointer goes into it by the field index 0.
    Owned(Box<(Value, Ty)>),
    /// The value an `Rc<dyn Trait>` shares (`rc.dyn.1`), with its type, which chooses the
    /// methods called on it through the `dyn`. Unlike [`Value::Owned`] it takes no field
    /// index: its owners of the value's own type read and change it as if it were not there.
    Typed(Box<(Value, Ty)>),
    /// A borrow as reported outside the program (an observed value, a result): what it pointed
    /// to, and whether it was `&mut`.
    Borrowed(Box<Value>, bool),
    /// Nothing: a place not assigned yet, or moved out of.
    Empty,
    /// A pointer C gave (`ffi.extern.1`): its address, kept as it is and passed back to C. What
    /// it points to is read and written there (`ffi.native.2`).
    Foreign(u64),
    /// A Moddil function as a C function pointer (`type.fnptr.1`): it crosses to C as a
    /// callback.
    FnPtr(FnId),
    /// A value kept as its bytes in C's layout, once C has been given a pointer into it
    /// (`ffi.native.1`). Only a place holds one: a value read from a place is never this.
    Pinned(Box<crate::cmem::Pinned>),
}

/// A `Buf`'s capacity, and, if it was made where `with Alloc` installed an allocator
/// (`alloc.with.1`), what that allocator gave for it: the allocator, the allocation, its size and
/// its alignment, as `__free_by` takes them. The interpreter keeps values, not bytes: it calls
/// the allocator so that it counts what is made and freed, and the elements stay here.
#[derive(Clone, Debug)]
pub struct Cap {
    pub(crate) n: usize,
    pub(crate) owner: Option<Box<Value>>,
    /// Whether its storage is not made yet (`Buf::__unmade`): the first room it is given comes
    /// from the allocator in scope then, not from the one it was made with (`alloc.try.1`).
    pub(crate) unmade: bool,
    /// The bytes its elements were kept as where it last was, if C was given a pointer to
    /// them (`ffi.native.1`): where it comes to rest, they are kept there again, so that
    /// moving it leaves C's pointer good, as in native code.
    pub(crate) home: Home,
}

/// A moved `Buf`'s bytes in C's layout ([`Cap::home`]). Only a `Buf` on its way from one place
/// to another has them (one read from a place, a copy of what stays there, has none), so a
/// copy of it is the interpreter's own, made on that way: the bytes go with the copy.
#[derive(Debug, Default)]
pub(crate) struct Home(std::sync::Mutex<Option<Box<crate::cmem::Pinned>>>);

impl Home {
    /// `bytes` as a buffer's home.
    pub(crate) fn new(bytes: Box<crate::cmem::Pinned>) -> Home {
        Home(std::sync::Mutex::new(Some(bytes)))
    }

    /// The bytes, taken from it.
    pub(crate) fn take(&self) -> Option<Box<crate::cmem::Pinned>> {
        self.0.lock().ok()?.take()
    }
}

impl Clone for Home {
    fn clone(&self) -> Home {
        Home(std::sync::Mutex::new(self.take()))
    }
}

impl Cap {
    /// A capacity of `n`, from the default allocator.
    pub(crate) fn new(n: usize) -> Cap {
        Cap {
            n,
            owner: None,
            unmade: false,
            home: Home::default(),
        }
    }
}

// Two buffers are alike by their capacity: where they came from is not part of their value.
impl PartialEq for Cap {
    fn eq(&self, other: &Cap) -> bool {
        self.n == other.n
    }
}

impl Eq for Cap {}

impl std::hash::Hash for Cap {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.n.hash(h);
    }
}

/// The field and element indices from a local to a place in it. A path of a few steps, as
/// most are, is kept in the pointer: making or copying one allocates nothing.
pub(crate) type Path = smallvec::SmallVec<[u32; 4]>;

/// Where a borrow points: a local of a frame of a task, and a path of field indices into it.
/// Only the frame stack makes one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Pointer {
    pub(crate) task: usize,
    pub(crate) frame: usize,
    pub(crate) local: u32,
    pub(crate) path: Path,
    /// For a borrow of part of an array or slice (`expr.slice.1`): where the part starts in
    /// the array at `path`, and how long it is.
    pub(crate) span: Option<(u32, u32)>,
}

impl Value {
    /// Which of `members`, an error set's, this is a value of: the first it can be, as a value
    /// does not say which refinement of its type it is of. None once it is moved out.
    pub(crate) fn member<'t>(
        &self,
        items: &ItemTree,
        mut members: impl Iterator<Item = &'t Ty>,
    ) -> Option<usize> {
        if *self == Value::Empty {
            return None;
        }
        members.position(|m| self.can_be(items, m))
    }

    /// Whether this can be a value of `ty`, as far as it says.
    fn can_be(&self, items: &ItemTree, ty: &Ty) -> bool {
        let all = |xs: &[Value], ts: &[Ty]| {
            xs.len() == ts.len() && xs.iter().zip(ts).all(|(x, t)| x.can_be(items, t))
        };
        match (self, &items.plain(&ty.split_unit().0)) {
            // Moved out of: what it was is not known.
            (Value::Empty, _) => true,
            (Value::Int(_), t) => *t == Ty::Int,
            (Value::Num(n, _), t) => *t == Ty::Num(*n),
            (Value::Bool(_), t) => *t == Ty::Bool,
            (Value::Unit, t) => *t == Ty::Unit,
            (Value::Char(_), t) => *t == Ty::Char,
            (Value::Str(_), t) => matches!(t, Ty::Ref(_, s) if **s == Ty::Str),
            (Value::Tuple(xs), Ty::Tuple(ts)) => all(xs, ts),
            (Value::Array(xs), Ty::Array(t, _)) | (Value::Buf(_, xs), Ty::Buf(t)) => {
                xs.first().is_none_or(|x| x.can_be(items, t))
            }
            (
                Value::Adt {
                    adt,
                    variant,
                    fields,
                },
                t @ Ty::Adt(a, ..),
            ) => adt == a && all(fields, &items.field_types(t, *variant)),
            (Value::Tuple(_) | Value::Array(_) | Value::Buf(..) | Value::Adt { .. }, _) => false,
            (Value::Closure(_), t) => matches!(t, Ty::Closure(_) | Ty::Anon(_)),
            (_, t) => !matches!(
                t,
                Ty::Int | Ty::Num(_) | Ty::Bool | Ty::Unit | Ty::Char | Ty::Tuple(_)
            ),
        }
    }

    /// Whether dropping this runs nothing, whatever its type: it has no fields, elements or
    /// captures, and owns no `dyn` value (`Dispatch::drop_glue` gives no calls for it).
    pub(crate) fn holds_nothing_to_drop(&self) -> bool {
        !matches!(
            self,
            Value::Owned(_)
                | Value::Typed(_)
                | Value::Adt { .. }
                | Value::Tuple(_)
                | Value::Array(_)
                | Value::Buf(..)
                | Value::Closure(_)
        )
    }

    /// The `int` this is.
    pub(crate) fn as_int(&self) -> i64 {
        match self {
            Value::Int(i) => *i,
            other => unreachable!("expected an int, found {other:?}"),
        }
    }

    /// The value as written in Moddil source and in `// =>` expectations: `3`, `-1`, `true`,
    /// `()`, `(1, true)`, `Point { x: 1, y: 2 }`, `Shape::Circle(3)`, `&3`.
    pub fn render(&self, items: &ItemTree) -> String {
        match self {
            Value::Int(v) => v.to_string(),
            Value::Num(n, bits) => crate::num::text(*n, *bits),
            Value::Bool(v) => v.to_string(),
            Value::Unit => "()".to_string(),
            // A C pointer: its address, which differs from run to run.
            Value::Foreign(a) => format!("{a:#x}"),
            Value::FnPtr(f) => format!("fn#{f}"),
            Value::Char(c) => format!("{c:?}"),
            Value::Str(s) => format!("{:?}", &**s),
            Value::Array(xs) | Value::Buf(_, xs) => {
                let xs: Vec<String> = xs.iter().map(|x| x.render(items)).collect();
                format!("[{}]", xs.join(", "))
            }
            // A `String` is shown as its text, in quotes.
            Value::Adt { adt, .. } if items.lang(LangType::String) == Some(*adt) => {
                format!("{:?}", string_text(items, self).unwrap_or_default())
            }
            // A `Vec` is shown as the literal that makes one.
            Value::Adt { adt, fields, .. }
                if items.lang(LangType::Vec) == Some(*adt) && fields.len() == 1 =>
            {
                fields[0].render(items)
            }
            Value::Tuple(xs) if xs.len() == 1 => format!("({},)", xs[0].render(items)),
            Value::Tuple(xs) => {
                let xs: Vec<String> = xs.iter().map(|x| x.render(items)).collect();
                format!("({})", xs.join(", "))
            }
            Value::Adt {
                adt,
                variant,
                fields,
            } => {
                let path = items.adts[*adt].path(*variant);
                let def = items.variant(*adt, *variant);
                match def.shape {
                    Shape::Unit => path,
                    Shape::Tuple => {
                        let xs: Vec<String> = fields.iter().map(|x| x.render(items)).collect();
                        format!("{path}({})", xs.join(", "))
                    }
                    Shape::Named => {
                        let xs: Vec<String> = def
                            .fields
                            .iter()
                            .zip(fields)
                            .map(|(f, x)| format!("{}: {}", f.name, x.render(items)))
                            .collect();
                        format!("{path} {{ {} }}", xs.join(", "))
                    }
                }
            }
            Value::Borrowed(v, true) => format!("&mut {}", v.render(items)),
            Value::Borrowed(v, false) => format!("&{}", v.render(items)),
            Value::Ref(..) | Value::Dyn(..) => "&…".to_string(),
            Value::Closure(_) => "{closure}".to_string(),
            Value::Owned(o) | Value::Typed(o) => o.0.render(items),
            Value::Empty => "<moved>".to_string(),
            Value::Pinned(p) => format!("{p:?}"),
        }
    }
}

/// The prelude's struct or enum `name`.
fn prelude_adt(items: &ItemTree, key: LangType) -> AdtId {
    items.lang(key).expect("a prelude type")
}

/// The text of a prelude `String` value (`text.string.inline.1`): its bytes, inline or on the
/// heap; `None` if `v` is not one.
pub(crate) fn string_text(items: &ItemTree, v: &Value) -> Option<String> {
    let Value::Adt { adt, fields, .. } = v else {
        return None;
    };
    if *adt != prelude_adt(items, LangType::String) {
        return None;
    }
    let Some(Value::Adt {
        variant,
        fields: repr,
        ..
    }) = fields.first()
    else {
        return None;
    };
    let byte = |b: &Value| match b {
        Value::Num(_, b) => (*b).low::<u8>(),
        _ => 0,
    };
    let bytes: Vec<u8> = match (*variant, repr.as_slice()) {
        (0, [Value::Array(xs), Value::Num(_, n)]) => {
            xs.iter().take(*n as usize).map(byte).collect()
        }
        (_, [Value::Buf(_, xs)]) => xs.iter().map(byte).collect(),
        _ => return None,
    };
    String::from_utf8(bytes).ok()
}

/// A prelude `String` value holding `text`: inline if it fits in 23 bytes, else on the heap.
pub(crate) fn make_string(items: &ItemTree, text: &str) -> Value {
    let byte = |b: u8| Value::Num(moddil_sema::Num::U8, u128::from(b));
    let bytes = text.as_bytes();
    let repr = if bytes.len() <= 23 {
        let mut xs: Vec<Value> = bytes.iter().map(|&b| byte(b)).collect();
        xs.resize(23, byte(0));
        Value::Adt {
            adt: prelude_adt(items, LangType::StringRepr),
            variant: 0,
            fields: vec![Value::Array(xs), byte(bytes.len().fit::<u8>())],
        }
    } else {
        Value::Adt {
            adt: prelude_adt(items, LangType::StringRepr),
            variant: 1,
            fields: vec![Value::Buf(
                Cap::new(bytes.len()),
                bytes.iter().map(|&b| byte(b)).collect(),
            )],
        }
    };
    Value::Adt {
        adt: prelude_adt(items, LangType::String),
        variant: 0,
        fields: vec![repr],
    }
}
