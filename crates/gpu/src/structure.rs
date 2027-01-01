//! Structured control flow from a body's blocks: `if` and `loop` rebuilt from the MIR's
//! control-flow graph, so the WGSL has the shape GPU compilers optimise well.
//!
//! - **Loops** are natural loops: a back edge (found by depth-first search) to a header, the
//!   blocks that reach it without passing the header, and at most one exit block. A path out of
//!   the loop that runs straight to a `return` (a `return` inside it) is not an exit: it is
//!   written where it is taken, and the function's shared return block, when reached that way, is
//!   a fresh `return`.
//! - **A trap** (or code that cannot run) ends its path without reaching the function's end, so
//!   it does not keep the branches around it from merging.
//! - **Branches** run to their merge, the branching block's immediate post-dominator, when it is
//!   inside the innermost loop; otherwise each branch ends by itself (`continue`, `break` or
//!   `return`).
//! - A body that does not fit (a jump out of two loops, a loop with two exits, a block reached
//!   twice) gives `None`, and the caller keeps the loop-over-switch dispatcher, which is always
//!   correct: WGSL has no labelled `break`.

use std::collections::HashMap;

use naga::{Block, Expression, Handle, Statement as S, SwitchValue};

/// Where a block goes after its statements.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Exit {
    /// On to a block.
    Goto(usize),
    /// To the first block if the condition holds, else the second.
    Branch(Handle<Expression>, usize, usize),
    /// Out of the function, with its value.
    Return(Option<Handle<Expression>>),
    /// Out of the function by a trap, or code that cannot run (as `Return`, on the GPU).
    Abort(Option<Handle<Expression>>),
}

impl Exit {
    fn succs(self) -> Vec<usize> {
        match self {
            Exit::Goto(t) => vec![t],
            Exit::Branch(_, t, e) => vec![t, e],
            Exit::Return(_) | Exit::Abort(_) => Vec::new(),
        }
    }
}

/// The statements of blocks `stmts` (block 0 first), each followed by its exit, as structured
/// statements; `None` if the graph's shape does not fit. `fresh_return` gives the statements of
/// another `return` of the function's value, for a `return` written where it is taken.
pub(crate) fn structure(
    stmts: &[Vec<S>],
    exits: &[Exit],
    fresh_return: &mut dyn FnMut() -> Vec<S>,
) -> Option<Vec<S>> {
    if exits.is_empty() {
        return Some(Vec::new());
    }
    // A block that only returns the function's value: its statements emit that value, at most.
    let pure_return: Vec<bool> = exits
        .iter()
        .zip(stmts)
        .map(|(e, s)| {
            matches!(e, Exit::Return(_))
                && s.len() <= 1
                && s.iter().all(|st| matches!(st, S::Emit(_)))
        })
        .collect();
    // A block with no statements that only goes on is seen through: as where it goes.
    let forward: Vec<usize> = (0..exits.len())
        .map(|b| {
            let mut t = b;
            for _ in 0..exits.len() {
                match exits[t] {
                    Exit::Goto(next) if stmts[t].is_empty() && next != t => t = next,
                    _ => break,
                }
            }
            t
        })
        .collect();
    let exits: Vec<Exit> = exits
        .iter()
        .map(|e| match *e {
            Exit::Goto(t) => Exit::Goto(forward[t]),
            Exit::Branch(c, t, f) => Exit::Branch(c, forward[t], forward[f]),
            e => e,
        })
        .collect();
    let exits = &exits[..];
    let graph = Graph::new(exits)?;
    let mut e = Emitter {
        stmts,
        exits,
        graph: &graph,
        done: vec![false; exits.len()],
        pure_return,
        fresh_return,
    };
    e.seq(forward[0], None, &mut Vec::new(), false)
}

/// Whether block `b` runs straight to a `return` (or a trap): by `goto`s alone.
fn terminates(exits: &[Exit], mut b: usize) -> bool {
    for _ in 0..exits.len() {
        match exits[b] {
            Exit::Goto(t) => b = t,
            Exit::Return(_) | Exit::Abort(_) => return true,
            Exit::Branch(..) => return false,
        }
    }
    false
}

/// A loop: its blocks, and the block it leaves to (none if it never ends by itself).
struct Loop {
    body: Vec<bool>,
    exit: Option<usize>,
}

struct Graph {
    /// The loops, by their headers.
    loops: HashMap<usize, Loop>,
    /// Each block's immediate post-dominator (`None`: only the function's end).
    ipdom: Vec<Option<usize>>,
}

impl Graph {
    fn new(exits: &[Exit]) -> Option<Graph> {
        let n = exits.len();
        let succ: Vec<Vec<usize>> = exits.iter().map(|e| e.succs()).collect();
        let mut preds = vec![Vec::new(); n];
        for (b, ss) in succ.iter().enumerate() {
            for &s in ss {
                preds.get_mut(s)?.push(b);
            }
        }
        // Back edges, by a depth-first search from the entry.
        let mut state = vec![0u8; n]; // 0 unseen, 1 on the stack, 2 done
        let mut back: Vec<(usize, usize)> = Vec::new();
        let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
        state[0] = 1;
        while let Some(&mut (b, ref mut i)) = stack.last_mut() {
            if let Some(&s) = succ[b].get(*i) {
                *i += 1;
                match state[s] {
                    0 => {
                        state[s] = 1;
                        stack.push((s, 0));
                    }
                    1 => back.push((b, s)),
                    _ => {}
                }
            } else {
                state[b] = 2;
                stack.pop();
            }
        }
        // Each header's natural loop.
        let mut loops: HashMap<usize, Loop> = HashMap::new();
        for (latch, header) in back {
            let l = loops.entry(header).or_insert_with(|| Loop {
                body: vec![false; n],
                exit: None,
            });
            l.body[header] = true;
            let mut work = vec![latch];
            while let Some(x) = work.pop() {
                if !l.body[x] {
                    l.body[x] = true;
                    work.extend(preds[x].iter().copied());
                }
            }
        }
        for l in loops.values_mut() {
            let mut outs: Vec<usize> = Vec::new();
            for (b, inside) in l.body.iter().enumerate() {
                if *inside {
                    for &s in &succ[b] {
                        if !l.body[s] && !outs.contains(&s) {
                            outs.push(s);
                        }
                    }
                }
            }
            // Paths that run straight to a `return` are written where they are taken; the exit
            // is the one that does not, or, if every one does, the one most jumps go to (so the
            // others are each written once).
            let open: Vec<usize> = outs
                .iter()
                .copied()
                .filter(|&s| !terminates(exits, s))
                .collect();
            if open.len() > 1 {
                return None;
            }
            let jumps_to = |s: usize| preds[s].iter().filter(|&&p| l.body[p]).count();
            l.exit = open
                .first()
                .copied()
                .or_else(|| outs.iter().copied().max_by_key(|&s| (jumps_to(s), s)));
        }
        // Post-dominators, with the function's end as block `n`.
        let all: Vec<bool> = vec![true; n + 1];
        let mut pdom: Vec<Vec<bool>> = vec![all; n + 1];
        pdom[n] = (0..=n).map(|i| i == n).collect();
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..n).rev() {
                // A trap never reaches the end: it leaves the post-dominators of what leads to it
                // to the other paths.
                let ends: Vec<usize> = match exits[b] {
                    Exit::Abort(_) => Vec::new(),
                    Exit::Return(_) => vec![n],
                    _ => succ[b].clone(),
                };
                let mut next: Vec<bool> = vec![true; n + 1];
                for s in ends {
                    for (i, v) in next.iter_mut().enumerate() {
                        *v = *v && pdom[s][i];
                    }
                }
                next[b] = true;
                if next != pdom[b] {
                    pdom[b] = next;
                    changed = true;
                }
            }
        }
        // The nearest strict post-dominator has the most post-dominators of its own.
        let count = |d: usize| pdom[d].iter().filter(|v| **v).count();
        let ipdom = (0..n)
            .map(|b| {
                (0..=n)
                    .filter(|&d| d != b && pdom[b][d])
                    .max_by_key(|&d| count(d))
                    .filter(|&d| d != n)
            })
            .collect();
        Some(Graph { loops, ipdom })
    }
}

/// What a jump becomes: the statements that end the sequence, or the block to go on with.
enum Jump {
    Done(Vec<S>),
    Next(usize),
}

struct Emitter<'e> {
    stmts: &'e [Vec<S>],
    exits: &'e [Exit],
    graph: &'e Graph,
    /// The blocks emitted so far: none is emitted twice.
    done: Vec<bool>,
    /// The blocks that only return the function's value.
    pure_return: Vec<bool>,
    fresh_return: &'e mut dyn FnMut() -> Vec<S>,
}

impl Emitter<'_> {
    /// The statements from block `b` until block `stop` (exclusive) or the end of every path,
    /// inside the loops of `ctx` (each a header and its exit, innermost last). `at_header`: `b`
    /// is the header of the innermost loop, being emitted as its body.
    fn seq(
        &mut self,
        mut b: usize,
        stop: Option<usize>,
        ctx: &mut Vec<(usize, Option<usize>)>,
        mut at_header: bool,
    ) -> Option<Vec<S>> {
        let mut out = Vec::new();
        loop {
            if Some(b) == stop {
                return Some(out);
            }
            if !at_header && let Some(l) = self.graph.loops.get(&b) {
                let exit = l.exit;
                ctx.push((b, exit));
                let body = self.seq(b, None, ctx, true)?;
                ctx.pop();
                out.push(S::Loop {
                    body: Block::from_vec(body),
                    continuing: Block::new(),
                    break_if: None,
                });
                match exit {
                    Some(x) => {
                        b = x;
                        continue;
                    }
                    None => return Some(out),
                }
            }
            at_header = false;
            if std::mem::replace(self.done.get_mut(b)?, true) {
                return None;
            }
            out.extend(self.stmts[b].iter().cloned());
            match self.exits[b] {
                Exit::Return(value) | Exit::Abort(value) => {
                    out.push(S::Return { value });
                    return Some(out);
                }
                Exit::Goto(t) => match self.jump(t, stop, ctx)? {
                    Jump::Done(s) => {
                        out.extend(s);
                        return Some(out);
                    }
                    Jump::Next(t) => b = t,
                },
                Exit::Branch(condition, t, e) => {
                    let merge = self.graph.ipdom[b].filter(|&m| self.in_region(m, ctx));
                    let until = merge.or(stop);
                    let accept = self.branch(t, until, ctx)?;
                    let reject = self.branch(e, until, ctx)?;
                    out.push(S::If {
                        condition,
                        accept: Block::from_vec(accept),
                        reject: Block::from_vec(reject),
                    });
                    match merge {
                        Some(m) => b = m,
                        None => return Some(out),
                    }
                }
            }
        }
    }

    /// One branch's statements, from block `t` until `stop`.
    fn branch(
        &mut self,
        t: usize,
        stop: Option<usize>,
        ctx: &mut Vec<(usize, Option<usize>)>,
    ) -> Option<Vec<S>> {
        match self.jump(t, stop, ctx)? {
            Jump::Done(s) => Some(s),
            Jump::Next(t) => self.seq(t, stop, ctx, false),
        }
    }

    /// A jump to block `t`: on to it, or `continue`, `break`, or nothing (at `stop`). A jump to
    /// an outer loop's header or exit does not fit.
    fn jump(
        &mut self,
        t: usize,
        stop: Option<usize>,
        ctx: &[(usize, Option<usize>)],
    ) -> Option<Jump> {
        if Some(t) == stop {
            return Some(Jump::Done(Vec::new()));
        }
        // The function's shared return block: a `return` of its own, here.
        if self.pure_return[t] {
            return Some(Jump::Done((self.fresh_return)()));
        }
        if let Some(&(h, x)) = ctx.last() {
            if t == h {
                return Some(Jump::Done(vec![S::Continue]));
            }
            if Some(t) == x {
                return Some(Jump::Done(vec![S::Break]));
            }
        }
        let n = ctx.len().saturating_sub(1);
        if ctx[..n].iter().any(|&(h, x)| t == h || Some(t) == x) {
            return None;
        }
        Some(Jump::Next(t))
    }

    /// Whether a branch may merge at block `m`: inside the innermost loop, short of its header.
    fn in_region(&self, m: usize, ctx: &[(usize, Option<usize>)]) -> bool {
        match ctx.last() {
            Some(&(h, _)) => m != h && self.graph.loops[&h].body[m],
            None => true,
        }
    }
}

/// Whether control never runs past the end of `stmts`: its last statement returns or ends the
/// invocation, is an `if` whose branches both do, a switch whose cases (with a default) all do,
/// or a loop with no `break` of its own.
pub(crate) fn ends(stmts: &[S]) -> bool {
    match stmts.last() {
        Some(S::Return { .. } | S::Kill) => true,
        Some(S::Block(b)) => ends(b),
        Some(S::If { accept, reject, .. }) => ends(accept) && ends(reject),
        Some(S::Switch { cases, .. }) => {
            cases.iter().any(|c| c.value == SwitchValue::Default)
                && cases.iter().all(|c| c.fall_through || ends(&c.body))
        }
        Some(S::Loop {
            body, continuing, ..
        }) => !breaks(body) && !breaks(continuing),
        _ => false,
    }
}

/// Whether `stmts` holds a `break` of the loop it is in: not one inside a loop or switch of its
/// own, which that one takes.
fn breaks(stmts: &[S]) -> bool {
    stmts.iter().any(|s| match s {
        S::Break => true,
        S::Block(b) => breaks(b),
        S::If { accept, reject, .. } => breaks(accept) || breaks(reject),
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use moddil_cast::Fit;
    use naga::{Arena, Literal, Span};

    use super::*;

    /// A body to structure: each block marked by a statement of its own, or with none, and where
    /// each goes. Block `b`'s mark and its condition are both expression `b`.
    struct Shape {
        names: Vec<Handle<Expression>>,
        stmts: Vec<Vec<S>>,
        exits: Vec<Exit>,
    }

    /// Where a block of a [`Shape`] goes.
    #[derive(Clone, Copy, Debug)]
    enum To {
        On(usize),
        Either(usize, usize),
        Out,
        Trap,
    }

    impl Shape {
        /// `marked`: a bit a block, whether it has a statement.
        fn new(to: &[To], marked: usize) -> Shape {
            let mut arena = Arena::new();
            let names: Vec<_> = (0..to.len())
                .map(|b| {
                    arena.append(
                        Expression::Literal(Literal::U32(b.fit::<u32>())),
                        Span::UNDEFINED,
                    )
                })
                .collect();
            let mark = |b: usize| S::Store {
                pointer: names[b],
                value: names[b],
            };
            Shape {
                stmts: (0..to.len())
                    .map(|b| {
                        (marked >> b & 1 == 1)
                            .then(|| mark(b))
                            .into_iter()
                            .collect()
                    })
                    .collect(),
                exits: (to.iter().zip(&names))
                    .map(|(to, &name)| match *to {
                        To::On(t) => Exit::Goto(t),
                        To::Either(t, e) => Exit::Branch(name, t, e),
                        To::Out => Exit::Return(None),
                        To::Trap => Exit::Abort(None),
                    })
                    .collect(),
                names,
            }
        }

        fn structured(&self) -> Option<Vec<S>> {
            structure(&self.stmts, &self.exits, &mut || {
                vec![S::Return { value: None }]
            })
        }

        fn block(&self, name: Handle<Expression>) -> usize {
            (self.names.iter().position(|n| *n == name)).expect("a block's name")
        }

        /// What running the blocks does, one after another.
        fn walked(&self, choices: u32) -> Run {
            let mut run = Run::new(choices);
            let mut b = 0;
            while run.goes_on() {
                if !self.stmts[b].is_empty() {
                    run.seen.push((b, false));
                }
                b = match self.exits[b] {
                    Exit::Goto(t) => t,
                    Exit::Branch(_, t, e) => {
                        if run.choose(b) {
                            t
                        } else {
                            e
                        }
                    }
                    Exit::Return(_) | Exit::Abort(_) => {
                        run.ended = true;
                        break;
                    }
                };
            }
            run
        }

        /// What running structured statements does.
        fn ran(&self, stmts: &[S], choices: u32) -> Run {
            let mut run = Run::new(choices);
            let flow = self.step(stmts, &mut run);
            assert!(
                matches!(flow, Flow::Return | Flow::Stopped),
                "control leaves the body only by a `return`: {stmts:?}"
            );
            run
        }

        fn step(&self, stmts: &[S], run: &mut Run) -> Flow {
            for s in stmts {
                let flow = match s {
                    S::Store { pointer, .. } => {
                        run.seen.push((self.block(*pointer), false));
                        Flow::On
                    }
                    S::Return { .. } => {
                        run.ended = true;
                        return Flow::Return;
                    }
                    S::Break => return Flow::Break,
                    S::Continue => return Flow::Continue,
                    S::If {
                        condition,
                        accept,
                        reject,
                    } => {
                        if run.choose(self.block(*condition)) {
                            self.step(accept, run)
                        } else {
                            self.step(reject, run)
                        }
                    }
                    S::Loop { body, .. } => loop {
                        if !run.goes_on() {
                            break Flow::Stopped;
                        }
                        match self.step(body, run) {
                            Flow::On | Flow::Continue => {}
                            Flow::Break => break Flow::On,
                            out => break out,
                        }
                    },
                    s => panic!("a statement the structure does not write: {s:?}"),
                };
                if !matches!(flow, Flow::On) {
                    return flow;
                }
            }
            Flow::On
        }
    }

    enum Flow {
        On,
        Break,
        Continue,
        Return,
        /// The run was long enough.
        Stopped,
    }

    /// A run: the marks seen and the choices made, each by its block, and whether it ended.
    struct Run {
        seen: Vec<(usize, bool)>,
        ended: bool,
        /// Which way each choice goes, a bit a choice, again and again.
        choices: u32,
        made: u32,
        left: u32,
    }

    /// The choices a run is given before they repeat.
    const CHOICES: u32 = 6;

    impl Run {
        fn new(choices: u32) -> Run {
            Run {
                seen: Vec::new(),
                ended: false,
                choices,
                made: 0,
                left: 64,
            }
        }

        /// Whether the run is still short: a loop may have no end.
        fn goes_on(&mut self) -> bool {
            self.left = self.left.saturating_sub(1);
            self.left > 0
        }

        fn choose(&mut self, b: usize) -> bool {
            let yes = self.choices >> (self.made % CHOICES) & 1 == 1;
            self.made += 1;
            self.seen.push((b, yes));
            yes
        }

        /// Whether the two do the same, as far as both went.
        fn agrees(&self, other: &Run) -> bool {
            if self.ended && other.ended {
                return self.seen == other.seen;
            }
            let n = self.seen.len().min(other.seen.len());
            self.ended == other.ended && self.seen[..n] == other.seen[..n]
        }
    }

    /// Whether `shape` has a structure; if so, it does what the blocks do, whichever way each
    /// branch goes.
    fn holds(to: &[To], marked: usize) -> bool {
        let shape = Shape::new(to, marked);
        let Some(stmts) = shape.structured() else {
            return false;
        };
        for choices in 0..1 << CHOICES {
            let (blocks, ran) = (shape.walked(choices), shape.ran(&stmts, choices));
            assert!(
                blocks.agrees(&ran),
                "{to:?}, marked {marked:b}, choices {choices:b}:\n{:?}\n{:?}\n{stmts:#?}",
                blocks.seen,
                ran.seen
            );
        }
        true
    }

    /// Every way out of a block among `n`.
    fn ways(n: usize) -> Vec<To> {
        let on = (0..n).map(To::On);
        let either = (0..n).flat_map(|t| (0..n).map(move |e| To::Either(t, e)));
        on.chain(either).chain([To::Out, To::Trap]).collect()
    }

    #[test]
    fn every_graph_of_three_blocks_does_as_its_structure_does() {
        let ways = ways(3);
        let mut fit = 0;
        for &a in &ways {
            for &b in &ways {
                for &c in &ways {
                    for marked in 0..8 {
                        fit += usize::from(holds(&[a, b, c], marked));
                    }
                }
            }
        }
        assert!(fit > 10_000, "most have one: {fit}");
    }

    #[test]
    fn larger_graphs_do_as_their_structures_do() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64).fit::<usize>()
        };
        let mut fit = 0;
        for _ in 0..20_000 {
            let n = 4 + next(5);
            let ways = ways(n);
            let to: Vec<To> = (0..n).map(|_| ways[next(ways.len())]).collect();
            fit += usize::from(holds(&to, next(1 << n)));
        }
        assert!(fit > 1_000, "many have one: {fit}");
    }

    #[test]
    fn a_while_loop_has_a_structure_and_a_jump_out_of_two_has_none() {
        use To::{Either, On, Out};
        assert!(holds(&[On(1), Either(2, 3), On(1), Out], 0b1111));
        // Block 3, in the inner loop (2, 3), goes on to 4, which the outer one leaves to too.
        let out_of_two = [Either(1, 4), Either(2, 0), Either(4, 1), Out, On(5), Out];
        assert!(!holds(&out_of_two, 0b11_1111));
    }

    #[test]
    fn code_after_a_loop_with_no_break_is_never_reached() {
        let looped = |body: Vec<S>| {
            [S::Loop {
                body: Block::from_vec(body),
                continuing: Block::new(),
                break_if: None,
            }]
        };
        assert!(ends(&looped(vec![S::Continue])));
        assert!(!ends(&looped(vec![S::Break])));
        // An inner loop's `break` is its own.
        assert!(ends(&looped(looped(vec![S::Break]).to_vec())));
    }
}
