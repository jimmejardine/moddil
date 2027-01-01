// What the host asks of the engine: JSPI, by which an import suspends its caller.

/** Whether this engine has JSPI. */
export const jspi =
  typeof WebAssembly.Suspending === 'function' && typeof WebAssembly.promising === 'function';

/** `f` as an import that may suspend its caller (JSPI). */
export const suspending = (f) => new WebAssembly.Suspending(f);
