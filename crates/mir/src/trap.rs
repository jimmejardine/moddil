//! Why a program traps: the classes every check that can trap names (a [`Statement::Assert`]
//! or a [`Terminator::Trap`]), and how each is named in messages.
//!
//! [`Statement::Assert`]: crate::Statement::Assert
//! [`Terminator::Trap`]: crate::Terminator::Trap

use std::fmt;

/// Why a program traps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum TrapClass {
    /// Integer overflow: arithmetic, negation or a shift.
    Overflow,
    /// Integer division or remainder by zero.
    DivisionByZero,
    /// Calls nested too deeply.
    StackOverflow,
    /// A failed `assert`.
    Assertion,
    /// An index out of bounds.
    IndexOutOfBounds,
    /// More elements pushed into a `Buf` than its capacity.
    CapacityExceeded,
    /// Compile-time evaluation that ran out of its steps.
    OutOfFuel,
    /// Every task waits, and nothing can wake one (`task.sched.1`).
    Deadlock,
    /// A `requires` that does not hold: the caller's bug, reported at the call.
    Precondition,
    /// An `ensures` that does not hold: the function's bug.
    Postcondition,
    /// A struct's `invariant` that does not hold, after a literal made it or a method taking
    /// `&mut self` changed it (`contract.invariant.1`).
    Invariant,
    /// A refinement's predicate that does not hold of a value a function of its base's trait
    /// made or changed (`refine.base.2`).
    Refinement,
    /// An error that `?!` said cannot happen.
    Unexpected,
    /// `unreachable("reason")` reached: a broken invariant (`expr.unreachable.1`).
    Unreachable,
    /// What waits for a runtime: a `select` on an operation other than the prelude's
    /// (`task.select.3`).
    Unimplemented,
    /// A check the compiler proved cannot fail, kept to be checked (`crate::proven`): it
    /// failing is a bug in the compiler.
    Proven,
}

impl TrapClass {
    /// Whether no isolated scope takes the trap (`task.isolate.1`): a refinement's predicate
    /// or a struct's invariant that does not hold is of a value that may live outside the
    /// scope, which would go on holding it once the scope had failed with `Trapped`.
    pub fn ends_the_program(self) -> bool {
        matches!(self, TrapClass::Refinement | TrapClass::Invariant)
    }

    /// How the trap is named in messages and conformance tests: `overflow`.
    pub fn name(self) -> &'static str {
        match self {
            TrapClass::Overflow => "overflow",
            TrapClass::DivisionByZero => "division by zero",
            TrapClass::StackOverflow => "stack overflow",
            TrapClass::Assertion => "assertion failed",
            TrapClass::IndexOutOfBounds => "index out of bounds",
            TrapClass::CapacityExceeded => "capacity exceeded",
            TrapClass::OutOfFuel => "out of fuel",
            TrapClass::Deadlock => "deadlock",
            TrapClass::Precondition => "precondition broken",
            TrapClass::Postcondition => "postcondition broken",
            TrapClass::Invariant => "invariant broken",
            TrapClass::Refinement => "refinement broken",
            TrapClass::Unexpected => "unexpected error",
            TrapClass::Unreachable => "unreachable",
            TrapClass::Unimplemented => "not implemented yet",
            TrapClass::Proven => "a check proven to pass failed (a bug in moddil)",
        }
    }

    /// What a report calls the trap: its name, and the reason it was written with, if it was
    /// with one (`trap.1`): `unreachable: only squares are measured here`.
    pub fn with_reason(self, reason: Option<&str>) -> String {
        match reason {
            Some(r) if !r.is_empty() => format!("{self}: {r}"),
            _ => self.to_string(),
        }
    }
}

impl fmt::Display for TrapClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
