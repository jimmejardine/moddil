# Tools

Small scripts for working on this repository. Language tooling lives in [`crates/`](../crates/README.md).

| Script | Does |
|---|---|
| `check_spec_links.py` | Checks every relative link and `#heading` anchor in `specs/`, and that every spec is listed in the index. `--align` re-aligns the index table. Run it after every spec edit; CI runs it too. |
| `check_grammars.py` | Runs the grammars generated from `reference/grammar/moddil.ebnf` through their own tools: Lark and tree-sitter must accept every valid corpus case and sample. Part of `ci.py grammars`. |
| `grapheme_data.py` | Generates `mods/text/src/data.moddil`, the Unicode classes the text mod segments graphemes with (Grapheme_Cluster_Break, Indic_Conjunct_Break, Extended_Pictographic, as ranges), and `mods/text/tests/src/cases.moddil`, Unicode's GraphemeBreakTest.txt, from the Unicode Character Database files of one version (`--dir`, or downloaded from unicode.org into `target/ucd`). `--check` segments every case with the generated table and a transcription of the mod's rules. |
| `crypto_vectors.py` | Generates `mods/crypto/api-tests/src/wycheproof.moddil`, the known-answer cases the crypto mod's public keys are tested against: Project Wycheproof's ECDSA (P-256, P-384, r‖s and DER), RSA (PKCS #1 v1.5 and PSS, 2048 bits; PKCS #1 v1.5 signatures made), ML-KEM-768 and ML-DSA-65 (with contexts and external μ) files at a pinned commit (`--dir`, or downloaded from GitHub into `target/wycheproof`), each checked against the SHA-256 the script records. The post-quantum files are capped to one case of each result and set of flags. |
| `zonedata.py` | Generates `mods/time/src/tzdata.moddil`, the IANA time zone database the time mod carries, from the TZif files of Python's `tzdata` package: each zone's transitions until its POSIX TZ rule takes over, and the rule. `--check` compares the generated file with `zoneinfo`. Regenerate after `pip install --upgrade tzdata`. |
| `install_llvm.sh` | Installs the LLVM release builds are made with (`crates/llvm`) on a CI runner: on Windows two files of LLVM's own release, checked against the SHA-256 the script records; on Linux the packages of LLVM's apt repository. The test workflows run it. |
| `ci.py` | The single definition of CI: `fmt`, `clippy`, `deny`, `test`, `tour`, `examples`, `links` and `grammars`. GitHub Actions calls it step by step; locally it runs on Windows, and `--wsl` or `--all` runs it in WSL as well. `quick`, not one of the steps, is the check while working: `cargo fmt`, the layout of the changed `.moddil` files, the tests of the crates changed (`git status`), and the conformance areas changed or named (`quick borrows`). |

```
python tools/check_spec_links.py
python tools/check_spec_links.py --align
python tools/ci.py [steps…] [--wsl | --all]
python tools/ci.py quick [area | package]...
python tools/check_grammars.py [lark | tree-sitter]
python tools/zonedata.py [--check]
python tools/grapheme_data.py [--dir ucd] [--check]
python tools/crypto_vectors.py [--dir files] [--no-fmt]
```
