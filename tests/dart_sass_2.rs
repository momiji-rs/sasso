//! Goldens for the Dart Sass 2.x rules, which sit behind a switch and leave the
//! 1.x default alone (`docs/dart-sass-2.md`).
//!
//! Every expected string was produced by the dart-sass 2.3.0 CLI on 2026-12-26,
//! less its trailing newline, except in `one_x_is_the_default`, whose strings
//! came from 1.109.0.

use std::fs;
use std::process::Command;

use sasso::{compile, Options, OutputStyle};

fn compile_2(source: &str, style: OutputStyle) -> Result<String, sasso::Error> {
    compile(
        source,
        &Options::default().with_style(style).__with_dart_sass_2(true),
    )
}

/// Source, expanded CSS, compressed CSS.
#[rustfmt::skip]
const SLASH_LISTS: &[(&str, &str, &str)] = &[
    (
        r##"a {b: 1/2; c: 1 / 2 / 3; d: 1 2/3 4; e: 1, 2/3, 4; f: / 2; g: 1 / / 2}"##,
        r##"a {
  b: 1 / 2;
  c: 1 / 2 / 3;
  d: 1 2 / 3 4;
  e: 1, 2 / 3, 4;
  f: /2;
  g: 1 / / 2;
}"##,
        r##"a{b:1/2;c:1/2/3;d:1 2/3 4;e:1,2/3,4;f:/2;g:1/ /2}"##,
    ),
    (
        r##"$x: 6/2; $y: 3; a {b: $x; c: 6/$y; d: (1/2) 3; e: [1/2]; f: 1 + 2/3 + 4; g: "#{1/2}"}"##,
        r##"a {
  b: 6 / 2;
  c: 6 / 3;
  d: 1 / 2 3;
  e: [1 / 2];
  f: 3 / 7;
  g: "1 / 2";
}"##,
        r##"a{b:6/2;c:6/3;d:1/2 3;e:[1/2];f:3/7;g:"1 / 2"}"##,
    ),
    (
        r##"@use "sass:list"; a {b: list.separator(1/2); c: list.length(1/2/3); d: list.nth(1/2, 2); e: list.length(1 / / 2)}"##,
        r##"a {
  b: slash;
  c: 3;
  d: 2;
  e: 3;
}"##,
        r##"a{b:slash;c:3;d:2;e:3}"##,
    ),
    (
        r##"@use "sass:meta"; a {b: meta.type-of(1/2); c: meta.inspect((1/2) 3); d: meta.inspect(1 / / 2); e: meta.inspect((1/2)/3)}"##,
        r##"a {
  b: list;
  c: (1 / 2) 3;
  d: 1 / / 2;
  e: (1 / 2) / 3;
}"##,
        r##"a{b:list;c:(1 / 2) 3;d:1 / / 2;e:(1 / 2) / 3}"##,
    ),
    (
        r##"@function f($a...) {@return length($a)} a {b: f(1/2...); c: f(1/2, 3)}"##,
        r##"a {
  b: 2;
  c: 2;
}"##,
        r##"a{b:2;c:2}"##,
    ),
    (
        r##"@each $a, $b in 1/2, 3/4 {a {b: $a; c: $b}}"##,
        r##"a {
  b: 1;
  c: 2;
}

a {
  b: 3;
  c: 4;
}"##,
        r##"a{b:1;c:2}a{b:3;c:4}"##,
    ),
    (
        r##"a {b: calc(6/2); c: calc(1px + foo(1/2)); d: calc(1px + var(--a, 1/2))}"##,
        r##"a {
  b: 3;
  c: calc(1px + foo(1 / 2));
  d: calc(1px + var(--a, 1 / 2));
}"##,
        r##"a{b:3;c:calc(1px + foo(1 / 2));d:calc(1px + var(--a, 1 / 2))}"##,
    ),
    (
        r##"a {b: min(1 + 6 / 2, 9); c: max(1 + 6 / 2 * 3 - 4 / 2, 1); d: min((1 + 5)/2, 9); e: round(up, 7px/2, 1px); f: max(var(--a)/2, 1)}"##,
        r##"a {
  b: 4;
  c: 8;
  d: 3;
  e: 4px;
  f: max(var(--a) / 2, 1);
}"##,
        r##"a{b:4;c:8;d:3;e:4px;f:max(var(--a)/2,1)}"##,
    ),
    (
        r##"a {b: pow(4/2, 2); c: hypot(6px/2, 4px); d: abs(-6px/2 + var(--c)); e: clamp(1px, 6px/2, 9px)}"##,
        r##"a {
  b: 4;
  c: 5px;
  d: abs(-3px + var(--c));
  e: 3px;
}"##,
        r##"a{b:4;c:5px;d:abs(-3px + var(--c));e:3px}"##,
    ),
    (
        r##"@function pow($a, $b) {@return length($a)} a {b: pow(1/2/3, 2)}"##,
        r##"a {
  b: 3;
}"##,
        r##"a{b:3}"##,
    ),
    (
        r##"a {b: rgb(1 2 3 / 0.5); c: rgb(1 var(--a) 3 / 0.5); d: hsl(1deg 2% 3% / 50%); e: lab(1% 2 3 / 0.4); f: foo(a=1/2)}"##,
        r##"a {
  b: rgba(1, 2, 3, 0.5);
  c: rgb(1, var(--a), 3, 0.5);
  d: hsla(1, 2%, 3%, 0.5);
  e: lab(1% 2 3 / 0.4);
  f: foo(a=1 / 2);
}"##,
        r##"a{b:rgba(1,2,3,.5);c:rgb(1, var(--a), 3, 0.5);d:hsla(1,2%,3%,.5);e:lab(1 2 3/.4);f:foo(a=1 / 2)}"##,
    ),
    (
        r##"$a: 0.5; $c: 1 2 3; a {b: rgb($c / $a); c: rgb(1 2 3 / none)}"##,
        r##"a {
  b: rgba(1, 2, 3, 0.5);
  c: rgb(1 2 3 / none);
}"##,
        r##"a{b:rgba(1,2,3,.5);c:rgb(1 2 3/none)}"##,
    ),
    (
        r##"@media (min-aspect-ratio: 16/9) {a {b: c}}"##,
        r##"@media (min-aspect-ratio: 16 / 9) {
  a {
    b: c;
  }
}"##,
        r##"@media(min-aspect-ratio: 16 / 9){a{b:c}}"##,
    ),
];

#[test]
fn slash_lists() {
    for (source, expanded, compressed) in SLASH_LISTS {
        for (style, expected) in [
            (OutputStyle::Expanded, expanded),
            (OutputStyle::Compressed, compressed),
        ] {
            let css = compile_2(source, style).unwrap_or_else(|e| panic!("{source}: {e}"));
            assert_eq!(&css, expected, "{style:?}: {source}");
        }
    }
}

/// Expanded only: compressed conditions lose their spaces, a gap 1.x shares.
#[test]
fn slash_lists_in_supports() {
    let source = "@supports (a/b: 1/2) {a {b: c}}";
    let expected = "@supports (a / b: 1 / 2) {\n  a {\n    b: c;\n  }\n}";
    assert_eq!(compile_2(source, OutputStyle::Expanded).unwrap(), expected);
}

#[test]
fn slash_list_errors() {
    for (source, message) in [
        (
            "a {b: rgb(1/2/3)}",
            "$channels: Only 2 slash-separated elements allowed, but 3 were passed.",
        ),
        ("a {b: percentage(1/2)}", "$number: (1 / 2) is not a number."),
        ("a {b: 1/}", "Expected expression."),
        (
            "a {b: min(1 / / 2, 3)}",
            "This expression can't be used in a calculation.",
        ),
        (
            "a {b: alpha(opacity=1/2)}",
            "$color: (opacity=1 / 2) is not a color.",
        ),
        (
            "@for $i from 1 through 4/2 {a {b: $i}}",
            "(4 / 2) is not a number.",
        ),
        ("a {b: calc(1px + foo(1/))}", "Expected expression."),
    ] {
        let error = compile_2(source, OutputStyle::Expanded)
            .expect_err(source)
            .to_string();
        assert!(error.contains(message), "{source}: {error}");
    }
}

#[test]
fn one_x_is_the_default() {
    let source = "$x: 6/2; a {b: $x; c: 1/2; d: min(6/2, 9)}";
    let one = "a {\n  b: 3;\n  c: 1/2;\n  d: 3;\n}";
    assert_eq!(compile(source, &Options::default()).unwrap(), one);
    // The rules last for one compile and do not leak into the next.
    let spaced = r#"@use "sass:list"; @use "sass:string"; a {b: list.slash(1, string.unquote(" "), 2)}"#;
    assert_eq!(
        compile_2(spaced, OutputStyle::Expanded).unwrap(),
        "a {\n  b: 1 / / 2;\n}"
    );
    assert_eq!(
        compile(spaced, &Options::default()).unwrap(),
        "a {\n  b: 1 /   / 2;\n}"
    );
}

/// The switch reaches every file of a compile, whatever its syntax.
#[test]
fn cli_flag_applies_to_loaded_files() {
    let dir = std::env::temp_dir().join(format!("sasso_dart_sass_2_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("in.sass"),
        "@use \"p\"\n@use \"s\"\na\n  b: 6/2\n  c: p.$x\n",
    )
    .unwrap();
    fs::write(dir.join("_p.scss"), "$x: 1/2;\n").unwrap();
    fs::write(dir.join("s.css"), "q {r: 1///bar 2/3}\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sasso"))
        .arg("--experimental-dart-sass-2")
        .arg(dir.join("in.sass"))
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "q {\n  r: 1 / / / bar 2 / 3;\n}\n\na {\n  b: 6 / 2;\n  c: 1 / 2;\n}\n"
    );
}
