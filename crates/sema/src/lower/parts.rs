//! Lowering a call of a part of a template (`comptime.template.part.1`): the part's body, in
//! the call's place. Its names mean what they mean where it is written: of the template it sees
//! what its parameters name, and nothing else.

use moddil_syntax::ast::{self, AstNode};
use moddil_syntax::{SyntaxKind as K, SyntaxNode, TextRange};

use super::names::Names;
use super::templates::Reflect;
use super::{Local, Lowerer, node_at};
use crate::hir::{ExprId, ExprKind, LocalId, PatKind, Stmt};
use crate::items::{Part, PartParam};
use crate::resolve::resolve_type;
use crate::{Code, Ty};

impl<'a> Lowerer<'a> {
    /// The call `node` of `func`, which is `part`.
    pub(super) fn part_call(&mut self, func: u32, part: &'a Part, node: &SyntaxNode) -> ExprId {
        let range = node.text_range();
        let sig = &self.items.fns[func as usize];
        let why = if self.template.is_none() {
            Some("a part of a template is called only by a template, or by another part of one")
        } else if sig.src != self.src {
            Some("a part of a template is in the file of the template that calls it")
        } else if self.parts.iter().any(|(f, _)| *f == func) {
            Some("a part of a template does not call itself: its body is in the call's place")
        } else {
            None
        };
        if let Some(why) = why {
            self.report(Code::E1007, range, why);
            return self.missing(range);
        }
        let args: Vec<ast::Expr> = node
            .child(K::ARG_LIST)
            .and_then(ast::ArgList::cast)
            .map(|l| l.args().filter_map(|a| a.expr()).collect())
            .unwrap_or_default();
        if args.len() != part.params.len() {
            self.report(
                Code::E0202,
                range,
                format!(
                    "`{}` takes {} argument{}, and is given {}",
                    sig.name,
                    part.params.len(),
                    if part.params.len() == 1 { "" } else { "s" },
                    args.len()
                ),
            );
            return self.missing(range);
        }
        let root = std::iter::successors(Some(node.clone()), SyntaxNode::parent).last();
        let Some(written) = root
            .and_then(|r| node_at(&r, K::FN_ITEM, sig.node))
            .and_then(ast::FnItem::cast)
        else {
            return self.missing(range);
        };
        let types: Vec<Option<ast::Type>> = written
            .params()
            .map(|l| l.params().map(|p| p.ty()).collect())
            .unwrap_or_default();
        let var = (part.params.iter())
            .find(|(_, what)| *what == PartParam::Type)
            .map_or("", |(name, _)| name.as_str());
        // The arguments are the caller's: lowered before its names are put aside.
        let mut reflected = Vec::new();
        let mut names = Names::default();
        let mut stmts = Vec::new();
        for (((name, what), arg), ty) in part.params.iter().zip(&args).zip(types) {
            let at = arg.syntax();
            let given = match what {
                PartParam::Type => self.names_template(at),
                PartParam::Field => self
                    .reflected(at)
                    .map(|f| reflected.push((name.clone(), Reflect::Field(f))))
                    .is_some(),
                PartParam::Variant => self
                    .reflected_variant(at)
                    .map(|v| reflected.push((name.clone(), Reflect::Variant(v))))
                    .is_some(),
                PartParam::Value => {
                    let value = self.expr(arg);
                    let ty = self.part_type(func, var, ty);
                    let (local, set) = self.part_local(name, ty, value, at.text_range());
                    names.bind(name.clone(), local);
                    stmts.push(set);
                    true
                }
            };
            if !given {
                let is = match what {
                    PartParam::Field => "a field an `inline for` names",
                    PartParam::Variant => "a variant an `inline for` names",
                    _ => "the template's own type parameter",
                };
                self.report(Code::E1007, at.text_range(), format!("`{name}` takes {is}"));
                return self.missing(range);
            }
        }
        let Some(body) = written.body() else {
            return self.missing(range);
        };
        let body = self.within_part(func, var, reflected, names, |this| this.block(&body));
        let ret = crate::collect::parts::result_type(&written);
        let ret = ret.map_or(Ty::Unit, |t| self.part_type(func, var, Some(t)));
        if ret == Ty::Unit {
            stmts.push(Stmt::Expr {
                expr: body,
                semi: true,
                observe: false,
            });
            return self.part_block(stmts, None, range);
        }
        let (local, set) = self.part_local("{part}", ret, body, range);
        stmts.push(set);
        let value = self.alloc(ExprKind::Local(local), range);
        self.part_block(stmts, Some(value), range)
    }

    /// What `lower` gives in the body of part `func`, where `var` names the template's type,
    /// and only `reflected` and `names` are in scope.
    fn within_part<T>(
        &mut self,
        func: u32,
        var: &'a str,
        reflected: Vec<(String, Reflect)>,
        names: Names,
        lower: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let module = self.items.fns[func as usize].module;
        let template = self.types.template.map(|(_, ty)| (var, ty));
        let outer = (
            std::mem::replace(&mut self.names, names),
            std::mem::replace(&mut self.reflected, reflected),
            std::mem::take(&mut self.known),
            std::mem::take(&mut self.types.named),
            std::mem::replace(&mut self.types.template, template),
            std::mem::replace(&mut self.types.module, module),
            self.types.self_ty.take(),
            self.types.impl_assoc.take(),
        );
        self.parts.push((func, self.closure));
        let body = lower(self);
        self.parts.pop();
        (
            self.names,
            self.reflected,
            self.known,
            self.types.named,
            self.types.template,
            self.types.module,
            self.types.self_ty,
            self.types.impl_assoc,
        ) = outer;
        body
    }

    /// The type `written` in part `func`'s signature, where `var` names the template's type.
    /// What is wrong with it is reported where the part is collected.
    fn part_type(&mut self, func: u32, var: &'a str, written: Option<ast::Type>) -> Ty {
        let Some(t) = written else { return Ty::Error };
        self.within_part(func, var, Vec::new(), Names::default(), |this| {
            resolve_type(&t, &this.types, &mut Vec::new())
        })
    }

    /// A local `name` of type `ty`, and the statement that gives it `value`.
    fn part_local(
        &mut self,
        name: &str,
        ty: Ty,
        value: ExprId,
        range: TextRange,
    ) -> (LocalId, Stmt) {
        let local = self.out.body.locals.alloc(Local {
            name: name.to_string(),
            mutable: false,
            range,
            closure: self.closure,
        });
        let pat = self.alloc_pat(PatKind::Bind { local, sub: None }, range);
        let set = Stmt::Let {
            pat,
            ty: Some(ty),
            init: Some(value),
            else_: None,
        };
        (local, set)
    }

    /// The block of `stmts` and `tail` a call of a part is.
    fn part_block(&mut self, stmts: Vec<Stmt>, tail: Option<ExprId>, range: TextRange) -> ExprId {
        self.alloc(
            ExprKind::Block {
                stmts,
                tail,
                observe_tail: false,
            },
            range,
        )
    }

    /// Whether what is being lowered is a part's own code, in no closure of it: a `return`
    /// there would leave the method that calls the part.
    pub(super) fn in_part(&self) -> bool {
        self.parts
            .last()
            .is_some_and(|(_, closure)| *closure == self.closure)
    }

    /// The problem of a `return` or `escape` at `range` that would leave a part's caller.
    pub(super) fn leaves_part(&mut self, range: TextRange) -> ExprId {
        self.report(
            Code::E1007,
            range,
            "a part of a template gives the value its block ends with: a `return` here would be \
             the method's that calls it",
        );
        self.missing(range)
    }
}
