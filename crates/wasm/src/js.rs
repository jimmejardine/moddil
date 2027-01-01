//! The JavaScript host: its modules (`src/js/`), by subject, and the one file they are joined
//! into, which a program's package has in its glue and the test host (`host.cjs`) imports.

use std::sync::LazyLock;

macro_rules! modules {
    ($($name:literal)*) => {
        [$(($name, include_str!(concat!("js/", $name)))),*]
    };
}

/// The modules, each after those it imports.
const MODULES: [(&str, &str); 11] = modules![
    "engine.mjs"
    "tasks.mjs"
    "stdio.mjs"
    "os.mjs"
    "fs-codes.mjs"
    "opfs.mjs"
    "fs.mjs"
    "screen.mjs"
    "gpu.mjs"
    "crypto.mjs"
    "core.mjs"
];

/// The modules as one: without their imports of each other, in one scope, so that no two may
/// have a name at their top in common, and exporting only what runs a program.
pub(crate) fn core() -> &'static str {
    static CORE: LazyLock<String> = LazyLock::new(|| {
        let mut out = String::new();
        for (name, text) in MODULES {
            out.push_str(&format!("// ---- {name}\n\n"));
            for line in text.lines().filter(|l| !l.starts_with("import ")) {
                out.push_str(line.strip_prefix("export ").unwrap_or(line));
                out.push('\n');
            }
            out.push('\n');
        }
        out.push_str("export { instantiate, jspi };\n");
        out
    });
    &CORE
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::MODULES;

    /// What a line at a module's top declares, and whether it is exported.
    fn declared(line: &str) -> Option<(&str, bool)> {
        let (line, exported) = match line.strip_prefix("export ") {
            Some(rest) => (rest, true),
            None => (line, false),
        };
        let line = line.strip_prefix("async ").unwrap_or(line);
        let name = ["function ", "function* ", "const ", "let ", "class "]
            .iter()
            .find_map(|k| line.strip_prefix(k))?;
        let end = name.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
        Some((&name[..end], exported))
    }

    /// The modules can be joined: each name at a module's top is that module's alone, and each
    /// import is on one line, of names an earlier module exports.
    #[test]
    fn the_modules_join() {
        let mut names: HashMap<&str, (&str, bool)> = HashMap::new();
        for (module, text) in MODULES {
            for line in text.lines() {
                if let Some(import) = line.strip_prefix("import ") {
                    let (of, from) = import.split_once(" from './").expect(line);
                    let from = from.strip_suffix("';").expect(line);
                    let of = of.trim_start_matches('{').trim_end_matches('}');
                    for name in of.split(',').map(str::trim) {
                        assert_eq!(names.get(name), Some(&(from, true)), "{module}: `{name}`");
                    }
                } else if let Some((name, exported)) = declared(line) {
                    let before = names.insert(name, (module, exported));
                    assert_eq!(before, None, "{module}: `{name}` is another module's too");
                }
            }
        }
    }
}
