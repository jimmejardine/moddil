//! The LLVM release backend (`specs/compiler.md`: Backends; roadmap P43). So far it has no
//! lowering: [`eh`] makes, from an object LLVM wrote, the table the runtime unwinds its code
//! by (`moddil_rt::landing`).

pub mod eh;
