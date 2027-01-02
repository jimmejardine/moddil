//! What a program is compiled for (`comptime.target.1`): the `target` that `if const` decides by,
//! in code (`if const target.arch == Arch::Wasm32 { … } else { … }`) and in a manifest
//! (`[[when."target.os == Os::Windows".c]]`). A predicate is read from the syntax tree, not run:
//! `true`, `false`, `!`, `&&`, `||`, parentheses, `target.os` or `target.arch` compared with
//! `==` or `!=` to one of their values, and `target.debug`.
//!
//! A predicate in code may also name a value of the mod's configuration (`comptime.config.2`):
//! `config.TRACING`, a `bool`, or `config.PRECISION == 64`, a value compared with a literal.
//! [`Pred::configured`] puts the values in, which leaves a predicate over the target alone.

use crate::SyntaxKind as K;
use crate::ast::{self, AstNode};
use crate::text::TextRange;

/// The operating system a program is compiled for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Os {
    /// Linux.
    Linux,
    /// Windows.
    Windows,
    /// macOS.
    Macos,
    /// A JavaScript host, a browser or Node, running the program as WASM.
    Browser,
}

/// The processor architecture a program is compiled for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Arch {
    /// x86-64.
    X86_64,
    /// AArch64.
    Aarch64,
    /// 32-bit WebAssembly.
    Wasm32,
}

/// A target: its operating system and architecture, and whether it is a debug build.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Target {
    /// Its operating system.
    pub os: Os,
    /// Its architecture.
    pub arch: Arch,
    /// Whether it is a debug build (`target.debug`): every build but a native `--release` one.
    pub debug: bool,
}

impl Target {
    /// WebAssembly in a JavaScript host: what `--wasm` builds.
    pub const WASM: Target = Target {
        os: Os::Browser,
        arch: Arch::Wasm32,
        debug: true,
    };

    /// The same target, for a release build: `target.debug` is false.
    #[must_use]
    pub fn release(self) -> Target {
        Target {
            debug: false,
            ..self
        }
    }

    /// The machine this runs on: what native code and the interpreter run as.
    pub fn host() -> Target {
        let os = if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        };
        let arch = if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else if cfg!(target_arch = "wasm32") {
            Arch::Wasm32
        } else {
            Arch::X86_64
        };
        Target {
            os,
            arch,
            debug: true,
        }
    }
}

/// What a predicate compares: `target.os` or `target.arch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Field {
    /// `target.os`, against `Os::…`.
    Os(Os),
    /// `target.arch`, against `Arch::…`.
    Arch(Arch),
}

/// A value of a mod's configuration (`comptime.config.1`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ConfigValue {
    /// `true` or `false`.
    Bool(bool),
    /// A whole number.
    Int(i64),
    /// Text.
    Str(String),
}

impl ConfigValue {
    /// The type `config.NAME` has (`comptime.config.3`).
    pub fn type_name(&self) -> &'static str {
        match self {
            ConfigValue::Bool(_) => "bool",
            ConfigValue::Int(_) => "int",
            ConfigValue::Str(_) => "&str",
        }
    }
}

impl std::fmt::Display for ConfigValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigValue::Bool(b) => write!(f, "{b}"),
            ConfigValue::Int(n) => write!(f, "{n}"),
            ConfigValue::Str(s) => write!(f, "{s:?}"),
        }
    }
}

/// How a configuration value is compared with a literal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Cmp {
    /// `==`.
    Eq,
    /// `!=`.
    Ne,
    /// `<`.
    Lt,
    /// `<=`.
    Le,
    /// `>`.
    Gt,
    /// `>=`.
    Ge,
}

impl Cmp {
    /// The comparison token `k` writes.
    fn of(k: K) -> Option<Cmp> {
        Some(match k {
            K::EQ_EQ => Cmp::Eq,
            K::BANG_EQ => Cmp::Ne,
            K::LT => Cmp::Lt,
            K::LT_EQ => Cmp::Le,
            K::GT => Cmp::Gt,
            K::GT_EQ => Cmp::Ge,
            _ => return None,
        })
    }

    /// The comparison with its sides exchanged: `3 < x` is `x > 3`.
    fn flipped(self) -> Cmp {
        match self {
            Cmp::Lt => Cmp::Gt,
            Cmp::Le => Cmp::Ge,
            Cmp::Gt => Cmp::Lt,
            Cmp::Ge => Cmp::Le,
            c => c,
        }
    }

    /// Whether `a` compares so with `b`: `None` if they are not of one kind, or are `bool`s or text
    /// compared for order.
    fn holds(self, a: &ConfigValue, b: &ConfigValue) -> Option<bool> {
        match (a, b) {
            (ConfigValue::Bool(a), ConfigValue::Bool(b)) => match self {
                Cmp::Eq => Some(a == b),
                Cmp::Ne => Some(a != b),
                _ => None,
            },
            (ConfigValue::Str(a), ConfigValue::Str(b)) => match self {
                Cmp::Eq => Some(a == b),
                Cmp::Ne => Some(a != b),
                _ => None,
            },
            (ConfigValue::Int(a), ConfigValue::Int(b)) => Some(match self {
                Cmp::Eq => a == b,
                Cmp::Ne => a != b,
                Cmp::Lt => a < b,
                Cmp::Le => a <= b,
                Cmp::Gt => a > b,
                Cmp::Ge => a >= b,
            }),
            _ => None,
        }
    }
}

/// A predicate over the target, and, until [`Pred::configured`], a mod's configuration.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Pred {
    /// `true` or `false`.
    Bool(bool),
    /// `!p`.
    Not(Box<Pred>),
    /// `a && b`.
    And(Box<Pred>, Box<Pred>),
    /// `a || b`.
    Or(Box<Pred>, Box<Pred>),
    /// `target.os == Os::Linux` (`true`), or with `!=` (`false`).
    Is(Field, bool),
    /// `target.debug`: whether it is a debug build.
    Debug,
    /// `config.NAME` compared with a literal; `config.NAME` alone is `== true`.
    Config(String, Cmp, ConfigValue),
}

/// What a predicate may be, for a message about one that is not.
pub const FORMS: &str = "`if const` decides by the target: `target.os` (`Os::Linux`, \
                         `Os::Windows`, `Os::Macos`, `Os::Browser`) or `target.arch` \
                         (`Arch::X86_64`, `Arch::Aarch64`, `Arch::Wasm32`) compared with `==` or \
                         `!=`, `target.debug`, a value of the mod's configuration \
                         (`config.NAME`, or one compared with a literal), `true` and `false`, \
                         with `!`, `&&`, `||` and parentheses";

impl Pred {
    /// Whether it holds for `t`.
    pub fn eval(&self, t: &Target) -> bool {
        match self {
            Pred::Bool(b) => *b,
            Pred::Not(p) => !p.eval(t),
            Pred::And(a, b) => a.eval(t) && b.eval(t),
            Pred::Or(a, b) => a.eval(t) || b.eval(t),
            Pred::Is(Field::Os(os), eq) => (t.os == *os) == *eq,
            Pred::Is(Field::Arch(arch), eq) => (t.arch == *arch) == *eq,
            Pred::Debug => t.debug,
            // [`Pred::configured`] leaves none.
            Pred::Config(..) => false,
        }
    }

    /// Whether it asks whether the build is a debug one (`target.debug`).
    pub fn has_debug(&self) -> bool {
        match self {
            Pred::Debug => true,
            Pred::Not(p) => p.has_debug(),
            Pred::And(a, b) | Pred::Or(a, b) => a.has_debug() || b.has_debug(),
            Pred::Bool(_) | Pred::Is(..) | Pred::Config(..) => false,
        }
    }

    /// Whether it names a value of the configuration.
    pub fn has_config(&self) -> bool {
        match self {
            Pred::Config(..) => true,
            Pred::Not(p) => p.has_config(),
            Pred::And(a, b) | Pred::Or(a, b) => a.has_config() || b.has_config(),
            Pred::Bool(_) | Pred::Is(..) | Pred::Debug => false,
        }
    }

    /// The predicate with each value of the configuration put in, `values` giving the mod's:
    /// one over the target alone.
    ///
    /// # Errors
    ///
    /// Why a comparison is not one of the configuration's: a name it does not have, or a
    /// literal of another kind than the value.
    pub fn configured(&self, values: &[(String, ConfigValue)]) -> Result<Pred, String> {
        Ok(match self {
            Pred::Config(name, cmp, literal) => {
                let Some((_, value)) = values.iter().find(|(n, _)| n == name) else {
                    return Err(format!(
                        "the mod's configuration has no `{name}`: its manifest's `[config]` \
                         declares its values"
                    ));
                };
                match cmp.holds(value, literal) {
                    Some(b) => Pred::Bool(b),
                    None => {
                        return Err(format!(
                            "`config.{name}` is `{value}`, which is not compared so with \
                             `{literal}`: a `bool` is used as it is or compared with `==` \
                             or `!=`, a number compared with a number, and text with text by \
                             `==` or `!=`"
                        ));
                    }
                }
            }
            Pred::Not(p) => Pred::Not(Box::new(p.configured(values)?)),
            Pred::And(a, b) => Pred::And(
                Box::new(a.configured(values)?),
                Box::new(b.configured(values)?),
            ),
            Pred::Or(a, b) => Pred::Or(
                Box::new(a.configured(values)?),
                Box::new(b.configured(values)?),
            ),
            Pred::Bool(_) | Pred::Is(..) | Pred::Debug => self.clone(),
        })
    }

    /// The predicate `e` is.
    ///
    /// # Errors
    ///
    /// The range of the part that is not one, and why.
    pub fn from_expr(e: &ast::Expr) -> Result<Pred, (TextRange, String)> {
        let node = e.syntax();
        let subs = e.sub_exprs();
        let op = node
            .child_tokens()
            .find(|t| !t.kind().is_trivia())
            .map(|t| t.kind());
        let bad = || Err((node.text_range(), FORMS.to_string()));
        match e {
            ast::Expr::Paren(_) => match subs.first() {
                Some(s) => Pred::from_expr(s),
                None => bad(),
            },
            // `target.debug`, a `bool` of its own.
            ast::Expr::Field(_) if field(e) == Some("debug") => Ok(Pred::Debug),
            // `config.TRACING`, a `bool` of the configuration.
            ast::Expr::Field(_) if config(e).is_some() => Ok(Pred::Config(
                config(e).unwrap_or_default(),
                Cmp::Eq,
                ConfigValue::Bool(true),
            )),
            ast::Expr::Literal(_) => match node.tokens().first().map(|t| t.kind()) {
                Some(K::TRUE_KW) => Ok(Pred::Bool(true)),
                Some(K::FALSE_KW) => Ok(Pred::Bool(false)),
                _ => bad(),
            },
            ast::Expr::Prefix(_) if op == Some(K::BANG) => match subs.first() {
                Some(s) => Ok(Pred::Not(Box::new(Pred::from_expr(s)?))),
                None => bad(),
            },
            ast::Expr::Bin(_) if matches!(op, Some(K::AMP_AMP | K::PIPE_PIPE)) => {
                let (Some(a), Some(b)) = (subs.first(), subs.get(1)) else {
                    return bad();
                };
                let (a, b) = (Box::new(Pred::from_expr(a)?), Box::new(Pred::from_expr(b)?));
                Ok(if op == Some(K::AMP_AMP) {
                    Pred::And(a, b)
                } else {
                    Pred::Or(a, b)
                })
            }
            // `config.PRECISION >= 64`, on either side.
            ast::Expr::Bin(_) | ast::Expr::CompareChain(_)
                if subs.len() == 2
                    && op.and_then(Cmp::of).is_some()
                    && (config(&subs[0]).is_some() || config(&subs[1]).is_some()) =>
            {
                let cmp = op.and_then(Cmp::of).unwrap_or(Cmp::Eq);
                let (name, cmp, other) = match (config(&subs[0]), config(&subs[1])) {
                    (Some(n), None) => (n, cmp, &subs[1]),
                    (None, Some(n)) => (n, cmp.flipped(), &subs[0]),
                    _ => return bad(),
                };
                match literal(other) {
                    Some(v) => Ok(Pred::Config(name, cmp, v)),
                    None => Err((
                        other.syntax().text_range(),
                        format!(
                            "`config.{name}` is compared with a literal: `true`, `false`, a whole \
                             number or a string"
                        ),
                    )),
                }
            }
            ast::Expr::Bin(_) | ast::Expr::CompareChain(_)
                if matches!(op, Some(K::EQ_EQ | K::BANG_EQ)) && subs.len() == 2 =>
            {
                let eq = op == Some(K::EQ_EQ);
                // Either side may be the field.
                match (field(&subs[0]), field(&subs[1])) {
                    (Some(f), None) => Ok(Pred::Is(value(f, &subs[1])?, eq)),
                    (None, Some(f)) => Ok(Pred::Is(value(f, &subs[0])?, eq)),
                    _ => bad(),
                }
            }
            _ => bad(),
        }
    }

    /// The predicate written `text` (a manifest's `when."…"`).
    ///
    /// # Errors
    ///
    /// Why it is not one.
    pub fn parse(text: &str) -> Result<Pred, String> {
        let source = format!("fn when() {{ {text} }}");
        let parsed = crate::parse(&source);
        if let Some(e) = parsed.errors().first() {
            return Err(format!("`{text}` does not parse: {}", e.message));
        }
        // The block's expression: the first expression that is not the block itself.
        let e = parsed
            .syntax()
            .descendants()
            .into_iter()
            .filter(|n| n.kind() != K::BLOCK)
            .find_map(ast::Expr::cast)
            .ok_or_else(|| format!("`{text}` is not a predicate"))?;
        Pred::from_expr(&e).map_err(|(_, why)| why)
    }
}

/// Which field of `target` `e` names: `"os"` or `"arch"`.
fn field(e: &ast::Expr) -> Option<&'static str> {
    let ast::Expr::Field(n) = e else {
        return None;
    };
    let receiver = e.sub_exprs().into_iter().next()?;
    if !matches!(receiver, ast::Expr::Path(_)) || receiver.syntax().text().trim() != "target" {
        return None;
    }
    match ast::member_name(n)?.text() {
        "os" => Some("os"),
        "arch" => Some("arch"),
        "debug" => Some("debug"),
        _ => None,
    }
}

/// The value of the configuration `e` names: `TRACING` for `config.TRACING`.
pub fn config(e: &ast::Expr) -> Option<String> {
    let ast::Expr::Field(n) = e else {
        return None;
    };
    let receiver = e.sub_exprs().into_iter().next()?;
    if !matches!(receiver, ast::Expr::Path(_)) || receiver.syntax().text().trim() != "config" {
        return None;
    }
    Some(ast::member_name(n)?.text().to_string())
}

/// The literal `e` is: `true`, `false`, a string, or a whole number, with a `-` if written.
fn literal(e: &ast::Expr) -> Option<ConfigValue> {
    if let ast::Expr::Literal(n) = e
        && let Some(t) = n.token(K::STRING).or_else(|| n.token(K::RAW_STRING))
    {
        let text = crate::literal::string_value(t.text()).ok()?;
        return Some(ConfigValue::Str(text));
    }
    let text: String = e
        .syntax()
        .text()
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '_')
        .collect();
    match text.as_str() {
        "true" => Some(ConfigValue::Bool(true)),
        "false" => Some(ConfigValue::Bool(false)),
        n => n.parse().ok().map(ConfigValue::Int),
    }
}

/// The value `e` names for field `f`: `Os::Linux` and so on.
fn value(f: &str, e: &ast::Expr) -> Result<Field, (TextRange, String)> {
    let text: String = e
        .syntax()
        .text()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let found = match (f, text.as_str()) {
        ("os", "Os::Linux") => Some(Field::Os(Os::Linux)),
        ("os", "Os::Windows") => Some(Field::Os(Os::Windows)),
        ("os", "Os::Macos") => Some(Field::Os(Os::Macos)),
        ("os", "Os::Browser") => Some(Field::Os(Os::Browser)),
        ("arch", "Arch::X86_64") => Some(Field::Arch(Arch::X86_64)),
        ("arch", "Arch::Aarch64") => Some(Field::Arch(Arch::Aarch64)),
        ("arch", "Arch::Wasm32") => Some(Field::Arch(Arch::Wasm32)),
        _ => None,
    };
    found.ok_or_else(|| {
        (
            e.syntax().text_range(),
            format!("`target.{f}` is not compared with `{text}`: {FORMS}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predicates_read_and_decide() {
        let linux = Target {
            os: Os::Linux,
            arch: Arch::X86_64,
            debug: true,
        };
        let p = Pred::parse("target.arch == Arch::Wasm32 || !(target.os != Os::Linux)")
            .expect("a predicate");
        assert!(p.eval(&linux));
        assert!(p.eval(&Target::WASM));
        let p = Pred::parse("target.os == Os::Windows && true").expect("a predicate");
        assert!(!p.eval(&linux));
        assert!(
            Pred::parse("Os::Macos == target.os")
                .expect("either side")
                .eval(&Target {
                    os: Os::Macos,
                    arch: Arch::Aarch64,
                    debug: true,
                })
        );
        let debug = Pred::parse("target.debug && !(target.os == Os::Windows)").expect("debug");
        assert!(debug.eval(&linux));
        assert!(!debug.eval(&linux.release()));
        assert!(Pred::parse("target.debug == true").is_err());
        assert!(Pred::parse("target.os == Os::Plan9").is_err());
        assert!(Pred::parse("target.cpu == Arch::X86_64").is_err());
        assert!(Pred::parse("1 + 2").is_err());
    }

    #[test]
    fn a_configuration_is_put_in() {
        let values = vec![
            ("TRACING".to_string(), ConfigValue::Bool(true)),
            ("PRECISION".to_string(), ConfigValue::Int(64)),
            (
                "STORE".to_string(),
                ConfigValue::Str("disk a_b".to_string()),
            ),
        ];
        let holds = |text: &str| {
            let p = Pred::parse(text).expect("a predicate");
            assert!(p.has_config(), "{text}");
            let p = p.configured(&values).expect("its values");
            assert!(!p.has_config());
            p.eval(&Target::WASM)
        };
        assert!(holds("config.TRACING"));
        assert!(!holds("!config.TRACING"));
        assert!(holds("config.TRACING == true && config.PRECISION == 64"));
        assert!(holds("32 < config.PRECISION"));
        assert!(!holds("config.PRECISION <= 32 || config.PRECISION != 64"));
        assert!(holds(
            "config.PRECISION >= 64 && target.arch == Arch::Wasm32"
        ));
        assert!(holds(
            "config.STORE == \"disk a_b\" && \"memory\" != config.STORE"
        ));
        let wrong = |text: &str| Pred::parse(text).expect("read").configured(&values);
        assert!(wrong("config.OTHER").is_err());
        assert!(wrong("config.PRECISION").is_err());
        assert!(wrong("config.TRACING < true").is_err());
        assert!(wrong("config.TRACING == 1").is_err());
        assert!(wrong("config.STORE < \"e\"").is_err());
        assert!(wrong("config.STORE").is_err());
        assert!(Pred::parse("config.PRECISION == config.PRECISION").is_err());
        assert!(Pred::parse("config.PRECISION == x").is_err());
    }
}
