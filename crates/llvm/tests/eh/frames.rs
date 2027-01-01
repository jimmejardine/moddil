//! [`moddil_llvm::eh::frames`] on the fixtures of `tests/eh/frames.ll`, compiled by
//! `build.rs` for each machine whose objects are read, whatever machine this is.

/// Where there is no `clang`, the tests say so and pass.
#[cfg(not(llvm_objects))]
#[test]
fn skipped_without_clang() {
    eprintln!("skipped: no fixtures (a clang in MODDIL_LLVM_DIR, or MODDIL_LLVM_FIXTURES)");
}

#[cfg(llvm_objects)]
mod objects {
    use moddil_llvm::eh::{Frame, frames};

    fn read(triple: &str) -> Vec<Frame> {
        let path = format!("{}/frames-{triple}.o", env!("MODDIL_LLVM_OBJECTS"));
        let bytes = std::fs::read(&path).expect("the object build.rs compiled");
        frames(&bytes).unwrap_or_else(|why| panic!("{triple}: {why}"))
    }

    fn named<'a>(frames: &'a [Frame], name: &str) -> &'a Frame {
        frames
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("no `{name}`"))
    }

    /// What holds of the fixtures on every machine: each function has a frame; the two with
    /// cleanups have a site each whose pad does not catch, the shim one that does, and the
    /// two others none; and a pad is in its function, outside the code its site covers.
    fn checked(triple: &str) -> Vec<Frame> {
        let fs = read(triple);
        let names: Vec<&str> = fs.iter().map(|f| f.name.as_str()).collect();
        let all = [
            "fx_throw",
            "fx_through",
            "fx_cleans",
            "fx_outer",
            "fx_catch",
        ];
        assert_eq!(names, all, "{triple}");
        for (name, catches) in [
            ("fx_throw", None),
            ("fx_through", None),
            ("fx_cleans", Some(false)),
            ("fx_outer", Some(false)),
            ("fx_catch", Some(true)),
        ] {
            let f = named(&fs, name);
            let sites: Vec<bool> = f.sites.iter().map(|s| s.catches).collect();
            assert_eq!(
                sites,
                catches.into_iter().collect::<Vec<_>>(),
                "{triple} {name}"
            );
            for s in &f.sites {
                assert!(
                    s.pad < f.size && s.start + s.len <= f.size,
                    "{triple} {name}"
                );
                assert!(
                    !(s.start..s.start + s.len).contains(&s.pad),
                    "{triple} {name}"
                );
            }
        }
        fs
    }

    /// System V on x86-64: the frame pointer is at the caller's, 16 below the canonical
    /// frame address, and the registers a function pushes are below it.
    #[test]
    fn an_elf_object_for_x86_64() {
        let fs = checked("x86_64-unknown-linux-gnu");
        for f in &fs {
            assert_eq!(f.cfa, 16, "{}", f.name);
            assert!(f.saved.contains(&(1, 0)), "{}: {:?}", f.name, f.saved);
            assert!(
                f.saved.iter().all(|&(r, at)| r == 1 || at < 0),
                "{}",
                f.name
            );
        }
        // Three values kept across a call: three more registers than the frame pointer.
        assert!(named(&fs, "fx_cleans").saved.len() >= 4);
    }

    /// Windows on x86-64: the caller's frame pointer is at the top of the frame, and the
    /// frame pointer of a function with locals points below it, into them; and a `double` kept
    /// across a call is in a vector register (8 and up) the prologue saved.
    #[test]
    fn a_coff_object_for_x86_64() {
        let fs = checked("x86_64-pc-windows-msvc");
        for f in &fs {
            let fp = f
                .saved
                .iter()
                .find(|s| s.0 == 1)
                .expect("the frame pointer");
            assert_eq!(fp.1, f.cfa - 16, "{}", f.name);
        }
        assert!(named(&fs, "fx_cleans").cfa > 16);
        let outer = named(&fs, "fx_outer");
        assert!(outer.saved.iter().any(|s| s.0 >= 8), "{:?}", outer.saved);
    }

    /// AArch64: the frame pointer (10) and the link register (11) are saved as a pair, the
    /// return address 8 above the caller's frame pointer.
    #[test]
    fn an_elf_object_for_aarch64() {
        let fs = checked("aarch64-unknown-linux-gnu");
        for f in &fs {
            let slot = |r: u32| f.saved.iter().find(|s| s.0 == r).map(|s| s.1);
            let (fp, lr) = (slot(10).expect("x29"), slot(11).expect("x30"));
            assert_eq!(lr, fp + 8, "{}", f.name);
        }
    }
}
