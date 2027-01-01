// What a call on the file system gives when it fails (`os.file.2`), and for a time there is none of.

export const FS = { NOT_FOUND: -1, DENIED: -2, EXISTS: -3, IS_DIR: -4, NOT_DIR: -5, NO_FS: -6, OTHER: -7, OUTSIDE: -8, FULL: -9 };
export const NO_TIME = -(2n ** 63n);
