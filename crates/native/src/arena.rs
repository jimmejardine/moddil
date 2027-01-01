//! The memory of a module run in process: one reservation of address space, in three parts (its
//! code, its constants and its data), each committed as the module fills it.
//!
//! `cranelift-jit` resolves a reference from one of a module's symbols to another (a function
//! taking the address of a string's bytes, of a vtable, of a task's code) as a 32-bit
//! displacement on x86-64 and as an `adrp` on AArch64, and panics where the two are further
//! apart than that reaches. Here they never are: the whole reservation is smaller than 2 GiB,
//! which both reach. What is outside it (the runtime, a C library) the code reaches by an
//! absolute address, or through a veneer beside the function that calls it.
//!
//! Reserving costs address space only. A part's pages are committed, a chunk at a time, as
//! they are needed, and the reservation is given back when the arena is dropped.

#![allow(unsafe_code)]

use std::io;

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider};
use cranelift_module::{ModuleError, ModuleResult};

/// How much room each part of a module's memory has. Three of them are 1.5 GiB: no two
/// addresses in an arena are 2 GiB apart.
pub(crate) const PART: usize = 512 << 20;

/// How much of a part is committed at a time, at least.
const CHUNK: usize = 64 << 10;

/// What a part holds, in the order the parts lie in the arena.
#[derive(Clone, Copy)]
enum Kind {
    Code,
    Constants,
    Data,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::Code, Kind::Constants, Kind::Data];

    fn of(kind: &JITMemoryKind) -> Kind {
        match kind {
            JITMemoryKind::Executable => Kind::Code,
            JITMemoryKind::ReadOnly => Kind::Constants,
            JITMemoryKind::Writable => Kind::Data,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Code => "code",
            Kind::Constants => "constants",
            Kind::Data => "data",
        }
    }
}

/// One part of an arena, filled from its start. Offsets are from the part's start.
#[derive(Clone, Copy, Default)]
struct Part {
    /// Where the next allocation goes.
    filled: usize,
    /// Where its committed pages end.
    committed: usize,
    /// Where the pages that have their final protection end: nothing more is written there.
    sealed: usize,
}

/// A module's memory: what `cranelift-jit` puts its functions and data in.
pub(crate) struct Arena {
    /// The reservation, until the memory is freed.
    space: Option<Space>,
    /// How much room each part has: a whole number of pages.
    room: usize,
    /// How much of a part is committed at a time: a whole number of pages.
    chunk: usize,
    parts: [Part; 3],
}

impl Arena {
    /// An arena whose parts each have room for `part` bytes.
    pub(crate) fn reserve(part: usize) -> io::Result<Arena> {
        let page = region::page::size();
        let room = part.next_multiple_of(page);
        Ok(Arena {
            space: Some(Space::reserve(3 * room)?),
            room,
            chunk: CHUNK.next_multiple_of(page),
            parts: [Part::default(); 3],
        })
    }

    /// `size` bytes aligned to `align` in the part for `kind`, writable until the arena is
    /// finalized.
    fn take(&mut self, size: usize, align: usize, kind: Kind) -> io::Result<*mut u8> {
        let Some(space) = &mut self.space else {
            return Err(io::Error::other("the module's memory is freed"));
        };
        let (room, chunk) = (self.room, self.chunk);
        let start = kind as usize * room;
        let part = &mut self.parts[kind as usize];
        // The address is aligned, not the offset: the space starts on a page's boundary only.
        let base = space.base() + start;
        let at = (base + part.filled).next_multiple_of(align.max(1)) - base;
        let end = at.checked_add(size).filter(|end| *end <= room);
        let Some(end) = end else {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!(
                    "a program run in process has {} KiB for its {}, and this one needs more",
                    room >> 10,
                    kind.name()
                ),
            ));
        };
        if end > part.committed {
            let more = (end - part.committed)
                .next_multiple_of(chunk)
                .min(room - part.committed);
            space.commit(start + part.committed, more)?;
            part.committed += more;
        }
        part.filled = end;
        Ok(std::ptr::with_exposed_provenance_mut(base + at))
    }

    /// Gives what was allocated since the last time its protection: the code can run, and the
    /// constants cannot be written. What is allocated afterwards starts on new pages.
    fn seal(&mut self) -> io::Result<()> {
        let Some(space) = &self.space else {
            return Ok(());
        };
        for kind in Kind::ALL {
            let start = space.base() + kind as usize * self.room;
            let part = &mut self.parts[kind as usize];
            let (at, len) = (start + part.sealed, part.committed - part.sealed);
            part.filled = part.committed;
            part.sealed = part.committed;
            let protection = match kind {
                Kind::Data => continue,
                Kind::Code => region::Protection::READ_EXECUTE,
                Kind::Constants => region::Protection::READ,
            };
            if len == 0 {
                continue;
            }
            let ptr: *mut u8 = std::ptr::with_exposed_provenance_mut(at);
            // SAFETY: the `len` bytes at `ptr` are committed pages of this arena's own, which
            // nothing runs or reads yet: the module's code is handed out after this.
            unsafe {
                if let Kind::Code = kind {
                    // A processor that keeps instructions apart from data has to be told of
                    // the new ones, before they become executable.
                    wasmtime_internal_jit_icache_coherence::clear_cache(ptr.cast(), len)
                        .map_err(|e| io::Error::other(e.to_string()))?;
                }
                region::protect(ptr, len, protection)
                    .map_err(|e| io::Error::other(e.to_string()))?;
            }
        }
        wasmtime_internal_jit_icache_coherence::pipeline_flush_mt()
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

impl JITMemoryProvider for Arena {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        let align = usize::try_from(align).map_err(io::Error::other)?;
        self.take(size, align, Kind::of(&kind))
    }

    unsafe fn free_memory(&mut self) {
        self.space = None;
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        // Pages marked for branch target identification are asked for by a flag the lowering's
        // target never sets.
        if branch_protection != BranchProtection::None {
            return Err(ModuleError::Allocation {
                err: io::Error::other("the module's memory has no branch protection"),
            });
        }
        self.seal().map_err(|err| ModuleError::Allocation { err })
    }
}

/// Address space of an arena's own: reserved, and none of it committed until asked. It is
/// given back when this is dropped.
#[cfg(windows)]
struct Space {
    base: usize,
}

#[cfg(windows)]
impl Space {
    fn reserve(len: usize) -> io::Result<Space> {
        use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc};
        // SAFETY: a reservation wherever the system has room takes nothing that is in use.
        let base = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
        if base.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Space {
            base: base.expose_provenance(),
        })
    }

    fn base(&self) -> usize {
        self.base
    }

    /// Makes the `len` bytes `at` bytes in (whole pages, not committed yet) memory that reads
    /// as zeros and can be written.
    fn commit(&mut self, at: usize, len: usize) -> io::Result<()> {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let ptr: *const std::ffi::c_void = std::ptr::with_exposed_provenance(self.base + at);
        // SAFETY: the pages are inside this reservation, as the caller says.
        if unsafe { VirtualAlloc(ptr, len, MEM_COMMIT, PAGE_READWRITE) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for Space {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
        let ptr: *mut std::ffi::c_void = std::ptr::with_exposed_provenance_mut(self.base);
        // SAFETY: `ptr` is the start of the reservation, which is released whole, once; its
        // owner says nothing uses its memory any more (`JITMemoryProvider::free_memory`), or
        // is being dropped itself.
        unsafe { VirtualFree(ptr, 0, MEM_RELEASE) };
    }
}

/// Address space of an arena's own: mapped with no access, which reserves it and commits
/// nothing. It is unmapped when this is dropped.
#[cfg(not(windows))]
struct Space(region::Allocation);

// SAFETY: the mapping is this value's alone, and plain memory: any thread may hold it.
#[cfg(not(windows))]
unsafe impl Send for Space {}

#[cfg(not(windows))]
impl Space {
    fn reserve(len: usize) -> io::Result<Space> {
        region::alloc(len, region::Protection::NONE)
            .map(Space)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn base(&self) -> usize {
        self.0.as_ptr::<u8>().expose_provenance()
    }

    /// Makes the `len` bytes `at` bytes in (whole pages, not committed yet) memory that reads
    /// as zeros and can be written.
    fn commit(&mut self, at: usize, len: usize) -> io::Result<()> {
        let ptr: *mut u8 = std::ptr::with_exposed_provenance_mut(self.base() + at);
        // SAFETY: the pages are inside this mapping, as the caller says, and nothing else
        // holds them.
        unsafe { region::protect(ptr, len, region::Protection::READ_WRITE) }
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider};
    use moddil_cast::Fit;

    use super::{Arena, PART};

    const KINDS: [fn() -> JITMemoryKind; 3] = [
        || JITMemoryKind::Executable,
        || JITMemoryKind::ReadOnly,
        || JITMemoryKind::Writable,
    ];

    /// What a module puts in its arena is written where it is given, aligned as asked, and no
    /// part of it is 2 GiB from another, however much is allocated.
    #[test]
    fn everything_in_an_arena_is_in_reach() {
        let mut arena = Arena::reserve(PART).expect("address space");
        let mut all = Vec::new();
        for (k, size) in [1usize, 7, 4096, 100_000, 3 << 20].into_iter().enumerate() {
            for kind in KINDS {
                let align = 1u64 << (k * 3);
                let p = arena.allocate(size, align, kind()).expect("room");
                assert_eq!(p.addr() % align.fit::<usize>(), 0);
                // SAFETY: the arena gave `size` writable bytes at `p`.
                unsafe {
                    assert_eq!(p.read(), 0);
                    p.write_bytes(0xA5, size);
                    assert_eq!(p.add(size - 1).read(), 0xA5);
                }
                all.push((p.addr(), size));
            }
        }
        let low = all.iter().map(|(p, _)| *p).min().expect("some");
        let high = all.iter().map(|(p, n)| p + n).max().expect("some");
        assert!(high - low < 1 << 31, "{} bytes apart", high - low);
        all.sort_unstable();
        for pair in all.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{pair:?} overlap");
        }
        arena.finalize(BranchProtection::None).expect("finalized");
        // What is allocated after that is on pages of its own, writable again.
        for kind in KINDS {
            let p = arena.allocate(16, 8, kind()).expect("room");
            // SAFETY: as above.
            unsafe { p.write_bytes(1, 16) };
        }
        arena.finalize(BranchProtection::None).expect("finalized");
    }

    /// A module too large for a part of its arena is refused, with what it had room for.
    #[test]
    fn a_part_with_no_room_left_says_so() {
        let mut arena = Arena::reserve(1 << 20).expect("address space");
        arena
            .allocate(900_000, 1, JITMemoryKind::Executable)
            .expect("room");
        let e = arena
            .allocate(200_000, 1, JITMemoryKind::Executable)
            .expect_err("no room");
        assert_eq!(
            e.to_string(),
            "a program run in process has 1024 KiB for its code, and this one needs more"
        );
        // The other parts have theirs still.
        arena
            .allocate(900_000, 1, JITMemoryKind::Writable)
            .expect("room");
        assert!(
            arena
                .allocate(usize::MAX, 1, JITMemoryKind::ReadOnly)
                .is_err()
        );
    }

    /// Hundreds of modules are alive in one test process: each one's arena is address space
    /// only, but for what it holds.
    #[test]
    fn many_arenas_are_alive_at_once() {
        let mut arenas = Vec::new();
        for _ in 0..500 {
            let mut arena = Arena::reserve(PART).expect("address space");
            let p = arena
                .allocate(64, 16, JITMemoryKind::Executable)
                .expect("room");
            // SAFETY: the arena gave 64 writable bytes at `p`.
            unsafe { p.write_bytes(0xC3, 64) };
            arena.finalize(BranchProtection::None).expect("finalized");
            arenas.push(arena);
        }
    }

    /// A dropped arena gives its address space back: more of them are made, one after another,
    /// than the address space holds at once.
    #[test]
    fn a_dropped_arena_gives_its_address_space_back() {
        // 192 GiB each, 2000 times: 375 TiB, where a process has 256 TiB at most.
        for freed in [false, true] {
            for _ in 0..1000 {
                let mut arena = Arena::reserve(64 << 30).expect("address space");
                let p = arena
                    .allocate(64, 16, JITMemoryKind::Writable)
                    .expect("room");
                // SAFETY: the arena gave 64 writable bytes at `p`.
                unsafe { p.write_bytes(1, 64) };
                arena.finalize(BranchProtection::None).expect("finalized");
                if freed {
                    // SAFETY: nothing uses the arena's memory.
                    unsafe { arena.free_memory() };
                    assert!(arena.allocate(1, 1, JITMemoryKind::Writable).is_err());
                }
            }
        }
    }
}
