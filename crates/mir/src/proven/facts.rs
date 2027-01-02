//! What the pass knows at a point of a body: **terms**, the integers and lengths at the body's
//! places, and the facts of them that hold on every path there ([`State`]), as [`super`]
//! describes them. What is known is changed by what a point *notes*, and by what it forgets;
//! nothing outside reads or writes how it is kept.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

use moddil_cast::Fit;

use crate::{BinOp, Local, Place};

/// The least and the greatest `int`.
pub(super) const MIN: i128 = i64::MIN as i128;
pub(super) const MAX: i128 = i64::MAX as i128;

/// How many facts of each kind a point keeps: past it, a new one is not noted. A body's cost
/// here is then its size times this at most.
const ROOM: usize = 48;

/// How many terms a point knows to be another and a constant.
const SAME_ROOM: usize = 256;

/// How many `bool` locals a point knows more by, and how many facts by each.
const FLAGS: usize = 8;
const FLAG_ROOM: usize = 12;

/// A term: zero, the `int` at a place, or the length of the slice a borrow at a place points
/// to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(super) struct Term(u32);

/// The term that is zero: `x - ZERO <= c` is a bound of `x`.
pub(super) const ZERO: Term = Term(0);

/// A term and a constant added to it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Lin {
    pub(super) term: Term,
    pub(super) add: i128,
}

impl Lin {
    pub(super) fn constant(c: i128) -> Lin {
        Lin { term: ZERO, add: c }
    }

    pub(super) fn plus(self, c: i128) -> Lin {
        Lin {
            term: self.term,
            add: self.add + c,
        }
    }
}

/// What a term is the value of, at its place.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Kind {
    /// The `int` there.
    Int,
    /// The length of the slice the borrow there points to.
    Len,
    /// The length of the `Buf` there: how many elements it holds.
    BufLen,
}

/// What a term is of.
pub(super) struct TermData {
    /// Which value of its place it is.
    pub(super) kind: Kind,
    /// Where the `int`, the borrow or the `Buf` is.
    pub(super) place: Place,
    /// Whether that is in memory: reached through a borrow, or in a local whose address is
    /// taken.
    pub(super) memory: bool,
    /// The least and the greatest value it can have: its type's, and for a length, zero and
    /// the greatest `int`.
    pub(super) least: i128,
    pub(super) greatest: i128,
}

/// The terms of a body, each made the first time a place is asked about.
pub(super) struct Terms {
    data: Vec<TermData>,
    ids: HashMap<(Kind, Place), Option<Term>>,
}

impl Terms {
    /// Zero alone.
    pub(super) fn new() -> Terms {
        Terms {
            data: vec![TermData {
                kind: Kind::Int,
                place: Place::local(Local(u32::MAX)),
                memory: false,
                least: 0,
                greatest: 0,
            }],
            ids: HashMap::new(),
        }
    }

    /// What `t` is of.
    pub(super) fn of(&self, t: Term) -> &TermData {
        &self.data[t.0 as usize]
    }

    /// The terms but zero.
    pub(super) fn all(&self) -> impl Iterator<Item = Term> {
        (1..self.data.len().fit::<u32>()).map(Term)
    }

    /// The term of kind `kind` at `place`, if it was asked about: `None` in it if there is no
    /// such value there.
    pub(super) fn known(&self, kind: Kind, place: &Place) -> Option<Option<Term>> {
        self.ids.get(&(kind, place.clone())).copied()
    }

    /// Takes what was found of kind `kind` at `place`: whether it is in memory, and the least
    /// and the greatest it can be.
    pub(super) fn add(
        &mut self,
        kind: Kind,
        place: &Place,
        found: Option<(bool, i128, i128)>,
    ) -> Option<Term> {
        let term = found.map(|(memory, least, greatest)| {
            self.data.push(TermData {
                kind,
                place: place.clone(),
                memory,
                least,
                greatest,
            });
            Term((self.data.len() - 1).fit::<u32>())
        });
        self.ids.insert((kind, place.clone()), term);
        term
    }

    /// The least value a term can have: its type's, and a slice's length is not negative.
    pub(super) fn least(&self, t: Term) -> i128 {
        self.data[t.0 as usize].least
    }

    /// The greatest.
    pub(super) fn greatest(&self, t: Term) -> i128 {
        self.data[t.0 as usize].greatest
    }
}

/// What holds at a point of the body, on every path there.
#[derive(Clone, PartialEq, Default, Debug)]
pub(super) struct State {
    /// `x = y + c`, for an `x` that is the body's own: no other fact names `x`.
    same: BTreeMap<Term, Lin>,
    /// `x - y <= c`.
    le: Facts,
    /// `x != c`.
    not: BTreeSet<(Term, i128)>,
    /// What a `Range`'s `next` gave into a local, if it gave a `Some`
    /// ([`super::places::Known::RangeNext`]).
    given: BTreeMap<Local, Given>,
    /// What more holds where a `bool` local is true and where it is false: the local of an
    /// `&&` or an `||`, which a later block branches on.
    flags: BTreeMap<Local, Flag>,
    /// What more holds where a `bool` local that has a flag is true, of the facts `x != c`.
    differs: BTreeMap<Local, Vec<(Term, i128)>>,
    /// For a local of the body's own that holds an enum: the variants it may hold, each
    /// with what more holds where it holds that one (of its fields, too). It holds no
    /// other.
    cases: BTreeMap<Local, Vec<(u32, Vec<Le>)>>,
    /// No path comes here: what the facts decided leads elsewhere. Only the pass that reports
    /// the checks that cannot pass says so ([`super::certain`]): it reports nothing of such a
    /// point.
    dead: bool,
}

/// A fact `x - y <= c`.
pub(super) type Le = (Term, Term, i128);

/// The facts `x - y <= c` of a state, with what was worked out of them ([`Reach`]) kept for
/// the next question, until they change: they are read as the map they are, and changed
/// through [`Facts::change`] alone, which ends what was worked out.
#[derive(Clone, Default)]
struct Facts {
    map: BTreeMap<(Term, Term), i128>,
    reach: RefCell<Option<Rc<Reach>>>,
}

impl Facts {
    /// The facts, to change.
    fn change(&mut self) -> &mut BTreeMap<(Term, Term), i128> {
        *self.reach.get_mut() = None;
        &mut self.map
    }

    /// What is worked out of the facts as they are.
    fn reach(&self, terms: &Terms) -> Rc<Reach> {
        (self.reach.borrow_mut())
            .get_or_insert_with(|| {
                Rc::new(Reach {
                    steps: Steps::new(&self.map, terms),
                    from: RefCell::new(Vec::new()),
                })
            })
            .clone()
    }
}

impl std::ops::Deref for Facts {
    type Target = BTreeMap<(Term, Term), i128>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl PartialEq for Facts {
    fn eq(&self, other: &Facts) -> bool {
        self.map == other.map
    }
}

impl std::fmt::Debug for Facts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.map.fmt(f)
    }
}

/// Some facts as a graph, and what was asked of it so far: for each term asked from, how far
/// every term is.
struct Reach {
    steps: Steps,
    from: RefCell<Vec<Rc<From>>>,
}

impl Reach {
    /// The least `c` for `x - t <= c`, for each term `t`.
    fn from(&self, terms: &Terms, x: Term) -> Rc<From> {
        if let Some(known) = self.from.borrow().iter().find(|f| f.of == x) {
            return known.clone();
        }
        let from = Rc::new(self.steps.from(terms, x));
        self.from.borrow_mut().push(from.clone());
        from
    }
}

/// What more holds where a `bool` local is true, and where it is false: `None` where it
/// never is.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Flag {
    pub(super) yes: Option<Vec<Le>>,
    pub(super) no: Option<Vec<Le>>,
}

/// What is known of the `int` in the `Some` a `Range`'s `next` gave.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Given {
    /// It is at least each of these.
    pub(super) least: Vec<Lin>,
    /// It is less than this, if that is known.
    pub(super) below: Option<Lin>,
}

/// Some facts `x - y <= c` as steps between the terms they name, each from `x` to `y` and of
/// length `c`: the least `c` they give for two terms is the shortest way from one to the
/// other, over the steps and over what every term is between.
struct Steps {
    /// The terms the facts name, in order, and zero (at `zero`).
    nodes: Vec<Term>,
    zero: usize,
    /// Each fact, by its terms' places in `nodes`.
    steps: Vec<(u32, u32, i128)>,
    /// For each node, the steps to zero and from it: the greatest it can be, and less its
    /// least.
    bounds: Vec<(i128, i128)>,
}

impl Steps {
    fn new(le: &BTreeMap<(Term, Term), i128>, terms: &Terms) -> Steps {
        let mut nodes = vec![ZERO];
        for &(a, b) in le.keys() {
            nodes.push(a);
            nodes.push(b);
        }
        nodes.sort_unstable();
        nodes.dedup();
        let at = |t: Term| nodes.binary_search(&t).expect("a node").fit::<u32>();
        Steps {
            steps: (le.iter()).map(|(&(a, b), &c)| (at(a), at(b), c)).collect(),
            bounds: (nodes.iter())
                .map(|&t| (terms.greatest(t), -terms.least(t)))
                .collect(),
            zero: at(ZERO) as usize,
            nodes,
        }
    }

    /// The least `c` for `x - t <= c`, for each term `t`.
    fn from(&self, terms: &Terms, x: Term) -> From {
        let mut far: Vec<Option<i128>> = vec![None; self.nodes.len()];
        match self.nodes.binary_search(&x) {
            Ok(at) => far[at] = Some(0),
            // A term no fact names is between what every such term is.
            Err(_) => far[self.zero] = Some(terms.greatest(x)),
        }
        for _ in 0..self.nodes.len() {
            let mut changed = false;
            let mut step = |far: &mut Vec<Option<i128>>, from: usize, to: usize, c: i128| {
                if let Some(d) = far[from]
                    && far[to].is_none_or(|known| d + c < known)
                {
                    far[to] = Some(d + c);
                    changed = true;
                }
            };
            for &(a, b, c) in &self.steps {
                step(&mut far, a as usize, b as usize, c);
            }
            for (i, &(greatest, least)) in self.bounds.iter().enumerate() {
                if i != self.zero {
                    step(&mut far, i, self.zero, greatest);
                    step(&mut far, self.zero, i, least);
                }
            }
            if !changed {
                break;
            }
        }
        let far = (far.into_iter())
            .map(|d| d.expect("every term is within an `int` of zero"))
            .collect();
        From { of: x, far }
    }
}

/// The least `c` some facts give for `x - t <= c`, for one `x` and each term `t` of their
/// [`Steps`].
struct From {
    of: Term,
    far: Vec<i128>,
}

impl From {
    /// The least `c` for `x - y <= c`.
    fn to(&self, steps: &Steps, terms: &Terms, y: Term) -> i128 {
        if y == self.of {
            return 0;
        }
        match steps.nodes.binary_search(&y) {
            Ok(at) => self.far[at],
            // A term no fact names is between what every such term is.
            Err(_) => self.far[steps.zero] - terms.least(y),
        }
    }
}

/// The facts of a state, asked of one term after another: what is worked out from a term is
/// kept for the next question from the same one.
struct Gaps<'a> {
    st: &'a State,
    terms: &'a Terms,
    reach: Rc<Reach>,
    last: Option<Rc<From>>,
}

impl<'a> Gaps<'a> {
    fn new(st: &'a State, terms: &'a Terms) -> Gaps<'a> {
        Gaps {
            st,
            terms,
            reach: st.le.reach(terms),
            last: None,
        }
    }

    /// The least `c` the facts give for `x - y <= c`, of any two terms.
    fn gap_of(&mut self, x: Term, y: Term) -> i128 {
        let (a, b) = (self.st.canon(x), self.st.canon(y));
        if self.last.as_ref().is_none_or(|l| l.of != a.term) {
            self.last = Some(self.reach.from(self.terms, a.term));
        }
        let from = self.last.as_ref().expect("made");
        from.to(&self.reach.steps, self.terms, b.term) + a.add - b.add
    }
}

impl State {
    /// A point nothing is known of, which no path comes to if it is `dead`.
    pub(super) fn nothing(dead: bool) -> State {
        State {
            dead,
            ..State::default()
        }
    }

    /// Whether the facts show that no path comes here.
    pub(super) fn is_dead(&self) -> bool {
        self.dead
    }

    /// No path comes here.
    pub(super) fn end(&mut self) {
        self.dead = true;
    }

    /// Ends what is known by `local`, which is written.
    pub(super) fn forget_local(&mut self, local: Local) {
        self.given.remove(&local);
        self.flags.remove(&local);
        self.differs.remove(&local);
        self.cases.remove(&local);
    }

    /// The terms but zero that are the same as another or that a fact `x - y <= c` names.
    pub(super) fn terms(&self) -> Vec<Term> {
        let mut all: Vec<Term> = self.same.keys().copied().collect();
        all.extend(self.le.keys().flat_map(|&(x, y)| [x, y]));
        all.retain(|t| *t != ZERO);
        all.sort_unstable();
        all.dedup();
        all
    }

    /// The first facts `x - y <= c`, as many as a flag keeps.
    pub(super) fn first(&self) -> Vec<Le> {
        (self.le.iter().map(|(&(x, y), &c)| (x, y, c)))
            .take(FLAG_ROOM)
            .collect()
    }

    /// The facts `x != c`.
    pub(super) fn unequal(&self) -> Vec<(Term, i128)> {
        self.not.iter().copied().collect()
    }

    /// What `t` is at least, as it is now: the one value it is, or all the facts say.
    pub(super) fn at_least(&self, t: Term) -> Vec<Lin> {
        let is = self.canon(t);
        if is.term != t {
            return vec![is];
        }
        (self.le.iter())
            .filter(|&(&(_, y), _)| y == t)
            .map(|(&(x, _), &c)| Lin { term: x, add: -c })
            .collect()
    }

    /// The terms known to be what `t` is.
    pub(super) fn same_as(&self, t: Term) -> impl Iterator<Item = Term> {
        (self.same.iter())
            .filter(move |(_, of)| **of == Lin { term: t, add: 0 })
            .map(|(same, _)| *same)
    }

    /// Ends what `t` is known to be the same as, and gives it: `t` is then spoken of by itself.
    pub(super) fn part(&mut self, t: Term) -> Option<Lin> {
        self.same.remove(&t)
    }

    /// What holds where the `bool` local `local` is true and where it is false.
    pub(super) fn flag(&self, local: Local) -> Option<&Flag> {
        self.flags.get(&local)
    }

    /// Notes what holds by the `bool` local `local`: the first noted goes where there is no room.
    pub(super) fn note_flag(&mut self, local: Local, flag: Flag) {
        if self.flags.len() >= FLAGS
            && let Some((gone, _)) = self.flags.pop_first()
        {
            self.differs.remove(&gone);
        }
        self.flags.insert(local, flag);
    }

    /// The facts `x != c` that hold where `local` is true.
    pub(super) fn unequal_by(&self, local: Local) -> Vec<(Term, i128)> {
        self.differs.get(&local).cloned().unwrap_or_default()
    }

    /// Notes the facts `x != c` that hold where `local` is true, if it has a flag.
    pub(super) fn note_unequal_by(&mut self, local: Local, facts: Vec<(Term, i128)>) {
        if !facts.is_empty() && self.flags.contains_key(&local) {
            self.differs.insert(local, facts);
        }
    }

    /// The variants the enum in `local` may hold, each with what holds where it does.
    pub(super) fn cases(&self, local: Local) -> Option<&Vec<(u32, Vec<Le>)>> {
        self.cases.get(&local)
    }

    /// Notes the variants the enum in `local` may hold.
    pub(super) fn note_cases(&mut self, local: Local, cases: Vec<(u32, Vec<Le>)>) {
        self.cases.insert(local, cases);
    }

    /// Notes that the enum in `local` holds variant `v`, or that it does not (`holds`): what
    /// holds where it holds the variant it is now known to, the one asked about or the one
    /// left where it is not that one.
    pub(super) fn note_variant(&mut self, terms: &Terms, local: Local, v: i64, holds: bool) {
        if let Some(cases) = self.cases.get_mut(&local) {
            cases.retain(|(w, _)| (i64::from(*w) == v) == holds);
            if let [(_, facts)] = &cases[..] {
                for (x, y, c) in facts.clone() {
                    let (x, y) = (self.canon(x), self.canon(y));
                    self.note_le(terms, x.term, y.term, c - x.add + y.add);
                }
            }
        }
    }

    /// Notes what a `Range`'s `next` gave into `local`.
    pub(super) fn note_given(&mut self, local: Local, given: Given) {
        self.given.insert(local, given);
    }

    /// What a `Range`'s `next` gave into `local`, which is known no more.
    pub(super) fn take_given(&mut self, local: Local) -> Option<Given> {
        self.given.remove(&local)
    }

    /// Notes that `t` is now `value`, which the write of `t`'s place left standing.
    pub(super) fn define(&mut self, terms: &Terms, t: Term, value: Lin) {
        if value.term == t {
            return;
        }
        if terms.of(t).memory {
            self.note_le(terms, t, value.term, value.add);
            self.note_le(terms, value.term, t, -value.add);
        } else if self.same.len() < SAME_ROOM {
            self.same.insert(t, value);
        }
    }

    /// Whether the facts can all hold: no two contradict each other. Where they cannot,
    /// no path comes to the point they are of.
    pub(super) fn consistent(&self, terms: &Terms) -> bool {
        if self.cases.values().any(|c| c.is_empty()) {
            return false;
        }
        let exact = |x: Term, c: i128| {
            let x = self.canon(x);
            self.range(terms, x) == (c, c)
        };
        if self.not.iter().any(|&(x, c)| exact(x, c)) {
            return false;
        }
        if self.le.is_empty() {
            return true;
        }
        // No way round the facts' steps, and what each term is between, is shorter than
        // nothing.
        let reach = self.le.reach(terms);
        let steps = &reach.steps;
        let mut far = vec![0i128; steps.nodes.len()];
        for _ in 0..=steps.nodes.len() {
            let mut changed = false;
            let mut step = |far: &mut Vec<i128>, from: usize, to: usize, c: i128| {
                if far[from] + c < far[to] {
                    far[to] = far[from] + c;
                    changed = true;
                }
            };
            for &(a, b, c) in &steps.steps {
                step(&mut far, a as usize, b as usize, c);
            }
            for (i, &(greatest, least)) in steps.bounds.iter().enumerate() {
                if i != steps.zero {
                    step(&mut far, i, steps.zero, greatest);
                    step(&mut far, steps.zero, i, least);
                }
            }
            if !changed {
                return true;
            }
        }
        false
    }

    /// `t` as the term the facts speak of it by.
    pub(super) fn canon(&self, t: Term) -> Lin {
        self.same
            .get(&t)
            .copied()
            .unwrap_or(Lin { term: t, add: 0 })
    }

    /// Notes `x - y <= c`, unless it says nothing new.
    fn note_le(&mut self, terms: &Terms, x: Term, y: Term, c: i128) {
        if x == y || c >= terms.greatest(x) - terms.least(y) {
            return;
        }
        // No two values the terms can have are so: nothing comes here (`a > MAX` of an
        // `int`). The fact is not kept: with what each term is between it would give ways
        // round the steps that are shorter each time they are gone round, and no range.
        if c < terms.least(x) - terms.greatest(y) {
            self.dead = true;
            return;
        }
        match self.le.get(&(x, y)) {
            Some(&known) if known <= c => {}
            None if self.le.len() >= ROOM => {}
            _ => {
                self.le.change().insert((x, y), c);
            }
        }
    }

    /// Notes `a <= b`.
    pub(super) fn note_lin_le(&mut self, terms: &Terms, a: Lin, b: Lin) {
        self.note_le(terms, a.term, b.term, b.add - a.add);
    }

    /// Notes that the comparison `a op b` holds.
    pub(super) fn assume(&mut self, terms: &Terms, op: BinOp, a: Lin, b: Lin) {
        match op {
            BinOp::Lt => self.note_lin_le(terms, a.plus(1), b),
            BinOp::Le => self.note_lin_le(terms, a, b),
            BinOp::Gt => self.note_lin_le(terms, b.plus(1), a),
            BinOp::Ge => self.note_lin_le(terms, b, a),
            BinOp::Eq => {
                self.note_lin_le(terms, a, b);
                self.note_lin_le(terms, b, a);
            }
            BinOp::Ne => {
                let (x, c) = match (a.term, b.term) {
                    (x, ZERO) => (x, b.add - a.add),
                    (ZERO, x) => (x, a.add - b.add),
                    _ => return,
                };
                if x != ZERO && self.not.len() < ROOM {
                    self.not.insert((x, c));
                }
            }
            _ => {}
        }
    }

    /// The least `c` the facts give for `x - y <= c`, for two terms no `same` fact is of.
    fn least_gap(&self, terms: &Terms, x: Term, y: Term) -> i128 {
        if x == y {
            return 0;
        }
        if self.le.is_empty() {
            return terms.greatest(x) - terms.least(y);
        }
        let reach = self.le.reach(terms);
        reach.from(terms, x).to(&reach.steps, terms, y)
    }

    /// The least `c` the facts give for `a - b <= c`.
    fn gap(&self, terms: &Terms, a: Lin, b: Lin) -> i128 {
        self.least_gap(terms, a.term, b.term) + a.add - b.add
    }

    /// Whether `a <= b` on every path.
    pub(super) fn le(&self, terms: &Terms, a: Lin, b: Lin) -> bool {
        self.gap(terms, a, b) <= 0
    }

    /// The least and the greatest value `a` can have.
    pub(super) fn range(&self, terms: &Terms, a: Lin) -> (i128, i128) {
        if a.term == ZERO {
            return (a.add, a.add);
        }
        if self.le.is_empty() {
            return (terms.least(a.term) + a.add, terms.greatest(a.term) + a.add);
        }
        let reach = self.le.reach(terms);
        let least = -reach.from(terms, ZERO).to(&reach.steps, terms, a.term);
        let greatest = reach.from(terms, a.term).to(&reach.steps, terms, ZERO);
        (least + a.add, greatest + a.add)
    }

    /// Whether `a != b` on every path.
    fn differ(&self, terms: &Terms, a: Lin, b: Lin) -> bool {
        let noted = match (a.term, b.term) {
            (x, ZERO) => self.not.contains(&(x, b.add - a.add)),
            (ZERO, x) => self.not.contains(&(x, a.add - b.add)),
            _ => false,
        };
        noted || self.le(terms, a.plus(1), b) || self.le(terms, b.plus(1), a)
    }

    /// Whether the comparison `a op b` holds on every path.
    pub(super) fn holds(&self, terms: &Terms, op: BinOp, a: Lin, b: Lin) -> bool {
        match op {
            BinOp::Lt => self.le(terms, a.plus(1), b),
            BinOp::Le => self.le(terms, a, b),
            BinOp::Gt => self.le(terms, b.plus(1), a),
            BinOp::Ge => self.le(terms, b, a),
            BinOp::Eq => self.le(terms, a, b) && self.le(terms, b, a),
            BinOp::Ne => self.differ(terms, a, b),
            _ => false,
        }
    }

    /// Whether a fact here is of the term `t`.
    pub(super) fn speaks_of(&self, t: Term) -> bool {
        self.same.iter().any(|(&k, v)| k == t || v.term == t)
            || self.le.keys().any(|&(x, y)| x == t || y == t)
            || self.not.iter().any(|&(x, _)| x == t)
    }

    /// Ends every fact of a term `dead` names.
    pub(super) fn forget(&mut self, dead: &dyn Fn(Term) -> bool) {
        self.same.retain(|&k, v| !dead(k) && !dead(v.term));
        if self.le.keys().any(|&(x, y)| dead(x) || dead(y)) {
            self.le.change().retain(|&(x, y), _| !dead(x) && !dead(y));
        }
        self.not.retain(|&(x, _)| !dead(x));
        self.given.retain(|_, g| {
            g.least.retain(|l| !dead(l.term));
            if g.below.is_some_and(|l| dead(l.term)) {
                g.below = None;
            }
            true
        });
        for flag in self.flags.values_mut() {
            for facts in [&mut flag.yes, &mut flag.no].into_iter().flatten() {
                facts.retain(|&(x, y, _)| !dead(x) && !dead(y));
            }
        }
        for facts in self.differs.values_mut() {
            facts.retain(|&(x, _)| !dead(x));
        }
        for (_, facts) in self.cases.values_mut().flatten() {
            facts.retain(|&(x, y, _)| !dead(x) && !dead(y));
        }
    }

    /// The facts of the terms, without what is known by a local: what a `bool` local being
    /// true or false adds to.
    fn of_terms(&self) -> State {
        State {
            same: self.same.clone(),
            le: self.le.clone(),
            not: self.not.clone(),
            ..State::default()
        }
    }

    /// The facts `x - y <= c` here that `base` does not give, for terms `base` speaks of by
    /// themselves.
    fn beyond(&self, terms: &Terms, base: &State) -> Vec<Le> {
        let same = (self.same.iter())
            .filter(|(k, _)| !base.same.contains_key(k))
            .flat_map(|(&k, v)| [(k, v.term, v.add), (v.term, k, -v.add)]);
        let mut base_gaps = Gaps::new(base, terms);
        (self.le.iter().map(|(&(x, y), &c)| (x, y, c)))
            .chain(same)
            .filter(|&(x, y, c)| {
                !base.same.contains_key(&x)
                    && !base.same.contains_key(&y)
                    && base_gaps.gap_of(x, y) > c
            })
            .take(FLAG_ROOM)
            .collect()
    }

    /// Notes what `local` being `value` adds, if a flag says.
    pub(super) fn decided(&mut self, terms: &Terms, local: Local, value: bool) {
        let Some(flag) = self.flags.get(&local) else {
            return;
        };
        let facts = if value { &flag.yes } else { &flag.no };
        for (x, y, c) in facts.clone().unwrap_or_default() {
            self.note_le(terms, x, y, c);
        }
        if value {
            for fact in self.differs.get(&local).cloned().unwrap_or_default() {
                if self.not.len() < ROOM {
                    self.not.insert(fact);
                }
            }
        }
    }

    /// `t` is now what it was plus `by`: its facts move with it.
    pub(super) fn moved(&mut self, t: Term, by: i128) {
        for v in self.same.values_mut() {
            if v.term == t {
                v.add -= by;
            }
        }
        for (&(x, y), c) in self.le.change() {
            if x == t {
                *c += by;
            }
            if y == t {
                *c -= by;
            }
        }
        self.not = std::mem::take(&mut self.not)
            .into_iter()
            .map(|(x, c)| if x == t { (x, c + by) } else { (x, c) })
            .collect();
        for g in self.given.values_mut() {
            for l in g.least.iter_mut().chain(&mut g.below) {
                if l.term == t {
                    l.add -= by;
                }
            }
        }
        for flag in self.flags.values_mut() {
            for facts in [&mut flag.yes, &mut flag.no].into_iter().flatten() {
                facts.retain(|&(x, y, _)| x != t && y != t);
            }
        }
        for facts in self.differs.values_mut() {
            facts.retain(|&(x, _)| x != t);
        }
        for (_, facts) in self.cases.values_mut().flatten() {
            facts.retain(|&(x, y, _)| x != t && y != t);
        }
    }

    /// Whether every fact of `other` holds here too.
    pub(super) fn gives(&self, terms: &Terms, other: &State) -> bool {
        let mut gaps = Gaps::new(self, terms);
        other.same.iter().all(|(k, v)| self.same.get(k) == Some(v))
            && (other.le.iter()).all(|(&(x, y), &c)| gaps.gap_of(x, y) <= c)
            && other.not.iter().all(|&(x, c)| {
                let x = self.canon(x);
                self.differ(terms, x, Lin::constant(c))
            })
            && other
                .given
                .iter()
                .all(|(l, g)| self.given.get(l) == Some(g))
            && other
                .flags
                .iter()
                .all(|(l, f)| self.flags.get(l) == Some(f))
            && other
                .differs
                .iter()
                .all(|(l, d)| self.differs.get(l) == Some(d))
            && other
                .cases
                .iter()
                .all(|(l, c)| self.cases.get(l) == Some(c))
            && (self.dead || !other.dead)
    }

    /// What both `self` and `other` give, where two paths meet. A fact weaker than `self`'s
    /// is dropped if `widen`.
    pub(super) fn meet(&self, terms: &Terms, other: &State, widen: bool) -> State {
        let mut out = State {
            dead: self.dead && other.dead,
            ..State::default()
        };
        for (k, v) in &self.same {
            if other.same.get(k) == Some(v) {
                out.same.insert(*k, *v);
            }
        }
        // Each pair of terms either speaks of: a term the two do not agree is the same as
        // another is spoken of by itself from here.
        let mut pairs: BTreeSet<(Term, Term)> =
            self.le.keys().chain(other.le.keys()).copied().collect();
        for s in [self, other] {
            for (&k, v) in &s.same {
                if !out.same.contains_key(&k) {
                    pairs.insert((k, v.term));
                    pairs.insert((v.term, k));
                }
            }
        }
        let (mut mine, mut theirs) = (Gaps::new(self, terms), Gaps::new(other, terms));
        for (x, y) in pairs {
            if out.same.contains_key(&x) || out.same.contains_key(&y) {
                continue;
            }
            let (mine, theirs) = (mine.gap_of(x, y), theirs.gap_of(x, y));
            if !(widen && theirs > mine) {
                out.note_le(terms, x, y, mine.max(theirs));
            }
        }
        out.not = self.not.intersection(&other.not).copied().collect();
        for (l, g) in &self.given {
            if other.given.get(l) == Some(g) {
                out.given.insert(*l, g.clone());
            }
        }
        // Where a `bool` local is true, the paths on which it is are those that hold: what
        // they give together, beyond what every path does.
        let side = |out: &State, a: Option<&Vec<Le>>, b: Option<&Vec<Le>>| {
            let with = |s: &State, facts: Option<&Vec<Le>>| {
                facts.map(|facts| {
                    let mut s = s.of_terms();
                    for &(x, y, c) in facts {
                        s.note_le(terms, x, y, c);
                    }
                    s
                })
            };
            match (with(self, a), with(other, b)) {
                (None, None) => None,
                (Some(one), None) | (None, Some(one)) => Some(one.beyond(terms, out)),
                (Some(a), Some(b)) => Some(a.meet(terms, &b, false).beyond(terms, out)),
            }
        };
        for (l, mine) in &self.flags {
            let Some(theirs) = other.flags.get(l) else {
                continue;
            };
            if mine == theirs {
                out.flags.insert(*l, mine.clone());
            } else if !widen {
                let flag = Flag {
                    yes: side(&out, mine.yes.as_ref(), theirs.yes.as_ref()),
                    no: side(&out, mine.no.as_ref(), theirs.no.as_ref()),
                };
                out.flags.insert(*l, flag);
            }
        }
        // And of the facts `x != c`: those every path on which the local is true gives, of
        // its own or by the local, beyond what every path does.
        for l in out.flags.keys() {
            let (mine, theirs) = (self.differs.get(l), other.differs.get(l));
            if widen {
                if let Some(mine) = mine.filter(|_| mine == theirs) {
                    out.differs.insert(*l, mine.clone());
                }
                continue;
            }
            let with = |s: &State, facts: Option<&Vec<(Term, i128)>>| {
                let mut all = s.not.clone();
                all.extend(facts.into_iter().flatten().copied());
                s.flags[l].yes.as_ref().map(|_| all)
            };
            let both = match (with(self, mine), with(other, theirs)) {
                (None, None) => continue,
                (Some(one), None) | (None, Some(one)) => one,
                (Some(a), Some(b)) => a.intersection(&b).copied().collect(),
            };
            let beyond: Vec<(Term, i128)> = (both.difference(&out.not).copied())
                .filter(|(x, _)| !out.same.contains_key(x))
                .take(FLAG_ROOM)
                .collect();
            if !beyond.is_empty() {
                out.differs.insert(*l, beyond);
            }
        }
        // Where an enum's local holds a variant, likewise: the paths on which it does.
        for (l, mine) in &self.cases {
            let Some(theirs) = other.cases.get(l) else {
                continue;
            };
            if mine == theirs {
                out.cases.insert(*l, mine.clone());
            } else if !widen {
                fn of(cases: &[(u32, Vec<Le>)], v: u32) -> Option<&Vec<Le>> {
                    cases.iter().find(|(w, _)| *w == v).map(|(_, facts)| facts)
                }
                let mut variants: Vec<u32> = mine.iter().chain(theirs).map(|(v, _)| *v).collect();
                variants.sort_unstable();
                variants.dedup();
                let cases = (variants.into_iter())
                    .filter_map(|v| Some((v, side(&out, of(mine, v), of(theirs, v))?)))
                    .collect();
                out.cases.insert(*l, cases);
            }
        }
        out
    }
}
