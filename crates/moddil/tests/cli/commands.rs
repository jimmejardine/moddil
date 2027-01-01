//! The other commands: `check --configuration`, `doc`, `explain`, `contracts`, `audit`, `events`.

use super::*;

#[test]
fn a_command_names_the_configuration_it_is_for() {
    // The conformance suite's project, whose tests state its defaults (`comptime.config.1`).
    let project = repo().join("conformance/2027/comptime/config");
    for runner in [&[][..], &["--interp"][..], &["--wasm"][..]] {
        let args = [&["test"][..], runner].concat();
        assert!(ran(&args, &project).ok(), "{runner:?}");
        // Under another configuration, the first test finds other values.
        let args = [&["test", "--configuration", "traced"][..], runner].concat();
        let out = ran(&args, &project);
        let said = format!("{}{}", out.stdout, out.stderr);
        assert!(!out.ok(), "{runner:?}: {said}");
        assert!(said.contains("found (true, 3)"), "{runner:?}: {said}");
        // The dependency's configuration is not the command's to change.
        assert!(
            said.contains("its dependency's configuration\" ... ok"),
            "{runner:?}: {said}"
        );
    }
    let out = ran(&["check", "--configuration", "fast"], &project);
    assert!(!out.ok());
    let stderr = &out.stderr;
    assert!(
        stderr.contains("there is no configuration `fast`") && stderr.contains("`traced`"),
        "{stderr}"
    );
}

#[test]
fn a_diagnostic_only_some_settings_have_names_them() {
    // Types `if const` chooses, wrong in one configuration or for one target
    // (`comptime.config.check.1`).
    let project = repo().join("conformance/2027/comptime/config-types-errors");
    let out = ran(&["check"], &project);
    assert!(!out.ok());
    let stderr = &out.stderr;
    for said in [
        "expected `f64`, found `bool` (in the default configuration)",
        "found `f64` (in configuration `double`)",
        "expected `u64`, found `bool` (for `Os::Browser` on `Arch::Wasm32`)",
        // Every setting has it: none is named.
        "its manifest's `[config]` declares its values\n",
    ] {
        assert!(stderr.contains(said), "{said}: {stderr}");
    }
}

#[test]
fn doc_writes_a_page_for_each_module() {
    let path = file(
        "documented.moddil",
        "//! A documented file.

/// Doubles `x`.
pub fn twice(x: int) -> int {
    x * 2
}

fn hidden() {}
",
    );
    let out = fresh("cli-doc");
    let run = moddil().args(["doc", "-o"]).arg(&out).arg(&path).ran();
    assert!(run.ok(), "{run:?}");
    let page = std::fs::read_to_string(out.join("main").join("index.md")).expect("a page");
    assert!(page.contains("pub fn twice(x: int) -> int"), "{page}");
    assert!(page.contains("Doubles `x`."), "{page}");
    assert!(page.contains("A documented file."), "{page}");
    assert!(!page.contains("hidden"), "{page}");
}

/// `moddil explain` prints what the compiler writes for an item: a wrapped function's hidden
/// items and its body as the wrapper call it is, and a derive's impl, each under where it comes
/// from (`toolchain.md`).
#[test]
fn explain_prints_an_items_expansion() {
    let text = "fn plain<A, R>(f: &FnInfo, args: A, inner: impl FnOnce(A) -> R) -> R { inner(args) }\n\
                #[around(plain)]\n\
                fn add(a: int, b: int) -> int { a + b }\n\
                #[derive(Clone)]\n\
                struct P { x: int }\n";
    let path = file("explain.moddil", text);
    let out = ran(&["explain"], &path);
    let stdout = &out.stdout;
    assert_eq!(out.code, Some(0), "{stdout}");
    // With the line its attribute is on, counted from 1.
    assert!(
        stdout.contains("// add: #[around(plain)] (") && stdout.contains("explain.moddil:2)"),
        "{stdout}"
    );
    assert!(stdout.contains("struct __Args_add<P0, P1> {"), "{stdout}");
    assert!(
        stdout.contains("plain(&__INFO_add, add::Args { a, b }, |add::Args { a, b }| { a + b })"),
        "{stdout}"
    );
    assert!(
        stdout.contains("impl __prelude::Clone for P {}"),
        "{stdout}"
    );
    assert!(
        stdout.contains("the template of `derive_clone`"),
        "{stdout}"
    );
    let only = moddil().arg("explain").arg(&path).arg("P").ran();
    let only = &only.stdout;
    assert!(only.contains("impl __prelude::Clone for P"), "{only}");
    assert!(!only.contains("__Args_add"), "{only}");
}

/// `moddil contracts` records each component's contract; a change that breaks it is E0709 on
/// `check`, until `moddil contracts` records it again (`dist.contract.1`).
#[test]
fn contracts_are_recorded_and_checked() {
    let dir = fresh("cli-contracts");
    let mods = mods();
    write(
        dir.join("moddil.toml"),
        &format!(
            "[mod]\nname = \"shop\"\nedition = \"2027\"\n\n[dependencies]\n\
             remote = {{ path = \"{mods}/remote\" }}\nserde = {{ path = \"{mods}/serde\" }}\n"
        ),
    );
    write(dir.join("src/lib.moddil"), "");
    let api = |body: &str| {
        write(
            dir.join("src/api.moddil"),
            &format!("#![component(server)]\n\n{body}\n"),
        );
    };
    api("pub fn price(id: int) -> int { id * 100 }");
    let out = ran(&["contracts"], &dir);
    assert!(out.ok(), "{}", out.stderr);
    let recorded = std::fs::read_to_string(dir.join("contracts/api.json")).expect("recorded");
    assert!(recorded.contains("\"price\""), "{recorded}");
    // Recorded again unchanged: nothing written.
    let out = ran(&["contracts"], &dir);
    assert!(out.stdout.is_empty(), "{}", out.stdout);
    // An added operation keeps the contract; a changed result breaks it.
    api("pub fn price(id: int) -> int { id * 100 }\npub fn stock(id: int) -> int { id }");
    assert!(ran(&["check"], &dir).ok());
    api("pub fn price(id: int) -> bool { id > 0 }");
    let out = ran(&["check"], &dir);
    let stderr = &out.stderr;
    assert_eq!(out.code, Some(1), "{stderr}");
    assert!(stderr.contains("E0709"), "{stderr}");
    assert!(
        stderr.contains("`price` gives `bool`, not `int`"),
        "{stderr}"
    );
    let out = ran(&["contracts"], &dir);
    assert!(out.ok(), "{}", out.stderr);
    assert!(ran(&["check"], &dir).ok());
}

/// What `serde`'s derives refuse (`comptime.derive.reads.1`): a `#[serde(…)]` with a key it does
/// not have, a value that is not of the key's type or a path that names no function, each where
/// it is written, and an attribute that cannot apply to what it is on, by the template.
#[test]
fn serde_refuses_attributes_it_cannot_apply() {
    let dir = fresh("cli-serde-refusals");
    let mods = mods();
    write(
        dir.join("moddil.toml"),
        &format!(
            "[mod]\nname = \"refusals\"\nedition = \"2027\"\n\n[dependencies]\n\
             serde = {{ path = \"{mods}/serde\" }}\n"
        ),
    );
    write(
        dir.join("src/lib.moddil"),
        include_str!("../serde-refusals/lib.moddil"),
    );
    let out = moddil().arg("check").arg(&dir).ran();
    let stderr = &out.stderr;
    assert!(!out.ok(), "{stderr}");
    for said in [
        "[E1013] Error: the value of `rename` is a string, and this is an integer",
        "[E1013] Error: the value of `default` is the path of a function: `nowhere` names none",
        "[E1013] Error: `#[serde(…)]` has no key `nonsense`",
        "[E1013] Error: the value of `skip` is nothing: the key is written alone",
        "[E1013] Error: `Styled`: `rename_all` is `camelCase`",
        "[E1013] Error: `tag` is a key of `#[serde(…)]` on an enum, and this is a struct",
        "[E1013] Error: the variant `One` of `Positional`: a variant with positional fields has \
         no names for them beside the `tag`",
        "[E1013] Error: `Both`: an `untagged` enum has no `tag` and no `content`",
        "[E1013] Error: `Alone`: `content` is written beside a `tag`",
        "[E1013] Error: the field `0` of `Placed`: a positional field is written by its place",
        "[E1013] Error: the variant `One` of `Styled2`: `rename_all` is `camelCase`",
        "[E1013] Error: the field `a` of `Fields`: `#[serde(omit_none)]` is for an `Option`",
        // A `default` function that does not give the field's type.
        "[E1013] Error: the value of `default` is a function `fn() -> String`: `standard_port` \
         is `fn() -> int`",
    ] {
        assert!(stderr.contains(said), "no {said:?} in:\n{stderr}");
    }
    assert!(stderr.contains("moddil: 13 errors"), "{stderr}");
}

/// What `cli`'s derive refuses (`mods/cli`): a field whose type is no argument's, an
/// `#[arg(…)]` that cannot apply to what it is on, and a key or a value it does not have, each
/// once, with no error after it in the impl that is not made.
#[test]
fn cli_refuses_fields_it_cannot_take() {
    let dir = fresh("cli-args-refusals");
    let mods = mods();
    write(
        dir.join("moddil.toml"),
        &format!(
            "[mod]\nname = \"refusals\"\nedition = \"2027\"\n\n[dependencies]\n\
             cli = {{ path = \"{mods}/cli\" }}\n"
        ),
    );
    write(
        dir.join("src/lib.moddil"),
        include_str!("../cli-args/refusals.moddil"),
    );
    let out = moddil().arg("check").arg(&dir).ran();
    let stderr = &out.stderr;
    assert!(!out.ok(), "{stderr}");
    for said in [
        "[E1013] Error: the field `colour` of `Fields`: its type is no argument's: one is a \
         `bool`, a type read from text (`FromStr`), an `Option` or a `Vec` of one, or a type \
         that derives `Cli`",
        "[E1013] Error: the field `verbose` of `Fields`: a `bool` is a switch",
        "[E1013] Error: the field `out` of `Fields`: an `Option` has no default",
        "[E1013] Error: the field `sizes` of `Fields`: a `Vec` has no default",
        "[E1013] Error: the field `name` of `Fields`: a position has no name",
        "[E1013] Error: the field `port` of `Fields`: a refinement has no default of its own",
        "[E1013] Error: the field `action` of `Fields`: `#[arg(command)]` is written alone, on \
         an `Option` of a type that derives `Cli`",
        "[E1013] Error: the field `remote` of `Fields`: a field of a type that derives `Cli` \
         brings that type's arguments",
        "[E1013] Error: the value of `short` is a character, and this is a string",
        "[E1013] Error: `#[arg(…)]` has no key `help`",
        "[E1013] Error: `positional` is a key of `#[arg(…)]` on a field, and this is a variant",
        "[E1013] Error: the field `0` of `Action`: a variant's positional field is of a type \
         that derives `Cli`",
        "[E1013] Error: `Placed`: a struct with positional fields has no names for its arguments",
    ] {
        assert!(stderr.contains(said), "no {said:?} in:\n{stderr}");
    }
    assert!(stderr.contains("moddil: 13 errors"), "{stderr}");
}

/// A program whose arguments are a struct (`mods/cli`, `Args::parsed_env`), on every runner: it
/// runs with them, its greetings on standard output; `--help` writes the help made from the
/// doc comments there too and exits with 0; and arguments that are not the struct's write the
/// error and the usage line to standard error and exit with `ExitCode::Usage`, 64.
fn a_programs_arguments_are_a_struct_everywhere(how: &[&str], way: &str) {
    if !can_run(how) {
        return;
    }
    let dir = fresh(format!("cli-args-{way}"));
    let mods = mods();
    write(
        dir.join("moddil.toml"),
        &format!(
            "[mod]\nname = \"greet\"\nedition = \"2027\"\n\n[[exe]]\nname = \"greet\"\n\
             main = \"src/main.moddil\"\n\n[dependencies]\n\
             moddil = {{ path = \"{mods}/moddil\" }}\n"
        ),
    );
    write(
        dir.join("src/main.moddil"),
        include_str!("../cli-args/main.moddil"),
    );
    const HELP: &str = "Usage: greet [OPTIONS] <NAME>\n\nGreets someone.\n\nArguments:\n  \
        <NAME>  Who to greet.\n\nOptions:\n  -c, --count <COUNT>  How many times. [default: 1] \
        [env: GREET_COUNT]\n      --loud           Say it loudly.\n  -h, --help           Print this help.\n";
    let run_in = |args: &[&str], count: Option<&str>| {
        let mut cmd = moddil();
        cmd.args(how).arg(&dir).arg("--").args(args);
        cmd.env_remove("GREET_COUNT");
        if let Some(n) = count {
            cmd.env("GREET_COUNT", n);
        }
        let out = cmd.ran();
        (out.code, out.stdout, out.stderr)
    };
    let run = |args: &[&str]| run_in(args, None);
    // What it wrote to standard output, and to standard error.
    let wrote = |text: &str| (Some(0), text.to_string(), String::new());
    let refused = |text: &str| (Some(64), String::new(), text.to_string());
    let (code, out, err) = run(&["ada", "-c", "2", "--loud"]);
    assert_eq!(
        (code, out, err),
        wrote("HELLO, ADA!\nHELLO, ADA!\n"),
        "{how:?}"
    );
    assert_eq!(run(&["--help"]), wrote(HELP), "{how:?}");
    // An argument not given is what the environment says (`os.env.1`): over the default,
    // under the command line, and checked as the argument is.
    assert_eq!(
        run_in(&["ada"], Some("3")),
        wrote(&"hello, ada\n".repeat(3)),
        "{how:?}"
    );
    assert_eq!(
        run_in(&["ada", "-c", "1"], Some("3")),
        wrote("hello, ada\n"),
        "{how:?}"
    );
    assert_eq!(
        run_in(&["ada"], Some("many")),
        refused(
            "error: `--count`: `many` is no `int`\n\n\
             Usage: greet [OPTIONS] <NAME>\n\nFor more, try `--help`.\n"
        ),
        "{how:?}"
    );
    assert_eq!(
        run(&["ada", "--cuont", "2"]),
        refused(
            "error: unknown flag `--cuont`: did you mean `--count`?\n\n\
             Usage: greet [OPTIONS] <NAME>\n\nFor more, try `--help`.\n"
        ),
        "{how:?}"
    );
}

each_way!(a_programs_arguments_are_a_struct_everywhere, run);

/// What `config`'s derive refuses (`mods/config`), each where the field is written.
#[test]
fn config_refuses_fields_it_cannot_take() {
    let dir = fresh("config-refusals");
    let mods = mods();
    write(
        dir.join("moddil.toml"),
        &format!(
            "[mod]\nname = \"refusals\"\nedition = \"2027\"\n\n[dependencies]\n\
             config = {{ path = \"{mods}/config\" }}\n"
        ),
    );
    write(
        dir.join("src/lib.moddil"),
        include_str!("../config/refusals.moddil"),
    );
    let out = moddil().arg("check").arg(&dir).ran();
    let stderr = &out.stderr;
    assert!(!out.ok(), "{stderr}");
    for said in [
        "[E1013] Error: the field `colour` of `Fields`: its type is no value of a configuration",
        "[E1013] Error: the field `config` of `Fields`: `--config` names the configuration file",
        "[E1013] Error: the field `port` of `Fields`: its refinement has no `impl Default` of its own",
        "[E1013] Error: the field `secret` of `Fields`: a `Secret` is no flag",
        "[E1013] Error: the field `token` of `Fields`: a `Secret` has no default",
        "[E1013] Error: the field `secrets` of `Fields`: its type is no value of a configuration",
        "[E1013] Error: the field `inner` of `Fields`: a field of a type that derives `Config`",
        "[E1013] Error: the field `verbose` of `Fields`: a `bool` is a switch",
        "[E1013] Error: `file` is a key of `#[config(…)]` on a struct, and this is a field",
        "[E1013] Error: `Action`: a configuration is a struct",
        "[E1013] Error: `Placed`: a struct with positional fields has no names for its keys",
    ] {
        assert!(stderr.contains(said), "no {said:?} in:\n{stderr}");
    }
    assert!(stderr.contains("moddil: 11 errors"), "{stderr}");
}

/// A program whose configuration is a struct (`mods/config`, `Args::configured`), on every
/// runner: its command line over its environment, over its file, over its defaults, with the
/// secret redacted; a bad argument exits with `ExitCode::Usage`, 64, and a bad configuration
/// with `ExitCode::Config`, 78. Three runs, for each compiles the program again.
fn a_programs_configuration_is_a_struct_everywhere(how: &[&str], way: &str) {
    if !can_run(how) {
        return;
    }
    let dir = fresh(format!("config-{way}"));
    let mods = mods();
    write(
        dir.join("moddil.toml"),
        &format!(
            "[mod]\nname = \"serve\"\nedition = \"2027\"\n\n[[exe]]\nname = \"serve\"\n\
             main = \"src/main.moddil\"\n\n[dependencies]\n\
             moddil = {{ path = \"{mods}/moddil\" }}\n"
        ),
    );
    write(
        dir.join("src/main.moddil"),
        include_str!("../config/main.moddil"),
    );
    write(
        dir.join("good.toml"),
        "port = 1\ndata_dir = \"/srv\"\nmax_conns = 7\ndb_password = \"from the file\"\n\n\
         [log]\nverbose = true\n",
    );
    write(dir.join("bad.toml"), "data_dir = \"/srv\"\nprot = 1\n");
    let run = |file: &str, args: &[&str]| {
        let out = moddil()
            .args(how)
            .arg(&dir)
            .args(["--", "--config"])
            .arg(dir.join(file))
            .args(args)
            .env("SERVER_PORT", "2")
            .env("SERVER_DB_PASSWORD", "hunter2")
            .env_remove("SERVER_DATA_DIR")
            .env_remove("SERVER_MAX_CONNS")
            .env_remove("SERVER_LOG_VERBOSE")
            .ran();
        (out.code, out.stdout, out.stderr)
    };
    let (code, out, err) = run("good.toml", &["--max-conns", "9"]);
    assert_eq!(
        (code, out.as_str(), err.as_str()),
        (
            Some(0),
            "ServerConfig { port: 2, data_dir: \"/srv\", db_password: Secret(<redacted>), \
             max_conns: 9, log: LogConfig { verbose: true } }\n7 true\n",
            ""
        ),
        "{how:?}"
    );
    assert_eq!(
        run("good.toml", &["--port", "0"]),
        (
            Some(64),
            String::new(),
            "error: `--port`: `0` breaks `1 <= self && self <= 65535`\n\n\
             Usage: server [OPTIONS]\n\nFor more, try `--help`.\n"
                .to_string()
        ),
        "{how:?}"
    );
    let (code, out, err) = run("bad.toml", &[]);
    assert_eq!((code, out.as_str()), (Some(78), ""), "{how:?}: {err}");
    assert!(
        err.ends_with("bad.toml: unknown key `prot`: did you mean `port`?\n"),
        "{how:?}: {err}"
    );
}

each_way!(a_programs_configuration_is_a_struct_everywhere, run);

/// `moddil lock` records each mod's capabilities and C code, and `moddil audit` flags a
/// dependency that now uses `ffi` and has C code, until the lock records it (`mod.caps.2`).
#[test]
fn audit_flags_a_dependency_that_now_uses_ffi() {
    let root = fresh("cli-audit");
    let (app, lib) = (root.join("app"), root.join("lib"));
    write(
        app.join("moddil.toml"),
        "[mod]\nname = \"app\"\nedition = \"2027\"\n\n[dependencies]\nlib = { path = \"../lib\" }\n",
    );
    write(
        app.join("src/lib.moddil"),
        "pub fn two() -> int { lib::one() + 1 }\n",
    );
    let lib_manifest = |extra: &str| {
        write(
            lib.join("moddil.toml"),
            &format!("[mod]\nname = \"lib\"\nedition = \"2027\"\nversion = \"1.0.0\"\n{extra}"),
        );
    };
    lib_manifest("");
    write(lib.join("src/lib.moddil"), "pub fn one() -> int { 1 }\n");
    let lock = ran(&["lock"], &app);
    assert!(lock.ok(), "{}", lock.stderr);
    let text = std::fs::read_to_string(app.join("moddil.lock")).expect("a lockfile");
    assert!(
        text.contains("name = \"lib\"") && text.contains("capabilities = []"),
        "{text}"
    );
    let same = ran(&["audit"], &app);
    assert!(same.ok());
    assert!(same.stdout.contains("as moddil.lock records"));
    // The dependency's next version uses foreign code.
    std::fs::create_dir_all(lib.join("c")).expect("a directory");
    write(lib.join("c/one.c"), "int one(void) { return 1; }\n");
    lib_manifest(
        "capabilities = [\"ffi\", \"unsafe\"]\n\n[[c]]\nname = \"one\"\nsources = [\"c/one.c\"]\n",
    );
    let changed = ran(&["audit"], &app);
    let out = &changed.stdout;
    assert!(!changed.ok(), "{out}");
    assert!(
        out.contains("! `lib` 1.0.0 now uses `ffi` and `unsafe`"),
        "{out}"
    );
    assert!(out.contains("! `lib` 1.0.0 has new C code `one`"), "{out}");
    // Recorded, it passes again.
    assert!(ran(&["lock"], &app).ok());
    assert!(ran(&["audit"], &app).ok());
    let _ = std::fs::remove_dir_all(&root);
}

/// `moddil events` lists the log's interned events of a program's mods (`obs.log.3`): each
/// once, with its number, its level, its mod and its text, and `out` after one the mod's
/// `LOG_LEVEL` compiles out (`obs.log.4`). An event of a text that is no literal is not one.
#[test]
fn events_lists_the_interned_events() {
    let project = repo().join("conformance/2027/prelude/log-events");
    let out = ran(&["events"], &project);
    let stdout = &out.stdout;
    assert_eq!(out.code, Some(0), "{stdout}");
    let lines: Vec<&str> = stdout.lines().collect();
    let numbered = |rest: &str| {
        lines
            .iter()
            .filter(|l| {
                l.split_once(' ').is_some_and(|(id, r)| {
                    id.len() == 16 && id.chars().all(|c| c.is_ascii_hexdigit()) && r == rest
                })
            })
            .count()
    };
    assert_eq!(
        numbered(r#"debug log-events "never {}" out"#),
        1,
        "{stdout}"
    );
    // Logged in three places, listed once; the same text at another level is another event.
    assert_eq!(numbered(r#"info log-events "order {}""#), 1, "{stdout}");
    assert_eq!(numbered(r#"warn log-events "order {}""#), 1, "{stdout}");
    assert_eq!(
        numbered(r#"info log-events "order {} at {} {{ok}} {} for {}""#),
        1,
        "{stdout}"
    );
    assert!(!stdout.contains("made"), "{stdout}");
}
