//! The code a component's calls go through (`dist.remote.1`), generated from its module's
//! syntax: for each operation (a `pub fn` of a component that is not a `client`), a struct of its
//! arguments, a method of the component's `Client` that sends them through the `Remote` effect and
//! gives back the result or the operation's own error, and the component's `__serve`, which runs
//! an operation for its JSON arguments and gives its reply; and the root module's
//! `serve(component, operation, arguments)`, which dispatches to the components.
//!
//! The code names `moddil/remote` and `moddil/serde` as `remote` and `serde`, which a mod with
//! components depends on. The compiler and the reference interpreter both add it to the program.

use crate::ast::{self, AstNode};
use crate::{SyntaxKind as K, SyntaxNode, TextRange};

/// An operation of a component: a `pub fn` of its module.
struct Operation {
    name: String,
    /// Each parameter's name and type, as written.
    params: Vec<(String, String)>,
    /// The result's type, as written, or `None` for `()`.
    ret: Option<String>,
    /// The types of the errors it can fail with, as written.
    errors: Vec<String>,
    /// Whether it is `#[idempotent]`, so a call may be retried (`dist.retry.1`).
    idempotent: bool,
}

/// The code of a component: where its `#![component(…)]` is, and each item, with whether its
/// name is declared (the client and `__serve`) or it is only for the compiler's use.
pub struct ComponentCode {
    /// Where its `#![component(…)]` is.
    pub attr: TextRange,
    /// The items, in order, each with whether its name is declared.
    pub items: Vec<(String, bool)>,
}

/// Whether the module of file `root` is a component: where its `#![component(…)]` is, and
/// whether it is a `client`, which no other component calls.
fn component_attr(root: &SyntaxNode) -> Option<(TextRange, bool)> {
    let attr = root
        .children()
        .filter(|c| c.kind() == K::INNER_ATTR)
        .find(|a| {
            a.child(K::ATTR)
                .and_then(|x| x.child(K::PATH))
                .and_then(ast::Path::cast)
                .is_some_and(|p| p.segments() == ["component"])
        })?;
    let client = attr
        .child(K::ATTR)
        .and_then(|x| x.child(K::ATTR_INPUT))
        .is_some_and(|i| i.text().to_string().contains("client"));
    Some((attr.text_range(), client))
}

/// The operations of a component's module: its `pub fn`s with bodies and plain parameters.
fn operations(root: &SyntaxNode) -> Vec<Operation> {
    let mut out = Vec::new();
    for f in root.children().filter_map(ast::FnItem::cast) {
        let node = f.syntax();
        let public = node
            .child(K::VIS)
            .is_some_and(|v| v.text().to_string().trim() == "pub");
        let Some(name) = f.name().map(|n| n.text().to_string()) else {
            continue;
        };
        if !public || node.child(K::BLOCK).is_none() {
            continue;
        }
        let mut params = Vec::new();
        let mut plain = true;
        for p in f
            .params()
            .map(|l| l.params().collect::<Vec<_>>())
            .unwrap_or_default()
        {
            let pat = p.pat().map(|x| x.syntax().text().to_string());
            let ty = p.ty().map(|t| t.syntax().text().to_string());
            match (pat, ty) {
                (Some(n), Some(t)) if n.trim().chars().all(|c| c.is_alphanumeric() || c == '_') => {
                    params.push((n.trim().to_string(), t.trim().to_string()));
                }
                _ => plain = false,
            }
        }
        if !plain {
            continue;
        }
        let ret = f
            .ret_type()
            .and_then(|r| r.ty())
            .map(|t| t.syntax().text().to_string().trim().to_string());
        let errors = node
            .child(K::EFFECT_CLAUSE)
            .map(|c| fail_types(&c.text().to_string()))
            .unwrap_or_default();
        let idempotent = node.children().any(|a| {
            a.kind() == K::OUTER_ATTR
                && a.child(K::ATTR)
                    .and_then(|x| x.child(K::PATH))
                    .and_then(ast::Path::cast)
                    .is_some_and(|p| p.segments() == ["idempotent"])
        });
        out.push(Operation {
            name,
            params,
            ret,
            errors,
            idempotent,
        });
    }
    out
}

/// The error types `fail(A | B)` in effect clause `text` lists.
fn fail_types(text: &str) -> Vec<String> {
    let Some(start) = text.find("fail(") else {
        return Vec::new();
    };
    let rest = &text[start + 5..];
    let mut depth = 0;
    let mut end = rest.len();
    for (i, c) in rest.char_indices() {
        match c {
            '(' | '<' => depth += 1,
            ')' | '>' if depth > 0 => depth -= 1,
            ')' => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    rest[..end]
        .split('|')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// The code of the component whose module is the file `root`, at path `module` in its mod (its
/// name on the wire is the path); `None` if it is not a component, is a `client`, or is the root
/// module.
pub fn component_code(root: &SyntaxNode, module: &[String]) -> Option<ComponentCode> {
    let (attr, client) = component_attr(root)?;
    if client || module.is_empty() {
        return None;
    }
    let component = module.join("::");
    let mut items: Vec<(String, bool)> = vec![
        (
            "pub struct Client { __deadline: int, __retries: int }".to_string(),
            true,
        ),
        (
            "pub fn client() -> Client { Client { __deadline: -1, __retries: -1 } }".to_string(),
            true,
        ),
    ];
    // The policy a call is made with (`dist.deadline.1`, `dist.retry.1`): -1 for one the client
    // does not set, which the topology's then gives (`dist.retry.2`).
    let mut methods = String::from(
        "pub fn within(self, deadline: Duration) -> Client { Client { __deadline: \
         deadline.nanos(), __retries: self.__retries } } pub fn retries(self, n: int) -> Client \
         { Client { __deadline: self.__deadline, __retries: n } } ",
    );
    let mut serve = String::new();
    for op in operations(root) {
        let args = format!("__Args_{}", op.name);
        let fields: Vec<String> = op.params.iter().map(|(n, t)| format!("{n}: {t}")).collect();
        let names: Vec<&str> = op.params.iter().map(|(n, _)| n.as_str()).collect();
        items.push((format!("struct {args} {{ {} }}", fields.join(", ")), true));
        let writes: String = op
            .params
            .iter()
            .map(|(n, _)| format!("out.key(\"{n}\"); self.{n}.serialize(out); "))
            .collect();
        items.push((
            format!(
                "impl serde::Serialize for {args} {{ fn serialize(&self, out: &mut \
                 serde::json::Encoder) {{ out.begin_object(); {writes}out.end_object(); }} }}"
            ),
            false,
        ));
        let reads: Vec<String> = op
            .params
            .iter()
            .map(|(n, t)| format!("{n}: d.field::<{t}>(\"{n}\")?"))
            .collect();
        items.push((
            format!(
                "impl serde::Deserialize for {args} {{ fn deserialize(d: serde::json::Decoder) \
                 -> Self with fail(serde::DecodeError) {{ {args} {{ {} }} }} }}",
                reads.join(", ")
            ),
            false,
        ));
        // The client's method: the arguments sent, the reply's result or error given back.
        let mut fails = vec!["remote::RemoteError".to_string()];
        fails.extend(op.errors.iter().cloned());
        let ret = op
            .ret
            .as_ref()
            .map_or(String::new(), |t| format!(" -> {t}"));
        let result = match &op.ret {
            Some(t) => format!("return remote::value_of::<{t}>(&__reply)?;"),
            None => "return;".to_string(),
        };
        let typed: String = op
            .errors
            .iter()
            .map(|e| {
                format!(
                    "if __error.as_str() == \"{e}\" {{ fail(remote::value_of::<{e}>(&__reply)?); \
                     }} "
                )
            })
            .collect();
        let send = format!(
            "__remote.call(\"{component}\", \"{name}\", __arguments.clone(), __deadline)",
            name = op.name
        );
        // An idempotent operation is tried again, as often as the call says, while it times out
        // or is unavailable.
        let reply = if op.idempotent {
            format!(
                "let mut __reply = String::new(); let mut __tries = 0; loop {{ let __answer: \
                 Option<String> = try {{ Some({send}?) }} catch {{ __e => {{ if __tries < \
                 __retries && remote::retryable(&__e) {{ None }} else {{ fail(__e) }} }} }}; \
                 match __answer {{ Some(r) => {{ __reply = r; break; }} None => {{ \
                 sleep(remote::backoff(__tries)); __tries += 1; }} }} }}"
            )
        } else {
            format!("let __reply = {send}?;")
        };
        methods.push_str(&format!(
            "pub fn {name}(&self, {fields}){ret} with __remote: remote::Remote, suspend, \
             fail({fails}) {{ let __arguments = serde::json::encode(&{args} {{ {names} }}); \
             let __policy = __remote.policy(\"{component}\"); let __deadline = if \
             self.__deadline > 0 {{ Some(Duration::from_nanos(self.__deadline)) }} else if \
             self.__deadline < 0 {{ __policy.deadline }} else {{ None }}; let __retries = if \
             self.__retries >= 0 {{ self.__retries }} else {{ __policy.retries }}; {reply} \
             let __error = \
             remote::error_of(&__reply)?; if __error.is_empty() {{ {result} }} {typed}\
             fail(remote::unknown_error(&__error)) }} ",
            name = op.name,
            fields = fields.join(", "),
            fails = fails.join(" | "),
            names = names.join(", "),
        ));
        // The server's side: the operation run, its reply encoded.
        let call = format!(
            "{}({})",
            op.name,
            names
                .iter()
                .map(|n| format!("__a.{n}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let q = if op.errors.is_empty() { "" } else { "?" };
        let reply = if op.ret.is_some() {
            format!("remote::ok({call}{q})")
        } else {
            format!("{{ {call}{q}; remote::done() }}")
        };
        let reply = if op.errors.is_empty() {
            reply
        } else {
            let arms: Vec<String> = op
                .errors
                .iter()
                .map(|e| format!("{e}(__e) => remote::failed(\"{e}\", __e)"))
                .collect();
            format!("try {{ {reply} }} catch {{ {} }}", arms.join(", "))
        };
        serve.push_str(&format!(
            "if __operation == \"{name}\" {{ let __a = \
             remote::arguments::<{args}>(__arguments)?; return {reply}; }} ",
            name = op.name,
        ));
    }
    items.push((format!("impl Client {{ {methods}}}"), false));
    items.push((
        format!(
            "pub(mod) fn __serve(__operation: &str, __arguments: &str) -> String with \
             fail(remote::RemoteError) {{ {serve}fail(remote::unknown_operation(\
             \"{component}\", __operation)) }}"
        ),
        true,
    ));
    Some(ComponentCode { attr, items })
}

/// The root module's `serve`, which dispatches to `components`, by their names on the wire.
/// The handler that called it, `remote`, is installed while the operation runs, so an
/// operation's own calls to other components go through it (`dist.remote.2`).
pub fn serve_code(components: &[String]) -> String {
    let arms: String = components
        .iter()
        .map(|c| {
            format!(
                "if component == \"{c}\" {{ return mod::{c}::__serve(operation, arguments)?; }} "
            )
        })
        .collect();
    format!(
        "pub(mod) fn serve(remote: &dyn remote::Remote, component: &str, operation: &str, \
         arguments: &str) -> String with fail(remote::RemoteError) {{ with remote::Remote = \
         remote {{ {arms}fail(remote::unknown_component(component)) }} }}"
    )
}
