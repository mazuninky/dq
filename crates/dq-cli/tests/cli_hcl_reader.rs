//! HCL whose blocks of one type stand in several pieces of a file: the
//! value, the order of its keys, the place of a finding, and what is refused,
//! through the binary.
//!
//! A refusal is pinned by its exit code and the line and column it names,
//! not by its wording.

mod common;

use assert_cmd::Command;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

/// `dq` with a clean environment.
fn dq() -> Command {
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    cmd.env("HOME", "/tmp");
    cmd
}

/// A temp dir holding one file.
fn dir_with(name: &str, src: &str) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join(name), src).expect("write fixture");
    dir
}

/// `dq --no-color <args>` in `dir`: exit code, stdout, and stderr without
/// the source line of a parse error.
fn run(dir: &TempDir, args: &[&str]) -> (i32, String, String) {
    let out = dq()
        .current_dir(dir.path())
        .arg("--no-color")
        .args(args)
        .output()
        .expect("dq runs");
    (
        out.status.code().expect("exit code"),
        String::from_utf8(out.stdout).expect("UTF-8 stdout"),
        common::without_source_block(&String::from_utf8_lossy(&out.stderr)),
    )
}

/// Stdout of a successful `dq --no-color <args>` in `dir`.
fn stdout_of(dir: &TempDir, args: &[&str]) -> String {
    let (code, stdout, stderr) = run(dir, args);
    assert_eq!(code, 0, "{args:?}: {stderr}");
    stdout
}

/// A finding on a block that has something in it is on the line of the block,
/// of the first one for the list of several.
#[test]
fn a_finding_on_a_block_is_on_its_line() {
    let dir = dir_with(
        "m.tf",
        "# c\nlocals {\n  a = 1\n}\n\nresource \"aws_instance\" \"web\" {\n  ami = \"x\"\n\n  \
         ebs {\n    size = 1\n  }\n\n  ebs {\n    size = 2\n  }\n}\n",
    );
    for (pointer, place) in [
        ("/locals", "2:1"),
        ("/resource/aws_instance/web", "6:1"),
        ("/resource/aws_instance/web/ebs", "9:3"),
        ("/resource/aws_instance/web/ebs/1", "13:3"),
    ] {
        let rule = format!(
            "{{id: r, description: d, match: {{format: hcl}}, \
             check: {{jq: '{{p: \"{pointer}\"}}', message: x}}, \
             loc: {{pointer: .p}}, severity: error}}"
        );
        let (code, stdout, stderr) = run(&dir, &["check", "--inline", &rule, "m.tf"]);
        assert_eq!(code, 4, "{pointer}: {stderr}");
        assert!(
            stdout.contains(&format!("m.tf:{place}: error: x [r]"))
                || stderr.contains(&format!("m.tf:{place}: error: x [r]")),
            "{pointer}: expected {place}, got {stdout}{stderr}"
        );
    }
}

/// The whole value as one line of JSON, keys in their order.
fn json_of(dir: &TempDir, file: &str) -> String {
    let out = stdout_of(dir, &["query", "tojson", file, "-F", "json"]);
    let out: serde_json::Value = serde_json::from_str(&out).expect("JSON out");
    out[0].as_str().expect("tojson gives a string").to_owned()
}

/// `variable`, `resource` and `locals` blocks apart from each other, with
/// labels, heredocs and expressions.
const PIECES: &str = r#"variable "region" {
  default = "eu"
}
resource "aws_instance" "web" {
  ami   = var.ami # keep
  count = 1 + 2
}
locals {
  a = <<EOT
line one
  ${var.x}
EOT
  b = <<-EOT
    indented
      more
    EOT
}
resource "aws_instance" "db" {
  ami  = "ami-2"
  tags = { Name = "db", "a.b" = [1, true, null] }
}
provider "aws" {
}
locals {
  c = length(var.l)
}
variable "zone" {
  default = "a"
}
resource "aws_s3_bucket" "b" {}
"#;

const VALUE: &str = concat!(
    r#"{"variable":{"region":{"default":"eu"},"zone":{"default":"a"}},"#,
    r#""resource":{"aws_instance":{"web":{"ami":"${var.ami}","count":"${1 + 2}"},"#,
    r#""db":{"ami":"ami-2","tags":{"Name":"db","a.b":[1,true,null]}}},"#,
    r#""aws_s3_bucket":{"b":{}}},"#,
    r#""locals":[{"a":"line one\n  ${var.x}\n","b":"indented\n  more\n"},{"c":"${length(var.l)}"}],"#,
    r#""provider":{"aws":{}}}"#,
);

#[test]
fn blocks_of_one_type_apart_are_one_value_in_the_order_first_seen() {
    let dir = dir_with("m.tf", PIECES);
    assert_eq!(json_of(&dir, "m.tf"), VALUE);
    for (pointer, want) in [
        ("/variable/zone/default", "a\n"),
        ("/resource/aws_instance/web/ami", "${var.ami}\n"),
        ("/resource/aws_instance/db/ami", "ami-2\n"),
        ("/resource/aws_instance/db/tags/a.b/1", "true\n"),
        ("/locals/0/b", "indented\n  more\n\n"),
        ("/locals/1/c", "${length(var.l)}\n"),
    ] {
        assert_eq!(
            stdout_of(&dir, &["get", "m.tf", pointer]),
            want,
            "{pointer}"
        );
    }
    // Two `locals` blocks are a list: no key reaches into both.
    assert_eq!(run(&dir, &["get", "m.tf", "/locals/c"]).0, 2);
}

#[test]
fn a_finding_in_a_piece_is_at_its_value() {
    let dir = dir_with("m.tf", PIECES);
    for (pointer, line, col) in [
        ("/variable/region/default", 2, 13),
        ("/variable/zone/default", 28, 13),
        ("/resource/aws_instance/web/ami", 5, 11),
        ("/resource/aws_instance/web/count", 6, 11),
        ("/resource/aws_instance/db/ami", 19, 10),
        ("/resource/aws_instance/db/tags/Name", 20, 19),
        ("/resource/aws_instance/db/tags/a.b/1", 20, 37),
        ("/locals/0/a", 10, 1),
        ("/locals/0/b", 14, 5),
        ("/locals/1/c", 25, 7),
        ("/resource/aws_instance", 4, 1),
        ("/resource/aws_s3_bucket/b", 30, 1),
        ("/provider/aws", 22, 1),
    ] {
        let rule = format!(
            "{{id: r, description: d, match: {{format: hcl}}, \
             check: {{jq: '{{p: \"{pointer}\"}}', message: x}}, \
             loc: {{pointer: .p}}, severity: error}}"
        );
        let (code, stdout, stderr) = run(&dir, &["check", "--inline", &rule, "m.tf"]);
        assert_eq!(code, 4, "{pointer}: {stderr}");
        assert_eq!(
            stdout,
            format!("m.tf:{line}:{col}: error: x [r]\n"),
            "{pointer}"
        );
    }
}

/// HCL has no edit in place: the file is written anew, and what it then
/// reads as is the value with the one change.
#[test]
fn an_edit_changes_one_value_of_the_pieces() {
    for (args, from, to) in [
        (
            &["set", "m.tf", "/resource/aws_instance/db/ami", "x"][..],
            r#""ami":"ami-2""#,
            r#""ami":"x""#,
        ),
        (
            &["set", "m.tf", "/locals/1/c", "y"],
            r#""c":"${length(var.l)}""#,
            r#""c":"y""#,
        ),
        (
            &["del", "m.tf", "/variable/region"],
            r#""region":{"default":"eu"},"#,
            "",
        ),
        (
            &["del", "m.tf", "/resource/aws_instance/web/count"],
            r#","count":"${1 + 2}""#,
            "",
        ),
    ] {
        let dir = dir_with("m.tf", PIECES);
        stdout_of(&dir, &[&["-i"], args].concat());
        assert!(VALUE.contains(from), "{from}");
        assert_eq!(
            json_of(&dir, "m.tf"),
            VALUE.replacen(from, to, 1),
            "{args:?}"
        );
    }
}

#[test]
fn blocks_labels_and_expressions_read() {
    for (label, src, want) in [
        (
            "three blocks of one type",
            "b { x = 1 }\nb { x = 2 }\nb { x = 3 }\n",
            r#"{"b":[{"x":1},{"x":2},{"x":3}]}"#,
        ),
        (
            "labels that repeat apart",
            "m \"a\" \"b\" { v = 1 }\nz = 0\nm \"a\" \"c\" { v = 2 }\n\
             m \"d\" \"b\" { v = 3 }\nm \"a\" \"b\" { v = 4 }\n",
            r#"{"m":{"a":{"b":[{"v":1},{"v":4}],"c":{"v":2}},"d":{"b":{"v":3}}},"z":0}"#,
        ),
        (
            "CRLF, heredocs and comments",
            "a = 1\r\nb \"l\" {\r\n  s = <<EOT\r\nx\r\nEOT\r\n  t = <<-EOT\r\n    y\r\n    EOT\r\n}\
             \r\n# c\r\nb \"m\" {\r\n}\r\n",
            r#"{"a":1,"b":{"l":{"s":"x\r\n","t":"y\n"},"m":{}}}"#,
        ),
        (
            "expressions",
            "a = \"x-${var.y}\"\nb = [for x in var.l : x]\nc = var.f ? 1 : 2\nd = null\n\
             e = \"$${lit}\"\nf = \"\\u00e9\\n\"\ng = { (var.k) = 1, 2 = 3 }\n",
            r#"{"a":"x-${var.y}","b":"${[for x in var.l : x]}","c":"${var.f ? 1 : 2}","d":null,"e":"${lit}","f":"é\n","g":{"(var.k)":1,"2":3}}"#,
        ),
        (
            "numbers",
            "a = 9223372036854775807\nb = 18446744073709551615\nc = 1.0\nd = -0\nh = -5\n\
             f = 0.1000000000000000000000000001\ng = 123456789012345678901234567890\n",
            r#"{"a":9223372036854775807,"b":18446744073709551615,"c":1.0,"d":0,"h":-5,"f":0.1000000000000000000000000001,"g":123456789012345678901234567890}"#,
        ),
    ] {
        let dir = dir_with("v.tf", src);
        assert_eq!(json_of(&dir, "v.tf"), want, "{label}");
    }
}

#[test]
fn what_hcl_or_dq_refuses_is_refused_at_the_fault() {
    let rows: &[(&str, &str, u32, u32)] = &[
        ("attribute twice", "a = 1\na = 2\n", 2, 1),
        (
            "attribute twice in a block",
            "b {\n  x = 1\n  x = 2\n}\n",
            3,
            3,
        ),
        (
            "attribute twice, a block between",
            "x = 1\nb {}\n  x = 2\n",
            3,
            3,
        ),
        ("object key twice", "a = { k = 1, k = 2 }\n", 1, 14),
        ("block named as an attribute", "a = 1\na {}\n", 2, 1),
        ("attribute named as a block", "a {}\na = 1\n", 2, 1),
        ("a label less", "r \"a\" {}\nr {}\n", 2, 1),
        ("a label more", "r {}\nr \"a\" {}\n", 2, 1),
        (
            "a label less, apart",
            "r \"a\" {}\nr \"b\" {}\nr {\n a = 1\n}\n",
            3,
            1,
        ),
        ("block never closed", "b {\n", 2, 1),
        ("no value", "a =\n", 1, 4),
        ("multi-byte before the fault", "я = \"я\" x\n", 1, 11),
        ("float past f64", "a = 1e400\n", 1, 6),
    ];
    for (label, src, line, col) in rows {
        let dir = dir_with("e.tf", src);
        for (args, want) in [
            (&["get", "e.tf", ""][..], 3),
            (&["validate", "e.tf"][..], 4),
        ] {
            let (code, stdout, stderr) = run(&dir, args);
            assert_eq!(code, want, "{label} {args:?}: {stderr}");
            assert_eq!(stdout, "", "{label} {args:?}");
            assert!(
                stderr.starts_with("parse error in e.tf: ")
                    && stderr.contains(&format!("\n  --> e.tf:{line}:{col}\n")),
                "{label} {args:?}: expected {line}:{col}, got {stderr}"
            );
        }
    }
}
