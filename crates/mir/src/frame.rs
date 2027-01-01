//! A body's frame, as a back end makes it: each local's layout, a table by the local's index;
//! and the source's variables, for debug info.

use moddil_cast::Fit;
use std::sync::Arc;

use moddil_layout::{Layout, Layouts};
use moddil_syntax::TextRange;

use crate::{Body, Local, ScopeId};

/// A variable of the source: a parameter or a `let` binding. What a debugger shows of a
/// frame is the variables of the scopes around where it is ([`Body::scopes`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Variable<'a> {
    /// The local that holds it. Whether that is memory or a register is the back end's to
    /// choose ([`Body::address_taken`], [`Body::used_whole`]).
    pub local: Local,
    /// Its name.
    pub name: &'a str,
    /// Where its name is declared.
    pub span: TextRange,
    /// The scope it is declared in: a parameter's is the body's own ([`ScopeId::BODY`]),
    /// though its name is in the signature, before that scope's source.
    pub scope: ScopeId,
    /// For a parameter: which, from 0.
    pub param: Option<usize>,
}

impl Body {
    /// Each local's layout, by the local's index: computed once for the body, so that
    /// lowering a use of a local looks nothing up by its type. The error is what about a
    /// local's type is not compiled yet.
    pub fn layouts(&self, layouts: &mut Layouts<'_>) -> Result<Vec<Arc<Layout>>, String> {
        self.locals.iter().map(|l| layouts.of(&l.ty)).collect()
    }

    /// The source's variables, in the order declared: the locals with a name. (A local made
    /// for a callee put in the body's place has none: `crate::inline`.)
    pub fn variables(&self) -> impl Iterator<Item = Variable<'_>> {
        self.locals.iter().enumerate().filter_map(|(i, l)| {
            Some(Variable {
                local: Local(i.fit::<u32>()),
                name: l.name.as_deref()?,
                span: l.span,
                scope: l.scope,
                param: (1..=self.arg_count).contains(&i).then(|| i - 1),
            })
        })
    }
}
