// Tasks. An entry, and each task, is a promising call (JSPI). A task that hands over the turn
// calls the runtime's import `moddil_host_switch`, which suspends it until its turn comes again.
// Each task has its own two shadow stacks (the program's and the runtime's), swapped on each
// switch.
//
// The tasks of the run going on (`ctx.tasks.all`): each one's turn (a resolver, while it waits),
// its stacks' pointers and its program stack's limit (while it waits), and its call (a promise,
// once started). A task's stacks are a region taken by growing memory, and pooled when it ends.

import { suspending } from './engine.mjs';

const PSTACK = 4 << 20;
const RSTACK = 256 << 10;

export function taskImports(ctx) {
  return {
    moddil_host_switch: suspending((next) => switchTo(ctx, next)),
    moddil_host_resume: (next) => go(ctx, next),
    moddil_host_abort: () => abortAll(ctx),
  };
}

function abortAll(ctx) {
  ctx.tasks.aborted = true;
  for (const e of ctx.tasks.all.values()) {
    if (e.turn) {
      const r = e.turn;
      e.turn = null;
      queueMicrotask(() => r(1));
    }
  }
}

// A region for a task's two stacks: one a task that ended left, or more memory.
function stackRegion(ctx) {
  const { pool } = ctx.tasks;
  if (pool.length > 0) return pool.pop();
  return ctx.memory.grow((PSTACK + RSTACK) / 65536) * 65536;
}

// Task `t` goes on: resumed if it waits, started if it has not run.
function go(ctx, t) {
  const T = ctx.tasks;
  queueMicrotask(() => {
    const e = T.all.get(t);
    if (e) {
      if (e.turn) {
        const r = e.turn;
        e.turn = null;
        r(T.aborted ? 1 : 0);
      }
      return;
    }
    const base = stackRegion(ctx);
    const task = { turn: null, sp: 0, limit: 0, rsp: 0, call: null };
    T.all.set(t, task);
    T.current = t;
    ctx.prog.sp.value = base + PSTACK;
    ctx.prog.sp_limit.value = base;
    ctx.rt.__stack_pointer.value = base + PSTACK + RSTACK;
    task.call = T.start(t).then(
      () => T.pool.push(base),
      (err) => {
        // The engine stopped the task: the run cannot go on.
        T.crashed = T.crashed || String(err);
        abortAll(ctx);
      },
    );
  });
}

// The running task hands the turn to task `next`, and waits for its own to come again: 1 if
// the run was aborted meanwhile.
async function switchTo(ctx, next) {
  const { tasks: T, prog, rt } = ctx;
  const me = T.current;
  const e = T.all.get(me);
  e.sp = prog.sp.value;
  e.limit = prog.sp_limit.value;
  e.rsp = rt.__stack_pointer.value;
  const turn = new Promise((r) => {
    e.turn = r;
  });
  go(ctx, next);
  const r = await turn;
  T.current = me;
  prog.sp.value = e.sp;
  prog.sp_limit.value = e.limit;
  rt.__stack_pointer.value = e.rsp;
  return T.aborted ? 1 : r;
}

// Calls `f` as a promising call (or a plain one), then waits for every task it left
// suspended to be woken and to end.
export async function call(ctx, f, args, alwaysPromising = false) {
  const T = ctx.tasks;
  T.all = new Map([[0, { turn: null, sp: 0, limit: 0, rsp: 0, call: null }]]);
  T.current = 0;
  T.aborted = false;
  T.crashed = null;
  const s =
    ctx.promising || alwaysPromising ? await WebAssembly.promising(f)(...args) : f(...args);
  const left = [...T.all.values()].filter((e) => e.call);
  if (left.some((e) => e.turn)) abortAll(ctx);
  await Promise.all(left.map((e) => e.call));
  if (T.crashed) throw new Error(T.crashed);
  return s;
}
