//! Why a backend did not compile a program.

use std::fmt;

use moddil_sema::{Code, Diagnostic, Src};
use moddil_syntax::TextRange;

/// Whose matter it is that a program was not compiled.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    /// The program does what the backend does not compile.
    Unsupported,
    /// The program is larger than the backend can take.
    Limit,
    /// The machine the compiler runs on has not what the backend needs: no LLVM is installed.
    Host,
    /// The compiler's own: a code generator refused what it was given.
    Internal,
}

/// Why a backend did not compile a program: what it met, whose matter that is, and where.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct CompileError {
    fault: Fault,
    what: String,
    at: Option<(Src, TextRange)>,
}

impl CompileError {
    fn new(fault: Fault, what: &dyn fmt::Display) -> CompileError {
        CompileError {
            fault,
            what: what.to_string(),
            at: None,
        }
    }

    /// The backend does not compile `what`, which the program does: a phrase that names it
    /// (``a `select` in a kernel``).
    pub fn unsupported(what: impl fmt::Display) -> CompileError {
        CompileError::new(Fault::Unsupported, &what)
    }

    /// The program is larger than the backend can take: `what` names what there is too much of.
    pub fn limit(what: impl fmt::Display) -> CompileError {
        CompileError::new(Fault::Limit, &what)
    }

    /// This machine has not what the backend needs, as `why` says.
    pub fn host(why: impl fmt::Display) -> CompileError {
        CompileError::new(Fault::Host, &why)
    }

    /// The compiler is at fault, as `why` says.
    pub fn internal(why: impl fmt::Display) -> CompileError {
        CompileError::new(Fault::Internal, &why)
    }

    /// The same error, in the code of `src` at `range`, if it is not known to be in a place
    /// already: what calls the code that failed knows less of where it is. A `range` of no
    /// place (code the compiler made) adds none.
    #[must_use]
    pub fn or_at(mut self, src: Src, range: TextRange) -> CompileError {
        if self.at.is_none() && range != TextRange::default() {
            self.at = Some((src, range));
        }
        self
    }

    /// Whose matter it is.
    #[must_use]
    pub fn fault(&self) -> Fault {
        self.fault
    }

    /// The statement it is in, if it is in one.
    #[must_use]
    pub fn place(&self) -> Option<(Src, TextRange)> {
        self.at
    }

    /// It as a diagnostic, if it is in one of the program's files.
    #[must_use]
    pub fn diagnostic(&self) -> Option<Diagnostic> {
        let (src, range) = self.at?;
        let message = match self.fault {
            Fault::Unsupported => {
                return src
                    .file()
                    .map(|f| Diagnostic::unsupported(range, &self.what).in_file(f));
            }
            Fault::Internal => format!("{} (a bug in moddil)", self.what),
            Fault::Limit | Fault::Host => self.what.clone(),
        };
        Some(Diagnostic::error(Code::I0002, range, message).in_file(src.file()?))
    }
}

/// What it met, without where.
impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.what)
    }
}

impl std::error::Error for CompileError {}

/// The crates beneath the backends (`moddil-layout`) name what of a program they do not do, as
/// text.
impl From<String> for CompileError {
    fn from(what: String) -> CompileError {
        CompileError::unsupported(what)
    }
}

impl From<&str> for CompileError {
    fn from(what: &str) -> CompileError {
        CompileError::unsupported(what)
    }
}

#[cfg(test)]
mod tests {
    use super::{CompileError, Fault};
    use moddil_sema::{Code, FileId, Src};
    use moddil_syntax::TextRange;

    fn range(a: u32, b: u32) -> TextRange {
        TextRange::new(a, b)
    }

    #[test]
    fn an_error_keeps_the_innermost_place() {
        let why = CompileError::unsupported("a thing")
            .or_at(Src::File(FileId::new(1)), TextRange::default())
            .or_at(Src::File(FileId::new(1)), range(3, 5))
            .or_at(Src::File(FileId::new(0)), range(7, 9));
        assert_eq!(why.place(), Some((Src::File(FileId::new(1)), range(3, 5))));
    }

    #[test]
    fn its_diagnostic_says_whose_matter_it_is() {
        let said = |why: CompileError| {
            let d = why
                .or_at(Src::File(FileId::new(1)), range(3, 5))
                .diagnostic();
            let d = d.expect("it is in a file");
            assert_eq!((d.file.index(), d.range), (1, range(3, 5)));
            (d.code, d.message)
        };
        assert_eq!(
            said(CompileError::unsupported("a thing")),
            (Code::I0001, "a thing is not supported yet".to_string())
        );
        assert_eq!(
            said(CompileError::limit("too many things")),
            (Code::I0002, "too many things".to_string())
        );
        assert_eq!(
            said(CompileError::internal("no block")),
            (Code::I0002, "no block (a bug in moddil)".to_string())
        );
    }

    #[test]
    fn one_in_no_file_of_the_program_has_no_diagnostic() {
        assert_eq!(CompileError::host("no LLVM").diagnostic(), None);
        let prelude = CompileError::from("a thing").or_at(Src::Prelude, range(3, 5));
        assert_eq!(prelude.diagnostic(), None);
        assert_eq!(prelude.fault(), Fault::Unsupported);
    }
}
