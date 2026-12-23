//! Data a program holds beside its code (a vtable, a const's frozen value, a text, a table the
//! runtime reads), as bytes and relocations: what a backend writes out, whichever backend it
//! is.
//!
//! A [`Data`] says what the bytes are, how they are aligned, whether the program writes them,
//! the symbol they are exported under if they have one, and each word of them that holds an
//! address, with what it is the address of (`R`: a function or another datum, as whoever
//! builds the description names them). A backend declares what those name, and writes the
//! description out in one place.

/// A datum: its bytes, and the addresses in them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Data<R> {
    name: Option<String>,
    writable: bool,
    align: u32,
    init: Init,
    relocs: Vec<(u32, R)>,
}

/// What a datum holds when the program starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Init {
    /// These bytes.
    Bytes(Vec<u8>),
    /// So many zero bytes.
    Zero(usize),
}

impl<R> Data<R> {
    /// A datum of `bytes`, aligned to `align` bytes, that the program only reads and that has
    /// no name.
    pub fn new(bytes: Vec<u8>, align: u32) -> Self {
        Data {
            name: None,
            writable: false,
            align,
            init: Init::Bytes(bytes),
            relocs: Vec::new(),
        }
    }

    /// A datum of `size` zero bytes, aligned to `align` bytes, that the program writes.
    pub fn zeroed(size: usize, align: u32) -> Self {
        Data {
            name: None,
            writable: true,
            align,
            init: Init::Zero(size),
            relocs: Vec::new(),
        }
    }

    /// A datum of `words`, each a word of `word` bytes, little-endian, aligned as a word.
    pub fn words(words: &[u64], word: u32) -> Self {
        let mut bytes = Vec::with_capacity(words.len() * word as usize);
        for w in words {
            bytes.extend_from_slice(&w.to_le_bytes()[..word as usize]);
        }
        Data::new(bytes, word)
    }

    /// The datum, exported under the symbol `name`.
    #[must_use]
    pub fn named(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// The datum, as one the program writes.
    #[must_use]
    pub fn writable(mut self) -> Self {
        self.writable = true;
        self
    }

    /// The word at byte `at` is the address of `of`.
    pub fn point(&mut self, at: u32, of: R) {
        self.relocs.push((at, of));
    }

    /// Writes the low `n` bytes of `bits` at byte `at`, little-endian.
    ///
    /// # Panics
    ///
    /// If the datum is zeroed, or has no such bytes.
    pub fn put(&mut self, at: u32, bits: u128, n: usize) {
        let Init::Bytes(bytes) = &mut self.init else {
            panic!("bytes written into a zeroed datum");
        };
        let at = at as usize;
        bytes[at..at + n].copy_from_slice(&bits.to_le_bytes()[..n]);
    }

    /// The symbol it is exported under, if it has one.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Whether the program writes it.
    pub fn is_writable(&self) -> bool {
        self.writable
    }

    /// Its alignment, in bytes.
    pub fn align(&self) -> u32 {
        self.align
    }

    /// What it holds when the program starts.
    pub fn init(&self) -> &Init {
        &self.init
    }

    /// Each word that holds an address: where it is, and what it is the address of, in the
    /// order they were said.
    pub fn relocs(&self) -> &[(u32, R)] {
        &self.relocs
    }

    /// The datum with each thing an address is of as `f` gives it, asked in order: a backend's
    /// own name for what the description names.
    ///
    /// # Errors
    ///
    /// The first error `f` gives.
    pub fn map<S, E>(self, mut f: impl FnMut(R) -> Result<S, E>) -> Result<Data<S>, E> {
        let mut relocs = Vec::with_capacity(self.relocs.len());
        for (at, of) in self.relocs {
            relocs.push((at, f(of)?));
        }
        Ok(Data {
            name: self.name,
            writable: self.writable,
            align: self.align,
            init: self.init,
            relocs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_datum_is_bytes_and_the_addresses_in_them() {
        let mut d: Data<&str> = Data::words(&[7, 0, 0x0102], 4);
        d.point(4, "glue");
        assert_eq!(d.align(), 4);
        assert_eq!(
            d.init(),
            &Init::Bytes(vec![7, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0])
        );
        d.put(8, 0xff, 1);
        let d = d.named("table").map(|r| Ok::<_, ()>(r.len())).expect("ok");
        assert_eq!(d.relocs(), [(4, 4)]);
        assert_eq!(d.name(), Some("table"));
        assert!(!d.is_writable());
        assert_eq!(
            d.init(),
            &Init::Bytes(vec![7, 0, 0, 0, 0, 0, 0, 0, 0xff, 1, 0, 0])
        );
        let z: Data<()> = Data::zeroed(24, 16);
        assert!(z.is_writable());
        assert_eq!(z.init(), &Init::Zero(24));
    }
}
