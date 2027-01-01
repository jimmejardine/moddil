//! From an object LLVM wrote to the table the runtime unwinds its code by
//! (`moddil_rt::landing`, which gives the table's layout).
//!
//! LLVM's code leaves by `invoke` and `landingpad`, with a personality of ours that nothing
//! calls: the runtime's unwinder finds each landing pad itself, and reads no DWARF. What it
//! needs of each function is here read out of the object, once the code is generated
//! ([`frames`]):
//!
//! - its range, and its name, which the table's object names it by: so a function with
//!   a frame is a global symbol;
//! - where its frame is from its frame pointer (its canonical frame address, and the slot
//!   of each callee-saved register its prologue saved): from the call frame instructions of
//!   its entry in `.eh_frame` (ELF), or from its unwind codes in `.xdata` (COFF), as far as
//!   the prologue's end. A function that keeps no frame pointer is refused;
//! - its call sites with landing pads, from its call-site table (the Itanium ABI's, which
//!   LLVM writes for a personality it does not know, in `.gcc_except_table` or, in a COFF
//!   object, after the function's unwind codes): a pad whose site has an action catches,
//!   one without only cleans up.
//!
//! [`table`] writes them as an object of its own, whose one symbol is the table and whose
//! relocations are the functions' addresses.
//!
//! Read: ELF on x86-64 and AArch64, COFF on x86-64. Not Mach-O (its compact unwind, and its
//! relocations in pairs), nor COFF on AArch64.

use moddil_cast::Fit;
use std::collections::HashMap;

use object::write::{Object as Written, Relocation, StandardSection, Symbol, SymbolSection};
use object::{
    Architecture, BinaryFormat, File, Object, ObjectSection, ObjectSymbol, RelocationEncoding,
    RelocationFlags, RelocationKind, RelocationTarget, SectionIndex, SectionKind, SymbolFlags,
    SymbolKind, SymbolScope,
};

/// A call site with a landing pad: the code it covers and its pad, as offsets from the
/// function's start, and whether the pad catches (or only cleans up).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    /// Where the code it covers starts.
    pub start: u32,
    /// How many bytes it covers.
    pub len: u32,
    /// Its landing pad.
    pub pad: u32,
    /// Whether the pad catches.
    pub catches: bool,
}

/// A function's frame, as the runtime's table says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// The function's symbol.
    pub name: String,
    /// Its code's size, in bytes.
    pub size: u32,
    /// The offset from its frame pointer to its canonical frame address.
    pub cfa: i32,
    /// The callee-saved registers its prologue saved: each one's number (the runtime's
    /// `Regs`' order) and its slot's offset from the frame pointer.
    pub saved: Vec<(u32, i32)>,
    /// Its call sites with landing pads.
    pub sites: Vec<Site>,
}

/// Where a relocated field points: a section and an offset in it.
#[derive(Clone, Copy)]
struct Target {
    section: SectionIndex,
    at: u64,
}

/// What an object says of itself that every reader here asks.
struct Source<'a> {
    file: File<'a>,
    /// Each global function's name, by where it is.
    names: HashMap<(SectionIndex, u64), String>,
}

impl<'a> Source<'a> {
    fn new(bytes: &'a [u8]) -> Result<Source<'a>, String> {
        let file = File::parse(bytes).map_err(|e| format!("reading an object: {e}"))?;
        let mut names = HashMap::new();
        for s in file.symbols() {
            if let (true, true, Some(section), Ok(name)) = (
                s.is_global(),
                s.is_definition(),
                s.section_index(),
                s.name(),
            ) {
                names.insert((section, s.address()), name.to_string());
            }
        }
        Ok(Source { file, names })
    }

    /// The data of section `name`, its index and where each of its relocated fields points.
    fn section(&self, name: &str) -> Result<Option<Section<'a>>, String> {
        let Some(s) = self.file.section_by_name(name) else {
            return Ok(None);
        };
        let data = s.data().map_err(|e| format!("reading `{name}`: {e}"))?;
        let mut targets = HashMap::new();
        for (at, r) in s.relocations() {
            let RelocationTarget::Symbol(k) = r.target() else {
                continue;
            };
            let symbol = self
                .file
                .symbol_by_index(k)
                .map_err(|e| format!("a relocation of `{name}`: {e}"))?;
            // A symbol defined elsewhere (the personality) points nowhere here.
            let Some(section) = symbol.section_index() else {
                continue;
            };
            let mut to = symbol.address().cast_signed() + r.addend();
            if r.has_implicit_addend() {
                to += i64::from(word(data, at.fit::<usize>())?.cast_signed());
            }
            targets.insert(
                at,
                Target {
                    section,
                    at: to.cast_unsigned(),
                },
            );
        }
        Ok(Some(Section { data, targets }))
    }

    /// The name of the function at `to`.
    fn name(&self, to: Target) -> Result<String, String> {
        self.names
            .get(&(to.section, to.at))
            .cloned()
            .ok_or_else(|| "a function with a frame that is not a global symbol".to_string())
    }

    /// The data of the section `to` is in, from `to` on.
    fn data_at(&self, to: Target) -> Result<&'a [u8], String> {
        let s = self
            .file
            .section_by_index(to.section)
            .map_err(|e| e.to_string())?;
        let data = s.data().map_err(|e| e.to_string())?;
        data.get(to.at.fit::<usize>()..)
            .ok_or_else(|| "a pointer past its section".to_string())
    }
}

/// A section's bytes and where its relocated fields point, by the field's offset.
struct Section<'a> {
    data: &'a [u8],
    targets: HashMap<u64, Target>,
}

fn byte(d: &[u8], at: usize) -> Result<u8, String> {
    d.get(at)
        .copied()
        .ok_or_else(|| "an unwind table cut short".to_string())
}

fn half(d: &[u8], at: usize) -> Result<u16, String> {
    Ok(u16::from(byte(d, at)?) | u16::from(byte(d, at + 1)?) << 8)
}

fn word(d: &[u8], at: usize) -> Result<u32, String> {
    Ok(u32::from(half(d, at)?) | u32::from(half(d, at + 2)?) << 16)
}

/// The unsigned LEB128 number at `*at`, which is moved past it.
fn uleb(d: &[u8], at: &mut usize) -> Result<u64, String> {
    let (mut n, mut shift) = (0u64, 0);
    loop {
        let b = byte(d, *at)?;
        *at += 1;
        n |= u64::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Ok(n);
        }
        if shift >= 64 {
            return Err("a number too long".to_string());
        }
    }
}

/// The signed LEB128 number at `*at`, which is moved past it.
fn sleb(d: &[u8], at: &mut usize) -> Result<i64, String> {
    let (mut n, mut shift) = (0i64, 0);
    loop {
        let b = byte(d, *at)?;
        *at += 1;
        n |= i64::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            if shift < 64 && b & 0x40 != 0 {
                n |= -1 << shift;
            }
            return Ok(n);
        }
        if shift >= 64 {
            return Err("a number too long".to_string());
        }
    }
}

/// The call sites with landing pads of the call-site table at the start of `d` (the Itanium
/// ABI's language-specific data, as LLVM writes it).
fn call_sites(d: &[u8]) -> Result<Vec<Site>, String> {
    const OMIT: u8 = 0xff;
    if byte(d, 0)? != OMIT {
        return Err("a call-site table whose landing pads have a base of their own".to_string());
    }
    let mut at = 2;
    if byte(d, 1)? != OMIT {
        uleb(d, &mut at)?;
    }
    let encoding = byte(d, at)?;
    at += 1;
    let len = uleb(d, &mut at)?.fit::<usize>();
    let end = at + len;
    let number = |at: &mut usize| match encoding {
        // DW_EH_PE_uleb128, and DW_EH_PE_udata4.
        0x01 => uleb(d, at).map(|n| n.fit::<u32>()),
        0x03 => {
            *at += 4;
            word(d, *at - 4)
        }
        other => Err(format!("a call-site table encoded as {other:#x}")),
    };
    let mut sites = Vec::new();
    while at < end {
        let (start, len, pad) = (number(&mut at)?, number(&mut at)?, number(&mut at)?);
        let action = uleb(d, &mut at)?;
        if pad != 0 {
            sites.push(Site {
                start,
                len,
                pad,
                catches: action != 0,
            });
        }
    }
    Ok(sites)
}

/// A machine's registers as the runtime's table numbers them.
#[derive(Clone, Copy)]
struct Machine {
    arch: Architecture,
}

impl Machine {
    /// The frame pointer's DWARF number.
    fn dwarf_fp(self) -> u64 {
        match self.arch {
            Architecture::Aarch64 => 29,
            _ => 6,
        }
    }

    /// The table's number of DWARF register `r`, if it is a callee-saved one: `None` for
    /// the return address's column on x86-64.
    fn of_dwarf(self, r: u64) -> Result<Option<u32>, String> {
        let n = match (self.arch, r) {
            // `rbx`, `rbp`, `rdi`, `rsi`, `r12` to `r15`, `xmm6` to `xmm15`.
            (Architecture::X86_64, 3) => 0,
            (Architecture::X86_64, 6) => 1,
            (Architecture::X86_64, 5) => 2,
            (Architecture::X86_64, 4) => 3,
            (Architecture::X86_64, 12..=15) => r - 8,
            (Architecture::X86_64, 23..=32) => r - 15,
            (Architecture::X86_64, 16) => return Ok(None),
            // `x19` to `x28`, the frame pointer, the link register, `d8` to `d15`.
            (Architecture::Aarch64, 19..=30) => r - 19,
            (Architecture::Aarch64, 72..=79) => r - 60,
            _ => return Err(format!("a frame that saves register {r}")),
        };
        Ok(Some(n.fit::<u32>()))
    }

    /// The table's number of register `r` of x86-64 as Windows' unwind codes number them.
    fn of_windows(r: u8) -> Result<u32, String> {
        Ok(match r {
            3 => 0,
            5 => 1,
            7 => 2,
            6 => 3,
            12..=15 => u32::from(r) - 8,
            _ => return Err(format!("a frame that saves register {r}")),
        })
    }
}

/// A common information entry of `.eh_frame`: what its frame entries are read by.
struct Cie<'a> {
    data_align: i64,
    /// How a frame entry's addresses are encoded, and its pointer to its call-site table
    /// (`None` if it has none).
    pointer: u8,
    lsda: Option<u8>,
    sized: bool,
    initial: &'a [u8],
}

/// How many bytes a pointer encoded as `encoding` takes.
fn pointer_size(encoding: u8) -> Result<usize, String> {
    Ok(match encoding & 0x0f {
        0x00 | 0x04 | 0x0c => 8,
        0x02 | 0x0a => 2,
        0x03 | 0x0b => 4,
        other => return Err(format!("a pointer encoded as {other:#x}")),
    })
}

fn cie(d: &[u8]) -> Result<Cie<'_>, String> {
    let version = byte(d, 0)?;
    let mut at = 1;
    let from = at;
    while byte(d, at)? != 0 {
        at += 1;
    }
    let augmentation = &d[from..at];
    at += 1;
    uleb(d, &mut at)?;
    let data_align = sleb(d, &mut at)?;
    if version == 1 {
        at += 1;
    } else {
        uleb(d, &mut at)?;
    }
    let mut c = Cie {
        data_align,
        pointer: 0,
        lsda: None,
        sized: augmentation.first() == Some(&b'z'),
        initial: &[],
    };
    if c.sized {
        let len = uleb(d, &mut at)?.fit::<usize>();
        let end = at + len;
        for letter in &augmentation[1..] {
            match letter {
                b'R' => {
                    c.pointer = byte(d, at)?;
                    at += 1;
                }
                b'L' => {
                    c.lsda = Some(byte(d, at)?);
                    at += 1;
                }
                b'P' => {
                    at += 1 + pointer_size(byte(d, at)?)?;
                }
                _ => {}
            }
        }
        at = end;
    } else if !augmentation.is_empty() {
        return Err("a frame's augmentation without its size".to_string());
    }
    c.initial = d.get(at..).ok_or("an unwind table cut short")?;
    Ok(c)
}

/// Where a frame is, as call frame instructions leave it: the register and offset its
/// canonical frame address is said by, and each register saved, with its slot's offset
/// from that address.
#[derive(Default)]
struct Rules {
    cfa: (u64, i64),
    saved: Vec<(u64, i64)>,
}

impl Rules {
    fn save(&mut self, reg: u64, at: i64) {
        self.saved.retain(|s| s.0 != reg);
        self.saved.push((reg, at));
    }

    /// Runs the call frame instructions `d` as far as a prologue goes: to their end, or to
    /// the first of an epilogue's, which keeps or restores a state, or says the canonical
    /// frame address anew once the frame pointer, register `fp`, says it.
    fn run(&mut self, d: &[u8], data_align: i64, fp: u64) -> Result<(), String> {
        let mut at = 0;
        while at < d.len() {
            let op = d[at];
            at += 1;
            let framed = self.cfa.0 == fp;
            match (op >> 6, op & 0x3f) {
                // DW_CFA_restore, DW_CFA_restore_extended, DW_CFA_remember_state; and
                // DW_CFA_def_cfa, DW_CFA_def_cfa_register, DW_CFA_def_cfa_offset of a
                // frame that has its frame pointer.
                (3, _) | (0, 0x06 | 0x0a) => return Ok(()),
                (0, 0x0c..=0x0e) if framed => return Ok(()),
                // DW_CFA_advance_loc, DW_CFA_nop, DW_CFA_AARCH64_negate_ra_state.
                (1, _) | (0, 0x00 | 0x2d) => {}
                // DW_CFA_offset.
                (2, reg) => {
                    let n = uleb(d, &mut at)?.cast_signed();
                    self.save(u64::from(reg), n * data_align);
                }
                // DW_CFA_advance_loc1, 2 and 4.
                (0, 0x02) => at += 1,
                (0, 0x03) => at += 2,
                (0, 0x04) => at += 4,
                // DW_CFA_offset_extended, and its signed form.
                (0, 0x05) => {
                    let reg = uleb(d, &mut at)?;
                    let n = uleb(d, &mut at)?.cast_signed();
                    self.save(reg, n * data_align);
                }
                (0, 0x11) => {
                    let reg = uleb(d, &mut at)?;
                    let n = sleb(d, &mut at)?;
                    self.save(reg, n * data_align);
                }
                // DW_CFA_def_cfa, DW_CFA_def_cfa_register, DW_CFA_def_cfa_offset.
                (0, 0x0c) => self.cfa = (uleb(d, &mut at)?, uleb(d, &mut at)?.cast_signed()),
                (0, 0x0d) => self.cfa.0 = uleb(d, &mut at)?,
                (0, 0x0e) => self.cfa.1 = uleb(d, &mut at)?.cast_signed(),
                // DW_CFA_GNU_args_size.
                (0, 0x2e) => {
                    uleb(d, &mut at)?;
                }
                _ => return Err(format!("a call frame instruction {op:#x}")),
            }
        }
        Ok(())
    }
}

/// The frames of an ELF object: each frame entry of its `.eh_frame`.
fn elf(source: &Source<'_>, machine: Machine) -> Result<Vec<Frame>, String> {
    let Some(eh) = source.section(".eh_frame")? else {
        return Ok(Vec::new());
    };
    let d = eh.data;
    let mut cies = HashMap::new();
    let mut frames = Vec::new();
    let mut at = 0;
    while at + 4 <= d.len() {
        let len = word(d, at)? as usize;
        if len == 0 {
            break;
        }
        if len == 0xffff_ffff {
            return Err("an unwind table of 64-bit entries".to_string());
        }
        let end = at + 4 + len;
        let entry = d.get(..end).ok_or("an unwind table cut short")?;
        let id = word(d, at + 4)? as usize;
        if id == 0 {
            cies.insert(at, cie(&entry[at + 8..])?);
            at = end;
            continue;
        }
        let c = (at + 4)
            .checked_sub(id)
            .and_then(|k| cies.get(&k))
            .ok_or("a frame entry without its common entry")?;
        let size = pointer_size(c.pointer)?;
        let mut p = at + 8;
        let start = *eh
            .targets
            .get(&(p as u64))
            .ok_or("a frame entry whose function is not relocated")?;
        let name = source.name(start)?;
        let range = match size {
            4 => word(d, p + size)?,
            _ => return Err("a frame entry whose range is not 32 bits".to_string()),
        };
        p += 2 * size;
        let mut sites = Vec::new();
        if c.sized {
            let n = uleb(d, &mut p)?.fit::<usize>();
            if c.lsda.is_some()
                && let Some(&to) = eh.targets.get(&(p as u64))
            {
                sites = call_sites(source.data_at(to)?)?;
            }
            p += n;
        }
        let mut rules = Rules::default();
        rules.run(c.initial, c.data_align, machine.dwarf_fp())?;
        rules.run(&entry[p..], c.data_align, machine.dwarf_fp())?;
        if rules.cfa.0 != machine.dwarf_fp() {
            return Err(format!("`{name}` keeps no frame pointer"));
        }
        let cfa = rules.cfa.1;
        let mut saved = Vec::new();
        for (reg, slot) in rules.saved {
            if let Some(n) = machine.of_dwarf(reg)? {
                saved.push((n, (slot + cfa).fit::<i32>()));
            }
        }
        frames.push(Frame {
            name,
            size: range,
            cfa: cfa.fit::<i32>(),
            saved,
            sites,
        });
        at = end;
    }
    Ok(frames)
}

/// What a prologue does, as one of Windows' unwind codes says it.
enum Step {
    Push(u8),
    Alloc(u32),
    SetFp,
    Save(u32, u32),
}

/// The frames of a COFF object for x86-64: each function of its `.pdata`, by its unwind
/// codes in `.xdata`, which its call-site table follows.
fn coff(source: &Source<'_>) -> Result<Vec<Frame>, String> {
    let (Some(pdata), Some(xdata)) = (source.section(".pdata")?, source.section(".xdata")?) else {
        return Ok(Vec::new());
    };
    let mut frames = Vec::new();
    for k in 0..pdata.data.len() / 12 {
        let field = |n: usize| {
            pdata
                .targets
                .get(&((12 * k + 4 * n) as u64))
                .copied()
                .ok_or("a function's entry that is not relocated")
        };
        let (start, end, info) = (field(0)?, field(1)?, field(2)?);
        let name = source.name(start)?;
        let d = xdata
            .data
            .get(info.at.fit::<usize>()..)
            .ok_or("unwind codes past their section")?;
        let flags = byte(d, 0)? >> 3;
        if flags & 4 != 0 {
            return Err(format!("`{name}`'s unwind codes are chained"));
        }
        let count = usize::from(byte(d, 2)?);
        let (register, offset) = (byte(d, 3)? & 0x0f, i64::from(byte(d, 3)? >> 4) * 16);
        if register != 5 {
            return Err(format!("`{name}` keeps no frame pointer"));
        }
        // The codes are listed last first.
        let mut steps = Vec::new();
        let mut c = 0;
        while c < count {
            let code = byte(d, 4 + 2 * c + 1)?;
            let (op, info) = (code & 0x0f, code >> 4);
            let next = |n: usize| half(d, 4 + 2 * (c + n));
            let far = || Ok::<u32, String>(u32::from(next(1)?) | u32::from(next(2)?) << 16);
            let (step, slots) = match op {
                0 => (Step::Push(info), 1),
                1 if info == 0 => (Step::Alloc(u32::from(next(1)?) * 8), 2),
                1 => (Step::Alloc(far()?), 3),
                2 => (Step::Alloc(u32::from(info) * 8 + 8), 1),
                3 => (Step::SetFp, 1),
                4 => (
                    Step::Save(Machine::of_windows(info)?, u32::from(next(1)?) * 8),
                    2,
                ),
                5 => (Step::Save(Machine::of_windows(info)?, far()?), 3),
                8 => (Step::Save(u32::from(info) + 2, u32::from(next(1)?) * 16), 2),
                9 => (Step::Save(u32::from(info) + 2, far()?), 3),
                other => return Err(format!("`{name}` has an unwind code {other}")),
            };
            steps.push(step);
            c += slots;
        }
        // How far below the return address's slot the stack pointer is, as the prologue
        // goes; a slot is said from the canonical frame address, 8 above that slot.
        let mut depth = 0i64;
        let mut at_fp = None;
        let mut pushed = Vec::new();
        let mut stored = Vec::new();
        for step in steps.iter().rev() {
            match *step {
                Step::Push(r) => {
                    depth += 8;
                    pushed.push((Machine::of_windows(r)?, -8 - depth));
                }
                Step::Alloc(n) => depth += i64::from(n),
                Step::SetFp => at_fp = Some(depth),
                Step::Save(r, off) => stored.push((r, i64::from(off))),
            }
        }
        let at_fp = at_fp.ok_or_else(|| format!("`{name}` keeps no frame pointer"))?;
        let cfa = 8 + at_fp - offset;
        let mut saved: Vec<(u32, i32)> = pushed
            .into_iter()
            .map(|(r, slot)| (r, (slot + cfa).fit::<i32>()))
            .collect();
        saved.extend(
            stored
                .into_iter()
                .map(|(r, off)| (r, (-8 - depth + off + cfa).fit::<i32>())),
        );
        let mut sites = Vec::new();
        if flags & 3 != 0 {
            let after = 4 + 2 * ((count + 1) & !1) + 4;
            sites = call_sites(d.get(after..).ok_or("unwind codes cut short")?)?;
        }
        frames.push(Frame {
            name,
            size: (end.at - start.at).fit::<u32>(),
            cfa: cfa.fit::<i32>(),
            saved,
            sites,
        });
    }
    Ok(frames)
}

/// The frame of each function of `object` that has one, in the object's order.
///
/// # Errors
///
/// An object in a format or for a machine not read here, a function that keeps no frame
/// pointer or is not a global symbol, and unwind information in a form LLVM is not known to
/// write.
pub fn frames(object: &[u8]) -> Result<Vec<Frame>, String> {
    let source = Source::new(object)?;
    let arch = source.file.architecture();
    match (source.file.format(), arch) {
        (BinaryFormat::Elf, Architecture::X86_64 | Architecture::Aarch64) => {
            elf(&source, Machine { arch })
        }
        (BinaryFormat::Coff, Architecture::X86_64) => coff(&source),
        (format, arch) => Err(format!(
            "the frames of a {format:?} object for {arch:?} are not read yet"
        )),
    }
}

/// The table of `object`'s frames (`moddil_rt::landing`'s layout), as an object of the same
/// format whose symbol `symbol` is the table: each function's address in it is a relocation
/// against the function's symbol.
///
/// # Errors
///
/// As [`frames`]'s.
pub fn table(object: &[u8], symbol: &str) -> Result<Vec<u8>, String> {
    let frames = frames(object)?;
    let file = File::parse(object).map_err(|e| format!("reading an object: {e}"))?;
    let mut out = Written::new(file.format(), file.architecture(), file.endianness());
    out.mangling = object::write::Mangling::None;
    let mut data = Vec::new();
    data.extend((frames.len() as u64).to_le_bytes());
    let mut starts = Vec::new();
    for f in &frames {
        starts.push((data.len() as u64, f.name.as_str()));
        data.extend(0u64.to_le_bytes());
        data.extend(f.size.to_le_bytes());
        data.extend(f.cfa.to_le_bytes());
        data.extend(f.saved.len().fit::<u32>().to_le_bytes());
        data.extend(f.sites.len().fit::<u32>().to_le_bytes());
        for (reg, slot) in &f.saved {
            data.extend(reg.to_le_bytes());
            data.extend(slot.to_le_bytes());
        }
        for s in &f.sites {
            for n in [s.start, s.len, s.pad, u32::from(s.catches)] {
                data.extend(n.to_le_bytes());
            }
        }
    }
    let section = out.section_id(StandardSection::ReadOnlyDataWithRel);
    let named = |name: &str, kind| Symbol {
        name: name.as_bytes().to_vec(),
        value: 0,
        size: 0,
        kind,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Undefined,
        flags: SymbolFlags::None,
    };
    let id = out.add_symbol(named(symbol, SymbolKind::Data));
    let at = out.add_symbol_data(id, section, &data, 8);
    for (offset, name) in starts {
        let function = out.add_symbol(named(name, SymbolKind::Text));
        out.add_relocation(
            section,
            Relocation {
                offset: at + offset,
                symbol: function,
                addend: 0,
                flags: RelocationFlags::Generic {
                    kind: RelocationKind::Absolute,
                    encoding: RelocationEncoding::Generic,
                    size: 64,
                },
            },
        )
        .map_err(|e| format!("writing a table of frames: {e}"))?;
    }
    if file.format() == BinaryFormat::Elf {
        // The stack of a program linked with it is not executable.
        out.add_section(Vec::new(), b".note.GNU-stack".to_vec(), SectionKind::Note);
    }
    out.write()
        .map_err(|e| format!("writing a table of frames: {e}"))
}
