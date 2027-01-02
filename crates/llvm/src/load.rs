//! An object LLVM wrote, loaded into this process to run: for tests and the conformance
//! suite, which run a program's code beside the interpreter's. (A built program is linked by
//! the platform's linker.)
//!
//! [`moddil_backend::Image`] loads it. Its functions' frames ([`crate::eh`]) are registered
//! with the runtime's unwinder for as long as the image lives. Only an x86-64 machine loads one
//! ([`moddil_backend::Image::loads`]): the runtime's unwinder of LLVM's code is for no other.

#![allow(unsafe_code)]

use moddil_cast::Fit;
use moddil_mir::CompileError;
/// An object's code and data in memory, ready to run.
pub(crate) struct Image {
    /// The table of its functions' frames, registered with the runtime.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    table: Box<[u8]>,
    /// The code: freed after the table is forgotten.
    image: moddil_backend::Image,
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: the image's code runs no more: what ran it borrowed the image.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            moddil_rt::landing::unregister_frames(self.table.as_ptr());
        }
    }
}

impl Image {
    /// Loads `object`.
    ///
    /// # Errors
    ///
    /// An object that is not read, a symbol found nowhere, or a relocation not applied.
    pub(crate) fn load(object: &[u8]) -> Result<Image, CompileError> {
        let image = moddil_backend::Image::load(object)?;
        let table = frames_table(object, &image)?;
        // SAFETY: the table is in the runtime's layout, of the code just loaded, whose
        // functions keep their frames as `eh::frames` read them; it is forgotten before
        // the code is freed.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            moddil_rt::landing::register_frames(table.as_ptr());
        }
        Ok(Image { table, image })
    }

    /// The address of global symbol `name`.
    pub(crate) fn symbol(&self, name: &str) -> Result<usize, CompileError> {
        self.image.symbol(name)
    }
}

/// The table of `object`'s frames (`moddil_rt::landing`'s layout), its functions where
/// `image` has them.
fn frames_table(object: &[u8], image: &moddil_backend::Image) -> Result<Box<[u8]>, CompileError> {
    let frames = crate::eh::frames(object).map_err(CompileError::internal)?;
    let mut data = Vec::new();
    data.extend((frames.len() as u64).to_le_bytes());
    for f in &frames {
        let at = image.symbol(&f.name).map_err(|_| {
            CompileError::internal(format!("`{}` has a frame and no address", f.name))
        })?;
        data.extend((at as u64).to_le_bytes());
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
    Ok(data.into_boxed_slice())
}
