//! The functions a program's code is made of, as a backend declares and compiles them.

use std::collections::HashMap;

use moddil_mir::{Body, Code, Instances};
use moddil_sema::{Item, ItemTree, Ty};

/// The functions with a MIR body a backend has declared, each an `F` of its own, and those
/// still to compile. A function is declared once, the first time it is named, in up to two
/// forms: as itself, and as a vtable's slot calls it, where the slot's calls expect a status
/// the function does not return.
pub struct Declared<F> {
    /// Those declared as themselves, in the order first named, each with its symbol's name.
    names: Instances,
    /// Each of them, by its index in `names`.
    own: Vec<F>,
    queue: Vec<usize>,
    in_slots: HashMap<Code, F>,
    slot_queue: Vec<Code>,
}

/// The form of a function to compile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    /// As itself: the index it was declared at.
    Own(usize),
    /// As a vtable's slot calls it.
    InSlot,
}

impl<F> Default for Declared<F> {
    fn default() -> Self {
        Declared {
            names: Instances::default(),
            own: Vec::new(),
            queue: Vec::new(),
            in_slots: HashMap::new(),
            slot_queue: Vec::new(),
        }
    }
}

impl<F: Clone> Declared<F> {
    /// The names of those declared as themselves, which no shim's may be.
    pub fn names(&self) -> &Instances {
        &self.names
    }

    /// `code`'s function as itself, if it is declared.
    pub fn own(&self, code: &Code) -> Option<&F> {
        self.names.index_of(code).map(|i| &self.own[i])
    }

    /// `code`'s function as a vtable's slot calls it, if it is declared so.
    pub fn in_slot(&self, code: &Code) -> Option<&F> {
        self.in_slots.get(code)
    }

    /// The functions declared as a vtable's slot calls them.
    pub fn slots(&self) -> impl Iterator<Item = &Code> {
        self.in_slots.keys()
    }

    /// The symbol to declare `code`'s function by as itself, which is then declared
    /// ([`Declared::declare`]). `part` has the program's names where this is one part of its
    /// code, which every part calls its functions by.
    pub fn name(&mut self, items: &ItemTree, code: &Code, part: Option<&Instances>) -> String {
        let i = match part {
            Some(names) => self.names.reach_as(items, code, names),
            None => self.names.reach(items, code).0,
        };
        self.names.symbol(i).to_string()
    }

    /// The symbol to declare `code`'s function by as a vtable's slot calls it.
    pub fn name_in_slot(&mut self, items: &ItemTree, code: &Code) -> String {
        self.names.in_slot(items, code)
    }

    /// Takes `f` as the function of the code just named ([`Declared::name`]), and gives its
    /// index.
    ///
    /// # Panics
    ///
    /// If that code's function is declared already.
    pub fn declare(&mut self, f: F) -> usize {
        self.own.push(f);
        assert_eq!(self.own.len(), self.names.len(), "one function a name");
        self.own.len() - 1
    }

    /// Queues the function declared at index `i` to be compiled.
    pub fn compile(&mut self, i: usize) {
        self.queue.push(i);
    }

    /// Takes `f` as `code`'s function in the form a vtable's slot calls, to be compiled here
    /// if it is `mine`.
    pub fn declare_in_slot(&mut self, code: &Code, f: F, mine: bool) {
        self.in_slots.insert(code.clone(), f);
        if mine {
            self.slot_queue.push(code.clone());
        }
    }

    /// The next function to compile, if any is left: its code, itself and its form.
    pub fn take_next(&mut self) -> Option<(Code, F, Form)> {
        if let Some(i) = self.queue.pop() {
            return Some((
                self.names.code(i).clone(),
                self.own[i].clone(),
                Form::Own(i),
            ));
        }
        let code = self.slot_queue.pop()?;
        let f = self.in_slots[&code].clone();
        Some((code, f, Form::InSlot))
    }

    /// The names of those declared as themselves, and the code of those declared as a
    /// vtable's slot calls them.
    pub fn into_parts(self) -> (Instances, Vec<Code>) {
        (self.names, self.in_slots.into_keys().collect())
    }
}

/// The types of `body`'s parameters, and of its result.
pub fn types_of(body: &Body) -> (Vec<Ty>, Ty) {
    let params = (body.locals[1..=body.arg_count].iter())
        .map(|l| l.ty.clone())
        .collect();
    (params, body.locals[0].ty.clone())
}

/// Whether `code` is called as a closure is: its captures, and its arguments as one tuple.
pub fn is_closure(code: &Code) -> bool {
    match code {
        Code::Item(inst) => matches!(inst.item, Item::Closure(..)),
        Code::CallOnce(_) => true,
        _ => false,
    }
}
