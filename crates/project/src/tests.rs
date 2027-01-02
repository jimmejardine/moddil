use std::fs;
use std::path::PathBuf;

use moddil_test_support::{fresh_dir, write};

use super::*;

/// A fresh directory holding `files` (path and text).
fn tree(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = fresh_dir(
        std::env::temp_dir().join(format!("moddil-project-{name}-{}", std::process::id())),
    );
    for (p, text) in files {
        write(dir.join(p), text);
    }
    dir
}

#[test]
fn the_file_tree_is_the_module_tree() {
    let dir = tree(
        "tree",
        &[
            (
                "moddil.toml",
                "[mod]\nname = \"a\"\n\n[[exe]]\nmain = \"src/main.moddil\"\n\n[dependencies]\nb = { path = \"b\" }\n",
            ),
            ("src/lib.moddil", ""),
            ("src/main.moddil", ""),
            ("src/book/levels.moddil", ""),
            ("b/moddil.toml", "[mod]\nname = \"b\"\n"),
            ("b/src/lib.moddil", ""),
        ],
    );
    let p = load(&dir).expect("a project");
    let modules: Vec<(u32, Vec<String>, bool)> = p
        .files
        .iter()
        .map(|f| (f.mod_, f.module.clone(), f.exe))
        .collect();
    assert_eq!(
        modules,
        vec![
            (0, vec!["book".to_string(), "levels".to_string()], false),
            (0, Vec::new(), false),
            (0, vec!["main".to_string()], true),
            (1, Vec::new(), false),
        ]
    );
    assert_eq!(p.mods[0].name, "a");
    assert_eq!(p.mods[0].deps, vec![("b".to_string(), 1)]);
    assert_eq!(p.files[0].display, "src/book/levels.moddil");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cycles_and_bad_manifests_are_problems() {
    let dir = tree(
        "cycle",
        &[
            (
                "moddil.toml",
                "[mod]\nname = \"a\"\n[dependencies]\nb = { path = \"b\" }\n",
            ),
            (
                "b/moddil.toml",
                "[mod]\nname = \"b\"\n[dependencies]\na = { path = \"..\" }\n",
            ),
        ],
    );
    let problems = load(&dir).expect_err("a cycle");
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].code, "E0705");
    assert_eq!(problems[0].display, "b/moddil.toml");
    let _ = fs::remove_dir_all(&dir);

    let dir = tree(
        "bad",
        &[("moddil.toml", "[mod]\nname = \"a\"\nedition = \"2030\"\n")],
    );
    let problems = load(&dir).expect_err("an edition");
    assert_eq!(problems[0].code, "E0704");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_mod_may_give_its_version() {
    let dir = tree(
        "version",
        &[
            ("moddil.toml", "[mod]\nname = \"a\"\nversion = \"1.4.0\"\n"),
            ("src/lib.moddil", ""),
        ],
    );
    let p = load(&dir).expect("a project");
    assert_eq!(p.mods[0].version.as_deref(), Some("1.4.0"));
    let _ = fs::remove_dir_all(&dir);
    let bad = tree(
        "bad-version",
        &[
            ("moddil.toml", "[mod]\nname = \"a\"\nversion = \"1.4\"\n"),
            ("src/lib.moddil", ""),
        ],
    );
    let problems = load(&bad).expect_err("a two-part version");
    assert!(problems.iter().any(|p| p.message.contains("three numbers")));
    let _ = fs::remove_dir_all(&bad);
}

#[test]
fn an_executable_may_give_its_cores() {
    let exe = |name: &str, cores: &str| {
        tree(
            name,
            &[
                (
                    "moddil.toml",
                    &format!(
                        "[mod]\nname = \"a\"\n\n[[exe]]\nmain = \"src/main.moddil\"\ncores = {cores}\n"
                    ),
                ),
                ("src/main.moddil", "fn main() {}\n"),
            ],
        )
    };
    let dir = exe("cores", "6");
    let p = load(&dir).expect("a project");
    assert_eq!(p.mods[0].cores, Some(6));
    let _ = fs::remove_dir_all(&dir);
    for (i, bad) in ["0", "\"6\"", "-2"].iter().enumerate() {
        let dir = exe(&format!("bad-cores-{i}"), bad);
        let problems = load(&dir).expect_err(bad);
        assert!(
            problems
                .iter()
                .any(|p| p.code == "E0704" && p.message.contains("1 or more")),
            "{bad}: {problems:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A manifest with `[[c]]` parts (`ffi.c.1`), its other files, and what `load` makes of it.
fn c_manifest(
    name: &str,
    parts: &str,
    files: &[(&str, &str)],
) -> (PathBuf, Result<Project, Vec<Problem>>) {
    let mut all = vec![(
        "moddil.toml",
        format!(
            "[mod]\nname = \"m\"\nedition = \"2027\"\ncapabilities = [\"ffi\", \"unsafe\"]\n\n{parts}"
        ),
    )];
    all.extend(files.iter().map(|(p, t)| (*p, (*t).to_string())));
    let all: Vec<(&str, &str)> = all.iter().map(|(p, t)| (*p, t.as_str())).collect();
    let dir = tree(name, &all);
    let loaded = load(&dir);
    (dir, loaded)
}

#[test]
fn c_parts_each_have_an_origin_and_a_way_to_build() {
    let (dir, loaded) = c_manifest(
        "c-parts",
        "[[c]]\nname = \"lib\"\nurl = \"https://example.com/lib.tar.gz\"\n\
         sha256 = \"9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23\"\n\
         strip = \"lib-1.0\"\nbuild = \"cmake\"\noptions = [\"X=1\"]\nlink = [\"lib\"]\n\n\
         [[c]]\nname = \"vendored\"\npath = \"third_party/v\"\nsources = [\"*.c\"]\n\n\
         [[c]]\nname = \"shim\"\nsources = [\"c/shim.c\"]\ninclude = [\"{lib}/include\", \"{vendored}\"]\n\
         defines = [\"N=2\"]\nlibs = [\"m\"]\n",
        &[
            ("third_party/v/a.c", "int a;\n"),
            ("third_party/v/b.c", "int b;\n"),
            ("c/shim.c", "int s;\n"),
            ("src/lib.moddil", ""),
        ],
    );
    let project = loaded.expect("loads");
    let c = &project.mods[0].c;
    assert_eq!(c.len(), 3);
    // Fetched: nothing is downloaded until it is built; its root is where the cache keeps it.
    assert_eq!(
        c[0].pin(),
        Some("9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23")
    );
    let lib_root = c[0].origin.root();
    assert!(lib_root.ends_with("lib-1.0"));
    assert!(
        matches!(&c[0].build, Build::CMake { dir, options, .. } if *dir == lib_root && options == &["X=1"])
    );
    // Vendored: its sources found in its directory.
    assert!(matches!(&c[1].origin, Origin::Dir(d) if d.ends_with("third_party/v")));
    let fetched = c[1].fetched().expect("its files are there");
    assert!(matches!(&fetched.build, Build::Sources { sources, .. } if sources.len() == 2));
    // The mod's own, naming the others' roots.
    let Build::Sources {
        include, defines, ..
    } = &c[2].build
    else {
        panic!("a sources part");
    };
    assert_eq!(include[0], lib_root.join("include"));
    assert!(include[1].ends_with("third_party/v"));
    assert_eq!(defines, &["N=2"]);
    assert_eq!(c[2].libs, ["m"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn c_parts_that_are_wrong_are_problems() {
    let cases = [
        (
            "dup",
            "[[c]]\nname = \"a\"\nsources = [\"a.c\"]\n\n[[c]]\nname = \"a\"\nsources = [\"a.c\"]\n",
            "two `[[c]]` parts are named `a`",
        ),
        (
            "unknown",
            "[[c]]\nname = \"a\"\nsources = [\"a.c\"]\ninclude = [\"{b}/include\"]\n",
            "there is no earlier part `b`",
        ),
        (
            "two-ways",
            "[[c]]\nname = \"a\"\nsources = [\"a.c\"]\nbuild = \"cmake\"\n",
            "is made one way",
        ),
        ("no-name", "[[c]]\nsources = [\"a.c\"]\n", "has a `name`"),
        (
            "missing",
            "[[c]]\nname = \"a\"\nsources = [\"nope.c\"]\n",
            "there is no file",
        ),
        ("old", "[c]\nsources = [\"a.c\"]\n", "each a `[[c]]` table"),
        (
            "bad-when",
            "[[when.\"target.os == Os::Plan9\".c]]\nname = \"a\"\nsources = [\"a.c\"]\n",
            "is not compared with",
        ),
        (
            "when-what",
            "[when.\"target.os == Os::Linux\".lib]\nroot = \"src/lib.moddil\"\n",
            "qualifies `dependencies` and `[[c]]` parts",
        ),
        (
            "no-sha",
            "[[c]]\nname = \"a\"\nurl = \"https://example.com/a.tar.gz\"\nsources = [\"a.c\"]\n",
            "without its `sha256`",
        ),
    ];
    for (name, parts, want) in cases {
        let (dir, loaded) = c_manifest(
            &format!("c-bad-{name}"),
            parts,
            &[("a.c", "int a;\n"), ("src/lib.moddil", "")],
        );
        let problems = loaded.expect_err(name);
        assert!(
            problems
                .iter()
                .any(|p| p.code == "E0704" && p.message.contains(want)),
            "{name}: {problems:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_c_part_may_be_for_some_targets() {
    let (dir, loaded) = c_manifest(
        "c-when",
        "[[when.\"target.os == Os::Windows\".c]]\nname = \"win\"\nsources = [\"a.c\"]\n\n\
         [[c]]\nname = \"all\"\nsources = [\"a.c\"]\n",
        &[("a.c", "int a;\n"), ("src/lib.moddil", "")],
    );
    let project = loaded.expect("loads");
    let c = &project.mods[0].c;
    assert_eq!(c.len(), 2);
    let win = c[0].when.as_ref().expect("a predicate");
    let windows = moddil_syntax::target::Target {
        os: moddil_syntax::target::Os::Windows,
        arch: moddil_syntax::target::Arch::X86_64,
        debug: true,
    };
    assert!(win.eval(&windows));
    assert!(!win.eval(&moddil_syntax::target::Target::WASM));
    assert!(c[1].when.is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn c_code_needs_the_ffi_capability() {
    let dir = tree(
        "c-without-ffi",
        &[(
            "moddil.toml",
            "[mod]\nname = \"m\"\nedition = \"2027\"\ncapabilities = [\"unsafe\"]\n\n\
             [[c]]\nname = \"shim\"\nsources = [\"c/shim.c\"]\n",
        )],
    );
    let problems = load(&dir).expect_err("a problem");
    assert!(
        problems
            .iter()
            .any(|p| p.code == "E0232" && p.message.contains("`ffi`")),
        "{problems:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// A tree's hash is the same with `\r\n` line ends as with `\n`, so a checkout on any system
/// locks the same (`mod.caps.2`), and changes when a file does.
#[test]
fn a_tree_hash_ignores_line_ends() {
    let unix = tree(
        "hash-lf",
        &[
            ("moddil.toml", "[mod]\nname = \"m\"\n"),
            ("src/lib.moddil", "fn f() {}\n"),
        ],
    );
    let dos = tree(
        "hash-crlf",
        &[
            ("moddil.toml", "[mod]\r\nname = \"m\"\r\n"),
            ("src/lib.moddil", "fn f() {}\r\n"),
        ],
    );
    let a = audit::tree_hash(&unix);
    assert_eq!(a, audit::tree_hash(&dos));
    fs::write(unix.join("src/lib.moddil"), "fn g() {}\n").expect("written");
    assert_ne!(a, audit::tree_hash(&unix));
    let _ = fs::remove_dir_all(&unix);
    let _ = fs::remove_dir_all(&dos);
}

/// A topology gives a component's calls a default deadline and retries (`dist.retry.2`), as
/// `--moddil-policy` entries; an address is needed only to run components in processes.
#[test]
fn a_topology_gives_components_deadlines_and_retries() {
    let dir = tree(
        "topology-policy",
        &[(
            "topology.toml",
            "[topology.dev]\nmode = \"single-process\"\napi = { deadline = \"500ms\", retries = \"3\" }\n\
             web = { deadline = \"2s\" }\n\n[topology.local]\nmode = \"processes\"\n\
             api = { retries = \"1\" }\n\n[topology.bad]\nmode = \"sim\"\napi = { deadline = \"soon\" }\n",
        )],
    );
    let dev = topology(&dir, "dev").expect("a topology");
    assert_eq!(dev.policies, ["api=500:3", "web=2000:0"]);
    assert!(dev.components.is_empty());
    let local = topology(&dir, "local").expect_err("an address is needed");
    assert!(local.contains("no `address`"), "{local}");
    let bad = topology(&dir, "bad").expect_err("a time");
    assert!(bad.contains("is a time"), "{bad}");
    let _ = fs::remove_dir_all(&dir);
}

/// `alloc = "checked"` under `[mod]` is the mod's (`alloc.checked.1`); any other value is
/// refused.
#[test]
fn a_manifest_says_its_allocation_is_checked() {
    let dir = tree(
        "alloc-checked",
        &[
            (
                "moddil.toml",
                "[mod]\nname = \"a\"\nalloc = \"checked\"\n[dependencies]\nb = { path = \"b\" }\n",
            ),
            ("src/lib.moddil", ""),
            ("b/moddil.toml", "[mod]\nname = \"b\"\n"),
            ("b/src/lib.moddil", ""),
        ],
    );
    let project = load(&dir).expect("loads");
    let checked: Vec<(&str, bool)> = (project.mods.iter())
        .map(|m| (m.name.as_str(), m.alloc_checked))
        .collect();
    assert_eq!(checked, [("a", true), ("b", false)]);
    let _ = fs::remove_dir_all(&dir);

    let dir = tree(
        "alloc-bad",
        &[("moddil.toml", "[mod]\nname = \"a\"\nalloc = \"never\"\n")],
    );
    let problems = load(&dir).expect_err("a value it has not");
    assert!(
        problems
            .iter()
            .any(|p| p.code == "E0704" && p.message.contains("\"checked\"")),
        "{problems:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// `contracts = "tested"` is read, needs `prop`, and has no other value (`test.property.8`).
#[test]
fn a_manifest_has_its_contracts_tested() {
    let read = |name: &str, contracts: &str, deps: &str| {
        let text = format!("[mod]\nname = \"a\"\ncontracts = \"{contracts}\"\n{deps}");
        let dir = tree(
            name,
            &[
                ("moddil.toml", &text),
                ("src/lib.moddil", ""),
                ("p/moddil.toml", "[mod]\nname = \"p\"\n"),
                ("p/src/lib.moddil", ""),
            ],
        );
        let got = load(&dir).map(|p| {
            let tested = p.mods.iter().map(|m| m.contracts_tested);
            tested.collect::<Vec<bool>>()
        });
        let _ = fs::remove_dir_all(&dir);
        got.map_err(|ps| ps.into_iter().map(|p| p.message).collect::<String>())
    };
    let prop = "[dependencies]\nprop = { path = \"p\" }\n";
    assert_eq!(read("contracts", "tested", prop), Ok(vec![true, false]));
    let without = read("contracts-alone", "tested", "").expect_err("no `prop`");
    assert!(without.contains("needs the mod `prop`"), "{without}");
    let bad = read("contracts-bad", "proven", prop).expect_err("a value it has not");
    assert!(bad.contains("`contracts` is \"tested\""), "{bad}");
}

#[test]
fn a_manifest_declares_a_configuration() {
    let app = "[mod]\nname = \"app\"\n\n[config]\nTRACING = false\nLEVEL = 1\n\n\
               [configurations.traced]\nTRACING = true\n\n\
               [dependencies]\nphys = { path = \"phys\", configuration = \"double\" }\n";
    let phys = "[mod]\nname = \"phys\"\n\n[config]\nPRECISION = 32\n\n\
                [configurations.double]\nPRECISION = 64\n";
    let dir = tree(
        "config",
        &[
            ("moddil.toml", app),
            ("src/lib.moddil", ""),
            ("phys/moddil.toml", phys),
            ("phys/src/lib.moddil", ""),
        ],
    );
    let mut p = load(&dir).expect("a project");
    let bool_ = |n: &str, b| (n.to_string(), ConfigValue::Bool(b));
    let int = |n: &str, i| (n.to_string(), ConfigValue::Int(i));
    assert_eq!(
        p.mods[0].config.values(),
        vec![bool_("TRACING", false), int("LEVEL", 1)]
    );
    // The mod being built chose its dependency's.
    assert_eq!(p.mods[1].config.values(), vec![int("PRECISION", 64)]);
    p.configure("traced").expect("declared");
    assert_eq!(
        p.mods[0].config.values(),
        vec![bool_("TRACING", true), int("LEVEL", 1)]
    );
    let why = p.configure("fast").expect_err("not declared");
    assert!(why.contains("`traced`"), "{why}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_configuration_that_is_wrong_is_a_problem() {
    let problems = |name: &str, app: &str, lib: &str| {
        let dir = tree(
            name,
            &[
                ("moddil.toml", app),
                ("src/lib.moddil", ""),
                ("lib/moddil.toml", lib),
                ("lib/src/lib.moddil", ""),
                (
                    "lib/phys/moddil.toml",
                    "[mod]\nname = \"phys\"\n\n[config]\nP = 1\n\n[configurations.double]\nP = 2\n",
                ),
                ("lib/phys/src/lib.moddil", ""),
            ],
        );
        let found: Vec<String> = load(&dir)
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.message)
            .collect();
        let _ = fs::remove_dir_all(&dir);
        found
    };
    let lib = "[mod]\nname = \"lib\"\n\n[dependencies]\nphys = { path = \"phys\" }\n";
    let app = |rest: &str| {
        format!("[mod]\nname = \"app\"\n\n{rest}\n[dependencies]\nlib = {{ path = \"lib\" }}\n")
    };
    assert!(problems("config-ok", &app("[config]\nA = 1\n"), lib).is_empty());
    let one = |name: &str, app: &str, lib: &str, part: &str| {
        let found = problems(name, app, lib);
        assert!(found.len() == 1 && found[0].contains(part), "{found:?}");
    };
    one(
        "config-kind",
        &app("[config]\nA = [\"text\"]\n"),
        lib,
        "whole",
    );
    one(
        "config-text",
        &app("[config]\nA = \"text\"\n\n[configurations.x]\nA = 2\n"),
        lib,
        "a string",
    );
    one(
        "config-undeclared",
        &app("[config]\nA = 1\n\n[configurations.x]\nB = 2\n"),
        lib,
        "declares no `B`",
    );
    one(
        "config-other-kind",
        &app("[config]\nA = 1\n\n[configurations.x]\nA = true\n"),
        lib,
        "a whole number",
    );
    // A mod others depend on does not choose a configuration.
    let choosing = "[mod]\nname = \"lib\"\n\n[dependencies]\nphys = { path = \"phys\", configuration = \"double\" }\n";
    one(
        "config-library",
        &app(""),
        choosing,
        "only the mod being built",
    );
    // One the dependency does not declare.
    let dir_app = "[mod]\nname = \"app\"\n\n[dependencies]\nlib = { path = \"lib/phys\", configuration = \"triple\" }\n";
    one("config-unknown", dir_app, lib, "no configuration `triple`");
    one(
        "config-when",
        &app("[when.\"config.A\".dependencies]\n"),
        lib,
        "not by the configuration",
    );
}
