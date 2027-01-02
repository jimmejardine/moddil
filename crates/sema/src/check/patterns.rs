//! Patterns: checked against the type of the value they match, and the names they bind.

use moddil_cast::Low;
use moddil_syntax::TextRange;
use moddil_syntax::ast::IntValue;

use crate::hir::{LocalId, PatId, PatKind};
use crate::{AdtId, Code, Ty, TypeId};

use super::finish::Deferred;
use super::{Checker, index, tuple_positions};

impl Checker<'_> {
    /// The range and name of the integer type an integer pattern is matched against: the
    /// expected type if it is an integer type (or a refinement of one), else `int`, which the
    /// pattern then makes it. `None` if it is some other type.
    fn int_pattern_type(&mut self, expected: &Ty) -> Option<(i128, u128, String)> {
        let t = self.norm(expected);
        match self.items.plain(&t) {
            Ty::Num(crate::Num::U128) => Some((0, u128::MAX, "u128".to_string())),
            Ty::Num(n) if !n.is_float() => {
                let (lo, hi) = n.literal_range();
                Some((lo, hi.cast_unsigned(), n.name().to_string()))
            }
            _ if self.coerce(&Ty::Int, expected) => {
                Some((i128::from(i64::MIN), i64::MAX as u128, "int".to_string()))
            }
            _ => None,
        }
    }

    /// Whether `p` contains a pattern already reported as an error while lowering.
    pub(super) fn has_missing(&self, p: PatId) -> bool {
        match &self.body.pats[p].kind {
            PatKind::Missing => true,
            PatKind::Bind { sub, .. } => sub.is_some_and(|s| self.has_missing(s)),
            PatKind::Tuple { pats, .. } | PatKind::Slice { pats, .. } | PatKind::Or(pats) => {
                pats.iter().any(|&s| self.has_missing(s))
            }
            PatKind::Adt { fields, .. } => fields.iter().any(|&(_, s)| self.has_missing(s)),
            PatKind::Ref { pat, .. } => self.has_missing(*pat),
            _ => false,
        }
    }

    /// Checks that `p` can match a value of type `expected`, and gives its bindings their types.
    /// `mode` is `Some(mutable)` while matching through a borrow: names then bind borrows of the
    /// parts they match (`syntax.md`: binding modes).
    pub(super) fn check_pat(&mut self, p: PatId, expected: &Ty, mode: Option<bool>) {
        let mut expected = self.norm(expected);
        self.out.pat_types[index(p)] = expected.clone();
        let tests_value = matches!(
            self.body.pats[p].kind,
            PatKind::Int(_)
                | PatKind::Char(_)
                | PatKind::Str(_)
                | PatKind::Bool(_)
                | PatKind::Range { .. }
                | PatKind::Unit
                | PatKind::Tuple { .. }
                | PatKind::Slice { .. }
                | PatKind::Adt { .. }
        );
        // A refined value is matched as its base, and its parts bound as the base's
        // (`refine.pat.3`): what a name binds is a value moved or copied out, or a shared
        // borrow. A `&mut` borrow of a part is refused once the body is checked (`lent.rs`).
        let as_base = tests_value;
        if as_base {
            expected = self.items.plain(&expected);
        }
        // A refinement of a base that is not a borrow tests, through a borrow, what it points to
        // (`refine.pat.2`).
        let tests_value = tests_value
            || matches!(self.body.pats[p].kind, PatKind::Refined { refinement, .. }
                if !matches!(self.items.types[refinement].ty, Ty::Ref(..)));
        // A string literal matches a `&str` itself.
        let str_lit = matches!(self.body.pats[p].kind, PatKind::Str(_))
            && matches!(&expected, Ty::Ref(_, t) if **t == Ty::Str);
        if tests_value
            && !str_lit
            && let Ty::Ref(m, inner) = &expected
        {
            // Matching through a borrow: test what it points to, and bind borrows.
            self.out.pat_derefs.insert(p);
            let mode = Some(mode.map_or(*m, |outer| outer && *m));
            let mut inner = self.norm(inner);
            if as_base {
                inner = self.items.plain(&inner);
            }
            self.check_pat_kind(p, &inner, mode);
        } else {
            self.check_pat_kind(p, &expected, mode);
        }
    }

    /// Reports that pattern `p` matches `found`, where the value matched is an `expected`.
    fn mismatched(&mut self, p: PatId, expected: &Ty, found: &str) {
        let (range, shown) = (self.body.pats[p].range, self.show(expected));
        self.report(
            Code::E0201,
            range,
            format!("expected `{shown}`, but this pattern matches {found}"),
        );
    }

    fn check_pat_kind(&mut self, p: PatId, expected: &Ty, mode: Option<bool>) {
        // A quantity's pattern, with its unit (`unit.pat.1`).
        if matches!(
            self.body.pats[p].kind,
            PatKind::Int(_) | PatKind::Range { chars: false, .. }
        ) && (self.body.pat_units.contains_key(&p) || matches!(expected, Ty::Quantity(..)))
        {
            self.quantity_pat(p, expected);
            return;
        }
        if let PatKind::OfType { adt, .. } | PatKind::Adt { adt, .. } = self.body.pats[p].kind
            && let Ty::Errors(members) = expected
        {
            self.check_member_pat(p, adt, members, expected, mode);
            return;
        }
        match &self.body.pats[p].kind {
            PatKind::Missing | PatKind::Wild => {}
            &PatKind::OfType { adt, pat } => match expected {
                Ty::Adt(a, ..) if *a == adt => self.check_pat(pat, expected, mode),
                Ty::Error => self.check_pat(pat, expected, mode),
                _ => {
                    let name = &self.items.adts[adt].name;
                    self.mismatched(p, expected, &format!("`{name}`"));
                    self.check_pat(pat, &Ty::Error, mode);
                }
            },
            PatKind::Refined {
                refinement,
                args,
                pat,
            } => self.check_refined_pat(p, (*refinement, args), *pat, expected, mode),
            &PatKind::Bind { local, sub } => {
                self.out.local_types[index(local)] = match mode {
                    Some(m) => {
                        self.out.by_ref.insert(p, m);
                        Ty::reference(m, expected.clone())
                    }
                    None => expected.clone(),
                };
                if let Some(s) = sub {
                    self.check_pat(s, expected, mode);
                }
            }
            &PatKind::Ref { mutable, pat } => {
                self.check_ref_pat(p, mutable, pat, expected, mode);
            }
            // An integer literal matches a value of any integer type it fits (`pat.lit.1`).
            &PatKind::Int(v) => {
                self.ints_fit(p, &[v], expected);
            }
            PatKind::Bool(_) => self.check_literal_pat(p, &Ty::Bool, "a `bool`", expected),
            PatKind::Char(_) => self.check_literal_pat(p, &Ty::Char, "a `char`", expected),
            PatKind::Str(_) => {
                self.check_literal_pat(p, &Ty::reference(false, Ty::Str), "a `&str`", expected);
            }
            PatKind::Unit => self.check_literal_pat(p, &Ty::Unit, "`()`", expected),
            &PatKind::Range {
                lo,
                hi,
                inclusive,
                chars,
            } => {
                let fits = if !chars {
                    let ends: Vec<IntValue> = [Some(lo), hi].into_iter().flatten().collect();
                    self.ints_fit(p, &ends, expected)
                } else if self.coerce(&Ty::Char, expected) {
                    true
                } else {
                    self.mismatched(p, expected, "a `char`");
                    false
                };
                if fits && hi.is_some_and(|hi| hi < lo || (hi == lo && !inclusive)) {
                    self.report(
                        Code::E0214,
                        self.body.pats[p].range,
                        "this range is empty, so the pattern matches nothing",
                    );
                }
            }
            PatKind::Slice {
                pats,
                rest,
                rest_pat,
            } => {
                let elem = self.check_slice_pat(p, pats, rest.is_some(), expected, mode);
                if let Some(r) = *rest_pat {
                    // The elements `..` stands for are a slice, so they are bound as a borrow.
                    if mode.is_none() {
                        self.report(
                            Code::E0605,
                            self.body.pats[r].range,
                            "the elements `..` stands for have no size of their own, so they are \
                             bound only when the array or slice is matched through a borrow",
                        );
                    }
                    self.check_pat(r, &Ty::Slice(elem.into()), mode);
                }
            }
            PatKind::Tuple { pats, rest } => self.check_tuple_pat(p, pats, *rest, expected, mode),
            PatKind::Adt {
                adt,
                variant,
                fields,
            } => self.check_adt_pat(p, (*adt, *variant), fields, expected, mode),
            PatKind::Or(alts) => {
                for &a in alts {
                    self.check_pat(a, expected, mode);
                }
            }
        }
    }

    /// A pattern of `adt`, a member of the error set `expected`: it matches the set's values that
    /// are that member, as the member (`err.set.2`).
    fn check_member_pat(
        &mut self,
        p: PatId,
        adt: AdtId,
        members: &[Ty],
        expected: &Ty,
        mode: Option<bool>,
    ) {
        let Some(m) = members.iter().find(|m| m.adt() == Some(adt)) else {
            let (name, shown) = (&self.items.adts[adt].name, self.show(expected));
            self.report(
                Code::E0201,
                self.body.pats[p].range,
                format!("`{name}` is not a member of `{shown}`"),
            );
            return;
        };
        self.out.set_patterns.insert(p, expected.clone());
        match self.body.pats[p].kind {
            PatKind::OfType { pat, .. } => self.check_pat(pat, m, mode),
            _ => self.check_pat_kind(p, m, mode),
        }
    }

    /// A literal pattern, which matches `found`: the value is of the literal's type `ty`.
    fn check_literal_pat(&mut self, p: PatId, ty: &Ty, found: &str, expected: &Ty) {
        if !self.coerce(ty, expected) {
            self.mismatched(p, expected, found);
        }
    }

    /// Whether the integers `vs` of pattern `p` are all of the integer type `expected`, reporting
    /// the first that is not.
    fn ints_fit(&mut self, p: PatId, vs: &[IntValue], expected: &Ty) -> bool {
        let Some((lo, hi, name)) = self.int_pattern_type(expected) else {
            self.mismatched(p, expected, "an integer");
            return false;
        };
        let Some(v) = vs.iter().find(|v| !v.fits(lo, hi)) else {
            return true;
        };
        self.report(
            Code::E0204,
            self.body.pats[p].range,
            format!("`{v}` does not fit in `{name}`, which holds {lo} to {hi}"),
        );
        false
    }

    /// `p: X` (`refine.pat.1`), `X` being a refinement and its type arguments: a value of `X`'s
    /// base (or an `X`) tested by its predicate, which `pat` then matches.
    fn check_refined_pat(
        &mut self,
        p: PatId,
        (refinement, args): (TypeId, &[Ty]),
        pat: PatId,
        expected: &Ty,
        mode: Option<bool>,
    ) {
        let range = self.body.pats[p].range;
        let args: Vec<Ty> = args.iter().map(|t| self.instantiate(t)).collect();
        let def = &self.items.types[refinement];
        let refined = Ty::Refined(refinement, def.name.as_str().into(), args.into());
        let base = self.items.base(&refined);
        let def = &self.items.types[refinement];
        if !self.coerce(expected, &base) && !self.coerce(expected, &refined) {
            let shown = self.show(expected);
            let name = def.name.clone();
            self.report(
                Code::E0201,
                range,
                format!("`{name}` refines `{base}`, but the value matched is a `{shown}`"),
            );
            return;
        }
        // The predicate runs on a copy of the value, or on the value itself, which it
        // gives back; one matched through a borrow is tested where it is, through the
        // borrow (`refine.pat.2`).
        let by_ref = def
            .refinement
            .as_ref()
            .is_some_and(|r| r.holds_ref.is_some());
        if !self.solver.is_copy(&base) && base != Ty::Error && mode.is_some() && !by_ref {
            self.out.diagnostics.push(crate::Diagnostic::unsupported(
                range,
                "a refinement test, through a borrow, of a value that is not `Copy`",
            ));
        }
        self.check_pat(pat, &refined, mode);
    }

    /// `&pat` or `&mut pat`.
    fn check_ref_pat(
        &mut self,
        p: PatId,
        mutable: bool,
        pat: PatId,
        expected: &Ty,
        mode: Option<bool>,
    ) {
        let inner = match expected {
            Ty::Ref(m, inner) if *m == mutable && mode.is_none() => (**inner).clone(),
            Ty::Error => Ty::Error,
            _ => {
                let form = if mutable {
                    "`&mut` pattern"
                } else {
                    "`&` pattern"
                };
                self.mismatched(p, expected, &format!("a borrow (a {form})"));
                Ty::Error
            }
        };
        self.check_pat(pat, &inner, None);
        // `&x` copies what the borrow points to, so only `Copy` values can be bound.
        let mut binds = Vec::new();
        self.value_bindings(pat, &mut binds);
        for (local, at) in binds {
            self.deferred.push(Deferred::CopyOut(local, at));
        }
    }

    /// `[a, .., z]` (`pat.slice.1`): an array of a length the elements `pats` fit, or a slice.
    /// `rest` is whether it has a `..`. Returns the type of the elements.
    fn check_slice_pat(
        &mut self,
        p: PatId,
        pats: &[PatId],
        rest: bool,
        expected: &Ty,
        mode: Option<bool>,
    ) -> Ty {
        let (elem, len) = match expected {
            Ty::Array(t, n) => (
                (**t).clone(),
                match **n {
                    Ty::Len(n) => Some(n.low::<usize>()),
                    _ => None,
                },
            ),
            Ty::Slice(t) => ((**t).clone(), None),
            Ty::Error => (Ty::Error, None),
            _ => {
                self.mismatched(p, expected, "an array or a slice");
                (Ty::Error, None)
            }
        };
        if let Some(n) = len
            && !(pats.len() == n || (rest && pats.len() < n))
        {
            let (range, shown) = (self.body.pats[p].range, self.show(expected));
            self.report(
                Code::E0213,
                range,
                format!(
                    "`{shown}` has {n} elements, but this pattern has {}",
                    pats.len()
                ),
            );
        }
        for &s in pats {
            self.check_pat(s, &elem, mode);
        }
        elem
    }

    /// `(a, .., z)`: the elements `pats`, with a `..` before the one at `rest`.
    fn check_tuple_pat(
        &mut self,
        p: PatId,
        pats: &[PatId],
        rest: Option<usize>,
        expected: &Ty,
        mode: Option<bool>,
    ) {
        let elements: Vec<Ty> = match expected {
            Ty::Tuple(ts) => ts.to_vec(),
            Ty::Error => vec![Ty::Error; pats.len()],
            Ty::Infer(_) if rest.is_none() => {
                let ts: Vec<Ty> = (0..pats.len()).map(|_| self.fresh()).collect();
                self.solver.unify(expected, &Ty::tuple(ts.clone()));
                ts
            }
            _ => {
                self.mismatched(p, expected, "a tuple");
                vec![Ty::Error; pats.len()]
            }
        };
        let fits = match rest {
            Some(_) => pats.len() <= elements.len(),
            None => pats.len() == elements.len(),
        };
        if !fits {
            let (range, shown) = (self.body.pats[p].range, self.show(expected));
            self.report(
                Code::E0213,
                range,
                format!(
                    "`{shown}` has {} elements, but this pattern has {}",
                    elements.len(),
                    pats.len()
                ),
            );
            for &s in pats {
                self.check_pat(s, &Ty::Error, None);
            }
            return;
        }
        let positions = tuple_positions(pats.len(), rest, elements.len());
        for (&s, i) in pats.iter().zip(positions) {
            self.check_pat(s, &elements[i], mode);
        }
    }

    /// A struct's or a variant's pattern, with a pattern for each of `fields`.
    fn check_adt_pat(
        &mut self,
        p: PatId,
        (adt, variant): (AdtId, u32),
        fields: &[(u32, PatId)],
        expected: &Ty,
        mode: Option<bool>,
    ) {
        let def = &self.items.adts[adt];
        let n = def.generics.params.len();
        let ty = match expected {
            Ty::Adt(a, ..) if *a == adt => expected.clone(),
            Ty::Error => def.ty_with(adt, vec![Ty::Error; n]),
            Ty::Infer(_) => {
                let args = self.solver.fresh_n(n);
                let t = self.items.adts[adt].ty_with(adt, args);
                self.solver.unify(expected, &t);
                t
            }
            _ => {
                let path = def.path(variant);
                self.mismatched(p, expected, &format!("`{path}`"));
                for &(_, s) in fields {
                    self.check_pat(s, &Ty::Error, None);
                }
                return;
            }
        };
        let types = self.items.field_types(&ty, variant);
        let is_struct = !self.items.adts[adt].is_enum;
        for &(i, s) in fields {
            let t = types[i as usize].clone();
            if is_struct {
                let at = self.body.pats[s].range;
                self.field_visible(adt, i, at);
            }
            self.check_pat(s, &t, mode);
        }
    }

    /// The names `p` binds by value (not through a borrow), with where each is bound.
    fn value_bindings(&self, p: PatId, out: &mut Vec<(LocalId, TextRange)>) {
        match &self.body.pats[p].kind {
            &PatKind::Bind { local, sub } => {
                if !self.out.by_ref.contains_key(&p) {
                    out.push((local, self.body.pats[p].range));
                }
                if let Some(s) = sub {
                    self.value_bindings(s, out);
                }
            }
            PatKind::Tuple { pats, .. } | PatKind::Or(pats) => {
                for &s in pats {
                    self.value_bindings(s, out);
                }
            }
            PatKind::Adt { fields, .. } => {
                for &(_, s) in fields {
                    self.value_bindings(s, out);
                }
            }
            _ => {}
        }
    }
}
