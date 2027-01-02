//! Which part of a program's code a function is compiled in, where the code is an object for each
//! mod that has some of it.

use std::rc::Rc;

use moddil_mir::{Code, Instance, Instances};
use moddil_sema::{FileId, Item, ItemTree, ModId, ProgramFile, Src, Ty};
use sha2::{Digest, Sha256};

/// The unit of the program's own mod: the program's first.
pub const OWN: ModId = ModId::ROOT;

/// The unit of what names no mod: the prelude's functions, and the glue of types no mod
/// declares.
pub const PRELUDE: ModId = ModId::PRELUDE;

/// The mod a thing from `src` is written in, which a derived one has from where its
/// `derive` is: `None` for the prelude's.
fn mod_of(files: &[ProgramFile], src: Src, origin: Option<FileId>) -> Option<ModId> {
    let file = match src {
        Src::File(f) => Some(f),
        Src::Derived => origin,
        Src::Prelude => None,
    };
    files.get(file?.index()).map(|f| f.mod_)
}

/// The mod a function, a test or a closure is written in.
fn mod_of_item(items: &ItemTree, files: &[ProgramFile], item: Item) -> Option<ModId> {
    match item.owner() {
        Item::Fn(f) => {
            let sig = items.fns.get(f)?;
            mod_of(files, sig.src, sig.origin.map(|o| o.file))
        }
        Item::Test(t) => mod_of(files, Src::File(items.tests.get(t)?.file), None),
        Item::Closure(..) => None,
    }
}

/// The mods `ty` names, added to `mods`: those its structs, enums, refinements, traits and
/// closures are written in.
fn mods_of(items: &ItemTree, files: &[ProgramFile], ty: &Ty, mods: &mut Vec<ModId>) {
    let found = std::cell::RefCell::new(Vec::new());
    ty.any(&|t| {
        let of = match t {
            Ty::Adt(a, ..) => (items.adts.get(*a)).and_then(|d| mod_of(files, d.src, None)),
            Ty::Refined(r, ..) => (items.types.get(*r)).and_then(|d| mod_of(files, d.src, None)),
            Ty::Dyn(tr, _) => {
                (items.traits.get(tr.trait_)).and_then(|d| mod_of(files, d.src, None))
            }
            Ty::Closure(c) => mod_of_item(items, files, c.owner),
            Ty::Anon(a) => mod_of_item(items, files, a.owner),
            Ty::Opaque(o) => mod_of_item(items, files, Item::Fn(o.func)),
            _ => None,
        };
        found.borrow_mut().extend(of);
        false
    });
    mods.append(&mut found.into_inner());
}

/// The unit `code`'s function is compiled in: the program's own mod's if it names anything
/// of that mod; or else the mod its item is written in, or the last its type names; the
/// prelude's if it names none.
pub fn unit_of(items: &ItemTree, files: &[ProgramFile], code: &Code) -> ModId {
    let mut named = Vec::new();
    let mut tys = |tys: &[Ty]| {
        for ty in tys {
            mods_of(items, files, ty, &mut named);
        }
    };
    let home = match code {
        Code::Item(Instance { item, targs }) => {
            tys(targs);
            mod_of_item(items, files, *item)
        }
        Code::Drop(ty)
        | Code::Rebias(ty)
        | Code::Shared(ty)
        | Code::AnonThunk(ty, _)
        | Code::CallOnce(ty) => {
            tys(std::slice::from_ref(ty));
            None
        }
        // Compiled with the function C calls through it.
        Code::FromC(f) => mod_of_item(items, files, Item::Fn(*f)),
        Code::KeptThunk(ty, _, args) => {
            tys(std::slice::from_ref(ty));
            tys(args);
            None
        }
    };
    if home == Some(OWN) || named.contains(&OWN) {
        return OWN;
    }
    home.or_else(|| named.into_iter().max()).unwrap_or(PRELUDE)
}

/// Every function a program compiles to, with the name its symbol has in every part, and the unit
/// each is of.
pub struct Division {
    names: Instances,
    /// The unit of each of `names`.
    units: Vec<ModId>,
}

impl Division {
    /// The functions `names` lists, each in its unit ([`unit_of`]).
    pub fn new(names: Instances, items: &ItemTree, files: &[ProgramFile]) -> Rc<Division> {
        let units = (names.iter())
            .map(|(code, _)| unit_of(items, files, code))
            .collect();
        Rc::new(Division { names, units })
    }

    /// The functions, by name.
    pub fn names(&self) -> &Instances {
        &self.names
    }

    /// The units that have some of the code but the program's own, in their order.
    pub fn others(&self) -> Vec<ModId> {
        let mut units: Vec<ModId> = self.units.iter().copied().filter(|u| *u != OWN).collect();
        units.sort_unstable();
        units.dedup();
        units
    }

    /// The unit of `code`'s function: the program's own for one that is not listed.
    pub fn unit(&self, code: &Code) -> ModId {
        self.names.index_of(code).map_or(OWN, |i| self.units[i])
    }

    /// The functions of unit `unit`, each by its index in [`Division::names`], in the order of
    /// their names: a part is the same whatever order the program reaches them in.
    pub fn of_unit(&self, unit: ModId) -> Vec<usize> {
        let mut mine: Vec<usize> = (0..self.names.len())
            .filter(|&i| self.units[i] == unit)
            .collect();
        mine.sort_unstable_by_key(|&i| self.names.symbol(i));
        mine
    }
}

/// Whose a function is, in a part of a program's code.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Whose {
    /// This part's, which the others call by its name.
    Mine,
    /// Another part's.
    Theirs,
    /// One the program's list does not have: this part's alone, defined where it is named.
    Local,
}

/// Which part of a program's code a module is.
pub struct Part {
    all: Rc<Division>,
    /// The unit this module is.
    me: ModId,
}

impl Part {
    /// Unit `me`'s, of the code `all`.
    pub fn new(all: Rc<Division>, me: ModId) -> Part {
        Part { all, me }
    }

    /// The program's functions, by name.
    pub fn names(&self) -> &Instances {
        &self.all.names
    }

    /// Whose `code`'s function is.
    pub fn whose(&self, code: &Code) -> Whose {
        match self.all.names.index_of(code) {
            Some(i) if self.all.units[i] == self.me => Whose::Mine,
            Some(_) => Whose::Theirs,
            None => Whose::Local,
        }
    }

    /// Whether this part defines `code`'s function.
    pub fn has(&self, code: &Code) -> bool {
        self.whose(code) != Whose::Theirs
    }

    /// The name of `code`'s symbol, in every part.
    pub fn symbol(&self, items: &ItemTree, code: &Code) -> String {
        match self.all.names.index_of(code) {
            Some(i) => self.all.names.symbol(i).to_string(),
            None => {
                let mut own = Instances::default();
                let (i, _) = own.reach(items, code);
                own.symbol(i).to_string()
            }
        }
    }

    /// The name of the second form of `code`'s function, which a vtable's slot holds.
    pub fn in_slot(&self, items: &ItemTree, code: &Code) -> String {
        format!("{}$status", self.symbol(items, code))
    }

    /// The name of the slot of the const item whose function is `code`'s, which is of the part
    /// that has the function.
    pub fn const_slot(&self, items: &ItemTree, code: &Code) -> String {
        format!("{}$slot", self.symbol(items, code))
    }
}

/// What is kept of a program built from parts, under the key of the program whole.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Linked {
    /// Each part's key, its name and how many functions it has.
    pub parts: Vec<(String, String, usize)>,
    /// The object of what is the program's alone.
    pub tables: Vec<u8>,
}

impl Linked {
    /// The keys of its parts.
    pub fn keys(self) -> Vec<String> {
        self.parts.into_iter().map(|p| p.0).collect()
    }
}

/// The name of unit `unit`'s part: its mod's, or the prelude's.
pub fn name_of(items: &ItemTree, unit: ModId) -> String {
    match unit {
        PRELUDE => "the prelude".to_string(),
        m => (items.mods.get(m)).map_or_else(|| format!("mod {m}"), |d| d.name.clone()),
    }
}

/// A part's name among those linked together: the mod's, as a symbol has it.
pub fn tag(name: &str) -> String {
    let plain: String = (name.chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let sum = Sha256::digest(name.as_bytes());
    format!(
        "{plain}_{:02x}{:02x}{:02x}{:02x}",
        sum[0], sum[1], sum[2], sum[3]
    )
}

/// Whether a run's code is kept as one object of the program whole, as it is for a program
/// too large to list: `MODDIL_CODE_PARTS=off` says so, for measuring one against the other.
pub fn whole() -> bool {
    static OFF: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| moddil_env::CODE_PARTS.is("off"));
    *OFF
}
