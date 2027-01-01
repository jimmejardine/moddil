//! The capabilities a mod's manifest declares (`mod.caps.1`): what its code may do that a mod
//! without them may not.

use std::fmt;

/// One capability that is checked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Capability {
    /// Foreign code: C functions declared, `core::ffi` named, `[[c]]` parts (`mod.caps.2`).
    Ffi,
    /// `core::os` named (`os.cap.1`).
    Os,
    /// The prelude's `__` items named, which the language's runtimes are built on
    /// (`names.reserved.1`).
    Runtime,
    /// `unsafe` blocks (`mod.caps.1`).
    Unsafe,
}

impl Capability {
    /// Each, in the order of its name.
    pub const ALL: [Capability; 4] = [
        Capability::Ffi,
        Capability::Os,
        Capability::Runtime,
        Capability::Unsafe,
    ];

    /// How a manifest writes it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Capability::Ffi => "ffi",
            Capability::Os => "os",
            Capability::Runtime => "runtime",
            Capability::Unsafe => "unsafe",
        }
    }
}

/// A mod's capabilities. Its text is as a manifest writes them: `["ffi", "unsafe"]`.
#[derive(
    Clone, Copy, Default, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize,
)]
pub struct Capabilities(u8);

impl Capabilities {
    /// Every one.
    pub const ALL: Capabilities = Capabilities(0b1111);

    /// Those a manifest's `names` declare; a name of none of them is another implementation's,
    /// and is not checked.
    pub(crate) fn named(names: &[String]) -> Capabilities {
        let named = |c: &Capability| names.iter().any(|n| n == c.name());
        Capability::ALL.into_iter().filter(named).collect()
    }

    /// Whether `c` is one of them.
    #[must_use]
    pub fn has(self, c: Capability) -> bool {
        self.0 & (1 << c as u8) != 0
    }

    /// Each, in the order of its name.
    pub fn iter(self) -> impl Iterator<Item = Capability> {
        Capability::ALL.into_iter().filter(move |c| self.has(*c))
    }

    /// What the manifest of a mod with these says for it to have `wanted` too, for a
    /// diagnostic.
    #[must_use]
    pub fn declaring(self, wanted: &[Capability]) -> String {
        let all: Capabilities = self.iter().chain(wanted.iter().copied()).collect();
        format!("`capabilities = {all}` under `[mod]`")
    }
}

impl FromIterator<Capability> for Capabilities {
    fn from_iter<I: IntoIterator<Item = Capability>>(caps: I) -> Capabilities {
        Capabilities(caps.into_iter().fold(0, |all, c| all | 1 << c as u8))
    }
}

impl fmt::Display for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<String> = self.iter().map(|c| format!("\"{}\"", c.name())).collect();
        write!(f, "[{}]", names.join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::{Capabilities, Capability};

    #[test]
    fn a_set_lists_what_it_has_and_what_it_wants() {
        let caps = Capabilities::named(&["os".to_string(), "net".to_string()]);
        assert!(caps.has(Capability::Os) && !caps.has(Capability::Ffi));
        assert_eq!(caps.to_string(), r#"["os"]"#);
        assert_eq!(
            caps.declaring(&[Capability::Unsafe, Capability::Ffi]),
            r#"`capabilities = ["ffi", "os", "unsafe"]` under `[mod]`"#
        );
        assert_eq!(
            Capability::ALL.into_iter().collect::<Capabilities>(),
            Capabilities::ALL
        );
    }
}
