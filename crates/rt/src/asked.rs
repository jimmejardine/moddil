//! What the compiler asks of a function of the runtime several operations share: each a number,
//! its first argument, which both sides name here.

/// An enum of what one function is asked, each variant its number.
macro_rules! asked {
    ($(#[$attr:meta])* $name:ident { $($(#[$about:meta])* $what:ident,)+ }) => {
        $(#[$attr])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        #[repr(u8)]
        pub enum $name {
            $($(#[$about])* $what,)+
        }

        impl $name {
            /// Each, in the order of its number.
            pub const ALL: &[$name] = &[$($name::$what),+];

            /// Its number, as compiled code gives it.
            #[must_use]
            pub const fn number(self) -> i64 {
                self as i64
            }

            /// What `number` asks.
            ///
            /// # Panics
            ///
            /// If it is none of them: the code was compiled for another runtime.
            #[must_use]
            pub fn of(number: u64) -> $name {
                let found = usize::try_from(number).ok().and_then(|k| $name::ALL.get(k));
                *found.unwrap_or_else(|| {
                    panic!(concat!("no ", stringify!($name), " has the number {}"), number)
                })
            }
        }
    };
}

asked! {
    /// Of `os_channel`: which channel the OS feeds.
    Channel {
        /// `core::os::incoming`: a listener's connections.
        Incoming,
        /// `core::os::arrivals`: a connection's bytes.
        Arrivals,
        /// `core::os::signals`.
        Signals,
        /// `core::os::room`: a connection's room for more to write.
        Room,
        /// `core::gpu::completion`: a launch's end.
        Launch,
    }
}

asked! {
    /// Of `os_file_ctl`, of an open file.
    FileCtl {
        /// `core::os::file_seek`.
        Seek,
        /// `core::os::file_sync`.
        Sync,
        /// `core::os::file_sync_data`.
        SyncData,
    }
}

asked! {
    /// Of `os_file_at`, of an open file and some bytes.
    FileAt {
        /// `core::os::file_read_at`.
        Read,
        /// `core::os::file_write_at`.
        Write,
        /// `core::os::file_stat_open`.
        Stat,
    }
}

asked! {
    /// Of `os_file_set`: what is set, of a file at a path or an open one.
    FileSet {
        /// `core::os::file_set_times`.
        Times,
        /// `core::os::file_set_read_only`.
        ReadOnly,
        /// `core::os::file_set_mode`.
        Mode,
        /// `core::os::file_set_times_open`.
        TimesOpen,
        /// `core::os::file_set_read_only_open`.
        ReadOnlyOpen,
        /// `core::os::file_set_mode_open`.
        ModeOpen,
    }
}

asked! {
    /// Of `os_file_path`, of one path.
    FilePath {
        /// `core::os::file_size`.
        Size,
        /// `core::os::file_remove`.
        Remove,
        /// `core::os::dir_create`.
        CreateDir,
        /// `core::os::file_root`.
        Root,
    }
}

asked! {
    /// Of `os_file_paths`, of a path and a second one, or of where the result goes.
    FilePaths {
        /// `core::os::file_rename`.
        Rename,
        /// `core::os::dir_list`.
        List,
        /// `core::os::file_stat`.
        Stat,
        /// `core::os::link_stat`.
        LinkStat,
        /// `core::os::symlink`.
        Symlink,
        /// `core::os::read_link`.
        ReadLink,
        /// `core::os::hard_link`.
        HardLink,
    }
}
