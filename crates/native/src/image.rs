//! An object file's code loaded into this process to run: what a code generator wrote for
//! this machine (LLVM's, or Cranelift's kept from an earlier run), in place of code made in
//! memory. (A built program is linked by the platform's linker.)
//!
//! The object's code and data are copied into one block of memory, in reach of each other,
//! and its relocations applied there. What it leaves undefined (the runtime's functions,
//! the C runtime's) is reached through a word of the block beside a jump through it, as the
//! runtime may be anywhere; a word of the runtime's that code reads is given its address
//! whole. How its code unwinds is its loader's to register, by the symbols it defines.
//!
//! Read: COFF and ELF objects for x86-64.

#![allow(unsafe_code)]

use std::collections::HashMap;

use object::read::{File, Object, ObjectSection, ObjectSymbol, RelocationTarget};
use object::{RelocationFlags, SectionKind, SymbolIndex};

/// An object's code and data in memory, ready to run.
pub struct Image {
    /// The block: freed with the image.
    _memory: region::Allocation,
    /// Each global symbol the object defines, and its address.
    symbols: HashMap<String, usize>,
}

/// A word of the block that holds an address, after a jump through it: 16 bytes.
const SLOT: usize = 16;

/// Where symbol `name`, which the object leaves undefined, is in this process.
fn outside(name: &str) -> Option<usize> {
    if let Some((_, at)) = moddil_rt::symbols().into_iter().find(|(n, _)| *n == name) {
        return Some(at as usize);
    }
    match name {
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
    pub fn load(object: &[u8]) -> Result<Image, String> {
        let file = File::parse(object).map_err(|e| format!("reading an object: {e}"))?;
        if file.architecture() != object::Architecture::X86_64 {
            return Err(format!("loading an object for {:?}", file.architecture()));
        }
        // Where each section goes, and after them a slot for each symbol reached through
        // one: what is undefined, and what code reaches through a word.
        let mut offsets = HashMap::new();
        let mut size = 0usize;
        for section in file.sections().filter(loaded) {
            let align = (section.align() as usize).max(1);
            size = size.next_multiple_of(align);
            offsets.insert(section.index(), size);
            size += section.size() as usize;
        }
        let mut slots: HashMap<SymbolIndex, usize> = HashMap::new();
        size = size.next_multiple_of(SLOT);
        let mut slot = |symbol: SymbolIndex, size: &mut usize| {
            slots.entry(symbol).or_insert_with(|| {
                *size += SLOT;
                *size - SLOT
            });
        };
        for symbol in file.symbols().filter(|s| s.is_undefined()) {
            slot(symbol.index(), &mut size);
        }
        for section in file.sections().filter(loaded) {
            for (_, r) in section.relocations() {
                if let (true, RelocationTarget::Symbol(s)) = (through_word(r.flags()), r.target()) {
                    slot(s, &mut size);
                }
            }
        }
        let mut memory = region::alloc(size.max(1), region::Protection::READ_WRITE_EXECUTE)
            .map_err(|e| format!("memory for an object's code: {e}"))?;
        let base = memory.as_mut_ptr::<u8>();
        // SAFETY: the block is `size` bytes, written here and nowhere else yet.
        let bytes = unsafe { std::slice::from_raw_parts_mut(base, size) };
        for section in file.sections().filter(loaded) {
            if section.kind() == SectionKind::UninitializedData {
                continue;
            }
            let data = section
                .uncompressed_data()
                .map_err(|e| format!("reading an object: {e}"))?;
            let at = offsets[&section.index()];
            bytes[at..at + data.len()].copy_from_slice(&data);
        }
        // Each symbol's address.
        let address = |index: SymbolIndex| -> Result<usize, String> {
            let symbol = file
                .symbol_by_index(index)
                .map_err(|e| format!("reading an object: {e}"))?;
            let name = symbol.name().unwrap_or("");
            if symbol.is_undefined() {
                return outside(name)
                    .ok_or_else(|| format!("`{name}`, which the code calls, is not found"));
            }
            let section = symbol
                .section_index()
                .ok_or_else(|| format!("the symbol `{name}`, in no section"))?;
            let at = offsets
                .get(&section)
                .ok_or_else(|| format!("the symbol `{name}`, in a section that is not loaded"))?;
            let start = file.section_by_index(section).map_or(0, |s| s.address());
            Ok(base as usize + at + (symbol.address() - start) as usize)
        };
        for (&index, &at) in &slots {
            let to = address(index)?;
            // `jmp [rip + 2]`, then the address it jumps to.
            bytes[at..at + 8].copy_from_slice(&[0xff, 0x25, 0x02, 0, 0, 0, 0xcc, 0xcc]);
            bytes[at + 8..at + 16].copy_from_slice(&(to as u64).to_le_bytes());
        }
        for section in file.sections().filter(loaded) {
            let start = offsets[&section.index()];
            for (offset, r) in section.relocations() {
                let RelocationTarget::Symbol(index) = r.target() else {
                    return Err("a relocation against no symbol".to_string());
                };
                let at = start + offset as usize;
                let place = base as usize + at;
                let undefined = file.symbol_by_index(index).is_ok_and(|s| s.is_undefined());
                // An undefined symbol is reached through its slot: its jump for a call or
                // an address near the code, its word for the address itself.
                let near = || -> Result<usize, String> {
                    Ok(match slots.get(&index) {
                        Some(slot) if undefined => base as usize + slot,
                        _ => address(index)?,
                    })
                };
                let read32 =
                    |b: &[u8]| i64::from(i32::from_le_bytes(b[at..at + 4].try_into().expect("4")));
                let read64 = |b: &[u8]| i64::from_le_bytes(b[at..at + 8].try_into().expect("8"));
                let (value, wide) = match r.flags() {
                    // `IMAGE_REL_AMD64_ADDR64`, and `REL32` to `REL32_5`.
                    RelocationFlags::Coff { typ } => match typ.0 {
                        1 => (address(index)? as i64 + read64(bytes), true),
                        typ @ 4..=9 => {
                            let after = i64::from(typ - 4) + 4;
                            (
                                near()? as i64 + read32(bytes) - (place as i64 + after),
                                false,
                            )
                        }
                        typ => return Err(format!("a COFF relocation of type {typ}")),
                    },
                    RelocationFlags::Elf { r_type } => {
                        use object::elf;
                        let addend = r.addend();
                        match r_type {
                            elf::R_X86_64_64 => (address(index)? as i64 + addend, true),
                            elf::R_X86_64_PC32 | elf::R_X86_64_PLT32 => {
                                (near()? as i64 + addend - place as i64, false)
                            }
                            elf::R_X86_64_GOTPCREL
                            | elf::R_X86_64_GOTPCRELX
                            | elf::R_X86_64_REX_GOTPCRELX => {
                                let word = base as usize + slots[&index] + 8;
                                (word as i64 + addend - place as i64, false)
                            }
                            elf::R_X86_64_PC64 => {
                                (address(index)? as i64 + addend - place as i64, true)
                            }
                            r_type => return Err(format!("an ELF relocation of type {r_type}")),
                        }
                    }
                    flags => return Err(format!("a relocation of kind {flags:?}")),
                };
                if wide {
                    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
                } else {
                    let near = i32::try_from(value)
                        .map_err(|_| "a symbol out of its code's reach".to_string())?;
                    bytes[at..at + 4].copy_from_slice(&near.to_le_bytes());
                }
            }
        }
        let mut symbols = HashMap::new();
        for symbol in file.symbols() {
            if symbol.is_global()
                && !symbol.is_undefined()
                && let (Ok(name), Ok(at)) = (symbol.name(), address(symbol.index()))
            {
                symbols.insert(name.to_string(), at);
            }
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
    pub fn symbol(&self, name: &str) -> Result<usize, String> {
        self.symbols
            .get(name)
            .copied()
            .ok_or_else(|| format!("the object has no symbol `{name}`"))
    }
}
