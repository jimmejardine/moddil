//! Object files' code loaded into this process to run: what a code generator wrote for
//! this machine (LLVM's, or Cranelift's kept from an earlier run, a mod's code an object),
//! in place of code made in memory. (A built program is linked by the platform's linker.)
//!
//! The objects' code and data are copied into one block of memory, in reach of each other,
//! and their relocations applied there: a symbol one object leaves undefined and another
//! defines is reached as the object's own are. What none defines (the runtime's functions,
//! the C runtime's) is reached through a word of the block beside a jump through it, as the
//! runtime may be anywhere; a word of the runtime's that code reads is given its address
//! whole, and so is a number the loader gives an object. How the code unwinds is its
//! loader's to register, by the symbols each object defines.
//!
//! Read: COFF and ELF objects for x86-64.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use moddil_mir::CompileError;
use std::collections::HashMap;

use object::read::{File, Object, ObjectSection, ObjectSymbol, RelocationTarget};
use object::{RelocationFlags, SectionKind, SymbolIndex};

/// An object's code and data in memory, ready to run.
pub struct Image {
    /// The block: freed with the image.
    _memory: region::Allocation,
    /// Each global symbol each object defines, and its address.
    symbols: Vec<HashMap<String, usize>>,
}

/// A word of the block that holds an address, after a jump through it: 16 bytes.
const SLOT: usize = 16;

/// Where symbol `name`, which the object leaves undefined, is in this process.
fn outside(name: &str) -> Option<usize> {
    if let Some((_, at)) = moddil_rt::symbols().into_iter().find(|(n, _)| *n == name) {
        return Some(at as usize);
    }
    match name {
        // Written for x86-64 only, as are the objects read here.
        #[cfg(target_arch = "x86_64")]
        "moddil_rt_raise" => return Some(moddil_rt::landing::raise as *const () as usize),
        "memcpy" | "memmove" => return Some(moddil_rt::RtFn::Memmove.address() as usize),
        _ => {}
    }
    if let Some(at) = moddil_ffi::lookup(name) {
        return Some(at as usize);
    }
    probe(name)
}

/// The stack probe a Windows function with a large frame calls, which is the C runtime's
/// static library's and `ntdll.dll`'s.
#[cfg(windows)]
fn probe(name: &str) -> Option<usize> {
    use std::sync::OnceLock;
    static NTDLL: OnceLock<Option<libloading::Library>> = OnceLock::new();
    if name != "__chkstk" {
        return None;
    }
    // SAFETY: a system library, already loaded into every process; only an address is taken.
    let lib = NTDLL.get_or_init(|| unsafe { libloading::Library::new("ntdll.dll").ok() });
    let lib = lib.as_ref()?;
    // SAFETY: as above.
    unsafe { lib.get::<*const u8>(b"__chkstk").ok().map(|s| *s as usize) }
}

#[cfg(not(windows))]
fn probe(_: &str) -> Option<usize> {
    None
}

/// Whether a section is one a running program reads: its code and data, not its unwind
/// tables, which LLVM's loader reads from the object.
fn loaded(section: &object::read::Section<'_, '_>) -> bool {
    let kept = matches!(
        section.kind(),
        SectionKind::Text
            | SectionKind::Data
            | SectionKind::ReadOnlyData
            | SectionKind::ReadOnlyDataWithRel
            | SectionKind::ReadOnlyString
            | SectionKind::UninitializedData
    );
    let name = section.name().unwrap_or("");
    kept && !matches!(
        name,
        ".pdata" | ".xdata" | ".eh_frame" | ".gcc_except_table" | ".drectve" | ".llvm_addrsig"
    ) && !name.starts_with(".debug")
}

/// Whether an ELF relocation of type `r_type` is through a word that holds the address.
fn through_word(flags: RelocationFlags) -> bool {
    use object::elf::{R_X86_64_GOTPCREL, R_X86_64_GOTPCRELX, R_X86_64_REX_GOTPCRELX};
    matches!(
        flags,
        RelocationFlags::Elf { r_type }
            if [R_X86_64_GOTPCREL, R_X86_64_GOTPCRELX, R_X86_64_REX_GOTPCRELX].contains(&r_type)
    )
}

impl Image {
    /// Loads `object`.
    ///
    /// # Errors
    ///
    /// An object that is not read, a symbol found nowhere, or a relocation not applied.
    pub fn load(object: &[u8]) -> Result<Image, CompileError> {
        Image::load_all(&[object], &|_, _| None)
    }

    /// Loads `objects` together, into one block: a symbol one leaves undefined is another's
    /// that defines it (the first that does), reached as its own are. `given(k, name)` is
    /// the value of symbol `name` that object `k` leaves undefined, if the loader has one
    /// for it: a number the object's code and data hold, known only where it is loaded.
    ///
    /// # Errors
    ///
    /// As [`Image::load`]'s.
    pub fn load_all(
        objects: &[&[u8]],
        given: &dyn Fn(usize, &str) -> Option<usize>,
    ) -> Result<Image, CompileError> {
        let mut files = Vec::with_capacity(objects.len());
        for object in objects {
            let file = File::parse(*object)
                .map_err(|e| CompileError::internal(format!("reading an object: {e}")))?;
            if file.architecture() != object::Architecture::X86_64 {
                return Err(CompileError::internal(format!(
                    "loading an object for {:?}",
                    file.architecture()
                )));
            }
            files.push(file);
        }
        // Where each section goes.
        let mut offsets = HashMap::new();
        let mut size = 0usize;
        for (k, file) in files.iter().enumerate() {
            for section in file.sections().filter(loaded) {
                let align = section.align().fit::<usize>().max(1);
                size = size.next_multiple_of(align);
                offsets.insert((k, section.index()), size);
                size += section.size().fit::<usize>();
            }
        }
        // What each object defines for the others: the first to define a name has it.
        let mut defined: HashMap<&str, (usize, SymbolIndex)> = HashMap::new();
        if files.len() > 1 {
            for (k, file) in files.iter().enumerate() {
                for symbol in file.symbols() {
                    if symbol.is_global()
                        && !symbol.is_undefined()
                        && let Ok(name) = symbol.name()
                    {
                        defined.entry(name).or_insert((k, symbol.index()));
                    }
                }
            }
        }
        // After the sections, a slot for each symbol reached through one: what no object
        // defines, and what code reaches through a word.
        let mut slots: HashMap<(usize, SymbolIndex), usize> = HashMap::new();
        size = size.next_multiple_of(SLOT);
        let mut slot = |symbol: (usize, SymbolIndex), size: &mut usize| {
            slots.entry(symbol).or_insert_with(|| {
                *size += SLOT;
                *size - SLOT
            });
        };
        for (k, file) in files.iter().enumerate() {
            for symbol in file.symbols().filter(|s| s.is_undefined()) {
                let elsewhere = symbol.name().is_ok_and(|n| defined.contains_key(n));
                if !elsewhere {
                    slot((k, symbol.index()), &mut size);
                }
            }
            for section in file.sections().filter(loaded) {
                for (_, r) in section.relocations() {
                    if let (true, RelocationTarget::Symbol(s)) =
                        (through_word(r.flags()), r.target())
                    {
                        slot((k, s), &mut size);
                    }
                }
            }
        }
        let mut memory = region::alloc(size.max(1), region::Protection::READ_WRITE_EXECUTE)
            .map_err(|e| CompileError::internal(format!("memory for an object's code: {e}")))?;
        let base = memory.as_mut_ptr::<u8>();
        // SAFETY: the block is `size` bytes, written here and nowhere else yet.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, size) };
        for (k, file) in files.iter().enumerate() {
            for section in file.sections().filter(loaded) {
                if section.kind() == SectionKind::UninitializedData {
                    continue;
                }
                let data = section
                    .uncompressed_data()
                    .map_err(|e| CompileError::internal(format!("reading an object: {e}")))?;
                let at = offsets[&(k, section.index())];
                bytes[at..at + data.len()].copy_from_slice(&data);
            }
        }
        // Where a symbol an object defines is.
        let own = |k: usize, index: SymbolIndex| -> Result<usize, CompileError> {
            let file = &files[k];
            let symbol = file
                .symbol_by_index(index)
                .map_err(|e| CompileError::internal(format!("reading an object: {e}")))?;
            let name = symbol.name().unwrap_or("");
            let section = symbol.section_index().ok_or_else(|| {
                CompileError::internal(format!("the symbol `{name}`, in no section"))
            })?;
            let at = offsets.get(&(k, section)).ok_or_else(|| {
                CompileError::internal(format!(
                    "the symbol `{name}`, in a section that is not loaded"
                ))
            })?;
            let start = file.section_by_index(section).map_or(0, |s| s.address());
            Ok(base as usize + at + (symbol.address() - start).fit::<usize>())
        };
        // Each symbol's address, and whether it is outside the block.
        let address = |k: usize, index: SymbolIndex| -> Result<(usize, bool), CompileError> {
            let symbol = files[k]
                .symbol_by_index(index)
                .map_err(|e| CompileError::internal(format!("reading an object: {e}")))?;
            if !symbol.is_undefined() {
                return Ok((own(k, index)?, false));
            }
            let name = symbol.name().unwrap_or("");
            if let Some(&(other, index)) = defined.get(name) {
                return Ok((own(other, index)?, false));
            }
            if let Some(value) = given(k, name) {
                return Ok((value, true));
            }
            outside(name).map(|at| (at, true)).ok_or_else(|| {
                CompileError::internal(format!("`{name}`, which the code calls, is not found"))
            })
        };
        for (&(k, index), &at) in &slots {
            let (to, _) = address(k, index)?;
            // `jmp [rip + 2]`, then the address it jumps to.
            bytes[at..at + 8].copy_from_slice(&[0xff, 0x25, 0x02, 0, 0, 0, 0xcc, 0xcc]);
            bytes[at + 8..at + 16].copy_from_slice(&(to as u64).to_le_bytes());
        }
        for (k, file) in files.iter().enumerate() {
            for section in file.sections().filter(loaded) {
                let start = offsets[&(k, section.index())];
                for (offset, r) in section.relocations() {
                    let RelocationTarget::Symbol(index) = r.target() else {
                        return Err(CompileError::internal("a relocation against no symbol"));
                    };
                    let at = start + offset.fit::<usize>();
                    let place = base as usize + at;
                    let far = || Ok::<usize, CompileError>(address(k, index)?.0);
                    // A symbol outside the block is reached through its slot: its jump
                    // for a call or an address near the code, its word for the address
                    // itself.
                    let near = || -> Result<usize, CompileError> {
                        let (to, outside) = address(k, index)?;
                        Ok(match slots.get(&(k, index)) {
                            Some(slot) if outside => base as usize + slot,
                            _ => to,
                        })
                    };
                    let read32 = |b: &[u8]| {
                        i64::from(i32::from_le_bytes(b[at..at + 4].try_into().expect("4")))
                    };
                    let read64 =
                        |b: &[u8]| i64::from_le_bytes(b[at..at + 8].try_into().expect("8"));
                    let (value, wide) = match r.flags() {
                        // `IMAGE_REL_AMD64_ADDR64`, and `REL32` to `REL32_5`.
                        RelocationFlags::Coff { typ } => match typ.0 {
                            1 => (far()?.fit::<i64>() + read64(bytes), true),
                            typ @ 4..=9 => {
                                let after = i64::from(typ - 4) + 4;
                                (
                                    near()?.fit::<i64>() + read32(bytes)
                                        - (place.fit::<i64>() + after),
                                    false,
                                )
                            }
                            typ => {
                                return Err(CompileError::internal(format!(
                                    "a COFF relocation of type {typ}"
                                )));
                            }
                        },
                        RelocationFlags::Elf { r_type } => {
                            use object::elf;
                            let addend = r.addend();
                            match r_type {
                                elf::R_X86_64_64 => (far()?.fit::<i64>() + addend, true),
                                elf::R_X86_64_PC32 | elf::R_X86_64_PLT32 => {
                                    (near()?.fit::<i64>() + addend - place.fit::<i64>(), false)
                                }
                                elf::R_X86_64_GOTPCREL
                                | elf::R_X86_64_GOTPCRELX
                                | elf::R_X86_64_REX_GOTPCRELX => {
                                    let word = base as usize + slots[&(k, index)] + 8;
                                    (word.fit::<i64>() + addend - place.fit::<i64>(), false)
                                }
                                elf::R_X86_64_PC64 => {
                                    (far()?.fit::<i64>() + addend - place.fit::<i64>(), true)
                                }
                                r_type => {
                                    return Err(CompileError::internal(format!(
                                        "an ELF relocation of type {r_type}"
                                    )));
                                }
                            }
                        }
                        flags => {
                            return Err(CompileError::internal(format!(
                                "a relocation of kind {flags:?}"
                            )));
                        }
                    };
                    if wide {
                        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
                    } else {
                        let near = i32::try_from(value).map_err(|_| {
                            CompileError::internal("a symbol out of its code's reach")
                        })?;
                        bytes[at..at + 4].copy_from_slice(&near.to_le_bytes());
                    }
                }
            }
        }
        let mut symbols = Vec::with_capacity(files.len());
        for (k, file) in files.iter().enumerate() {
            let mut of = HashMap::new();
            for symbol in file.symbols() {
                if symbol.is_global()
                    && !symbol.is_undefined()
                    && let (Ok(name), Ok(at)) = (symbol.name(), own(k, symbol.index()))
                {
                    of.insert(name.to_string(), at);
                }
            }
            symbols.push(of);
        }
        Ok(Image {
            _memory: memory,
            symbols,
        })
    }

    /// Whether objects for this machine are ones [`Image::load`] reads.
    pub fn loads() -> bool {
        cfg!(all(
            target_arch = "x86_64",
            any(windows, target_os = "linux")
        ))
    }

    /// The address of global symbol `name`.
    ///
    /// # Errors
    ///
    /// If the object defines no such symbol.
    pub fn symbol(&self, name: &str) -> Result<usize, CompileError> {
        (self.symbols.iter())
            .find_map(|of| of.get(name).copied())
            .ok_or_else(|| CompileError::internal(format!("the object has no symbol `{name}`")))
    }

    /// The address of global symbol `name` of the `k`th object loaded.
    ///
    /// # Errors
    ///
    /// If that object defines no such symbol.
    pub fn symbol_of(&self, k: usize, name: &str) -> Result<usize, CompileError> {
        (self.symbols.get(k))
            .and_then(|of| of.get(name).copied())
            .ok_or_else(|| CompileError::internal(format!("the object has no symbol `{name}`")))
    }
}
