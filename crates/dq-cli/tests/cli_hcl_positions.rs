//! Findings in HCL files carry the line and column of what they are about:
//! `@std/terraform`, a user's `loc.pointer`, schema rules and composite rules
//! reading a heredoc.
//!
//! Each file marks the expected places with `‸`, taken out before dq reads
//! it; lines and columns count from 1, the column in bytes.

use assert_cmd::Command;

const MARK: char = '‸';

/// `marked` without its marks, and the `(line, col)` of each.
fn unmark(marked: &str) -> (String, Vec<(u64, u64)>) {
    let mut text = String::new();
    let mut places = Vec::new();
    for c in marked.chars() {
        if c == MARK {
            let line = text.matches('\n').count() + 1;
            let col = text.len() - text.rfind('\n').map_or(0, |i| i + 1) + 1;
            places.push((line as u64, col as u64));
        } else {
            text.push(c);
        }
    }
    (text, places)
}

#[derive(Debug, PartialEq)]
struct Finding {
    path: String,
    rule: String,
    line: u64,
    col: u64,
}

/// The exit code and findings of `dq -F json <args>` among `files`.
fn run(files: &[(&str, &str)], args: &[&str]) -> (i32, Vec<Finding>) {
    let dir = tempfile::tempdir().expect("temp dir");
    for (name, content) in files {
        std::fs::write(dir.path().join(name), content).expect("write");
    }
    let mut cmd = Command::cargo_bin("dq").expect("dq binary built");
    cmd.env_clear();
    if let Ok(p) = std::env::var("PATH") {
        cmd.env("PATH", p);
    }
    let out = cmd
        .env("HOME", dir.path())
        .current_dir(dir.path())
        .args(["--no-color", "-F", "json"])
        .args(args)
        .output()
        .expect("run dq");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&out.stderr)));
    let mut all: Vec<Finding> = report["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| Finding {
            path: d["path"].as_str().expect("path").to_owned(),
            rule: d["rule_id"].as_str().expect("rule_id").to_owned(),
            line: d["line"].as_u64().expect("line"),
            col: d["col"].as_u64().expect("col"),
        })
        .collect();
    all.sort_by(|a, b| (&a.path, a.line, a.col).cmp(&(&b.path, b.line, b.col)));
    (out.status.code().expect("exit code"), all)
}

fn findings(path: &str, rule: &str, places: &[(u64, u64)]) -> Vec<Finding> {
    places
        .iter()
        .map(|&(line, col)| Finding {
            path: path.to_owned(),
            rule: rule.to_owned(),
            line,
            col,
        })
        .collect()
}

/// `@std/terraform/<rule>` reports exactly the marked places of `marked`, and
/// lint of the file exits with `exit`.
fn assert_std_rule(rule: &str, exit: i32, marked: &str) {
    let (text, places) = unmark(marked);
    assert!(!places.is_empty());
    let id = format!("terraform.{rule}");
    let (code, mut found) = run(
        &[("main.tf", &text)],
        &["lint", "--rules", "@std/terraform", "main.tf"],
    );
    // The other rules of the set have findings of their own.
    found.retain(|f| f.rule == id);
    assert_eq!(found, findings("main.tf", &id, &places), "{text}");
    assert_eq!(code, exit);
}

#[test]
fn module_pin_version_points_at_the_block_or_the_null_version() {
    assert_std_rule(
        "module-pin-version",
        0,
        r#"module "ok" {
  source  = "a/b/c"
  version = "1"
}
‸module "no/pin~1" {
  source = "a/b/c"
}
module "null" {
  source  = "a/b/c"
  version = ‸null
}
module "twice" {
  source  = "a/b/c"
  version = "1"
}
  ‸module "twice" {
  source = "a/b/c"
}
"#,
    );
}

#[test]
fn no_hardcoded_secrets_points_at_the_value() {
    assert_std_rule(
        "no-hardcoded-secrets",
        4,
        r#"resource "aws_x" "a/b~c" {
  password = ‸"hunter2"
}
locals {
  m    = { "x/y~z" = { token = ‸"t" } }
  list = [{ api_key = ‸"k" }]
}
resource "r" "twice" {
  token = var.t
}
resource "r" "twice" {
  token =   ‸"abc"
}
"#,
    );
}

#[test]
fn no_public_ingress_points_at_the_list_of_ranges() {
    assert_std_rule(
        "no-public-ingress",
        4,
        r#"resource "aws_security_group" "a/b~c" {
  ingress {
    cidr_blocks = ["10.0.0.0/8"]
  }
  ingress {
    cidr_blocks      = ‸["0.0.0.0/0"]
    ipv6_cidr_blocks = ‸["::/0"]
  }
}
resource "google_compute_firewall" "x" {
  source_ranges = ‸["0.0.0.0/0"]
}
locals {
  ingress = [{ cidr_blocks = ‸["0.0.0.0/0"] }]
}
"#,
    );
}

#[test]
fn output_without_sensitive_points_at_the_flag_or_the_block() {
    assert_std_rule(
        "output-no-sensitive-without-flag",
        4,
        r#"‸output "db_password" {
  value = 1
}
output "api_token/x~y" {
  value     = 1
  sensitive = ‸false
}
output "secret" {
  value     = 1
  sensitive = ‸null
}
output "ssh_key" {
  value     = 1
  sensitive = true
}
‸output "ssh_key" {
  value = 1
}
"#,
    );
}

#[test]
fn provider_pinned_points_at_the_block_or_the_null_version() {
    assert_std_rule(
        "provider-pinned",
        0,
        r#"‸provider "aws" {
  region = "a"
}
provider "google" {
  version = ‸null
}
provider "azurerm" {
  version = "1"
}
 ‸provider "azurerm" {
  alias = "second"
}
provider "a/b~c" {
  version = "1"
}
‸provider "a/b~c" {}
"#,
    );
}

#[test]
fn state_backend_required_points_at_the_first_terraform_block() {
    assert_std_rule(
        "state-backend-required",
        0,
        r#"variable "x" {}

  ‸terraform {
  required_version = "1"
}
terraform {
}
provider "aws" {}
"#,
    );
}

/// Without `--rules`: the backend may be in any file of the directory that
/// the run was given.
#[test]
fn state_backend_required_looks_for_the_backend_in_every_file_of_the_directory() {
    let files = [
        (
            "main.tf",
            "provider \"aws\" {}\nterraform {\n  required_version = \"1\"\n}\n",
        ),
        ("backend.tf", "terraform {\n  backend \"s3\" {}\n}\n"),
    ];
    let id = "terraform.state-backend-required";
    let lint = |args: &[&str]| {
        let (code, mut found) = run(&files, args);
        // The other rules bound to HCL files have findings of their own.
        found.retain(|f| f.rule == id);
        (code, found)
    };

    assert_eq!(
        lint(&["lint", "main.tf"]),
        (0, findings("main.tf", id, &[(2, 1)])),
    );
    assert_eq!(lint(&["lint", "main.tf", "backend.tf"]), (0, vec![]));
}

#[test]
fn tag_required_points_at_the_block_or_the_null_tags() {
    assert_std_rule(
        "tag-required",
        0,
        r#"‸resource "aws_x" "a/b~c" {
  ami = "x"
}
resource "aws_x" "null" {
  tags = ‸null
}
resource "aws_x" "twice" {
  tags = { a = "b" }
}
  ‸resource "aws_x" "twice" {
  ami = "x"
}
‸resource "aws_a/b~" "typed" {}
"#,
    );
}

#[test]
fn variable_has_description_points_at_the_description_or_the_block() {
    assert_std_rule(
        "variable-has-description",
        0,
        r#"‸variable "a/b~c" {
  type = string
}
variable "empty" {
  description = ‸""
}
variable "number" {
  description =   ‸1
}
variable "nil" {
  description = ‸null
}
variable "twice" {
  description = "d"
}
  ‸variable "twice" {}
"#,
    );
}

/// The second `ebs` block's `size`, under a label with a `/`.
const NESTED: &str = r#"# header
resource "aws_x" "a/b" {
  ebs {
    size = 1
  }
  ebs {
    size =   ‸2
  }
}
"#;

#[test]
fn a_user_rules_loc_pointer_reaches_a_nested_block() {
    let (text, places) = unmark(NESTED);
    let rule = r#"id: test.size
description: size
severity: error
match:
  format: hcl
check:
  jq: '{}'
  message: size
loc:
  pointer: '"/resource/aws_x/a~1b/ebs/1/size"'
"#;
    let files = [("main.hcl", text.as_str()), ("r.yml", rule)];
    for args in [
        ["lint", "--rules", "r.yml", "main.hcl"],
        ["check", "--rule", "r.yml", "main.hcl"],
    ] {
        let (code, found) = run(&files, &args);
        assert_eq!(
            found,
            findings("main.hcl", "test.size", &places),
            "{args:?}"
        );
        assert_eq!(code, 4, "{args:?}");
    }
}

#[test]
fn a_schema_error_is_at_the_attribute() {
    let (text, places) = unmark(NESTED);
    let rule = r#"id: test.schema
description: size is a string
severity: error
match:
  format: hcl
check:
  schema:
    properties:
      resource:
        properties:
          aws_x:
            properties:
              a/b:
                properties:
                  ebs:
                    items:
                      properties:
                        size: { anyOf: [{ const: 1 }, { type: string }] }
  message: shape
"#;
    let files = [("main.hcl", text.as_str()), ("r.yml", rule)];
    for args in [
        ["lint", "--rules", "r.yml", "main.hcl"],
        ["check", "--rule", "r.yml", "main.hcl"],
    ] {
        let (code, found) = run(&files, &args);
        assert_eq!(
            found,
            findings("main.hcl", "test.schema", &places),
            "{args:?}"
        );
        assert_eq!(code, 4, "{args:?}");
    }
}

#[test]
fn a_rule_without_loc_reports_the_start_of_the_file() {
    let rule = r#"id: test.noloc
description: no loc
severity: error
match:
  format: hcl
check:
  jq: 'select(.a == 1) | {}'
  message: found
"#;
    let files = [("main.hcl", "# one\n# two\n  a = 1\n"), ("r.yml", rule)];
    let (code, found) = run(&files, &["lint", "--rules", "r.yml", "main.hcl"]);
    assert_eq!(found, findings("main.hcl", "test.noloc", &[(1, 1)]));
    assert_eq!(code, 4);
}

/// A rule that reads the string at `anchor` as `format` and runs `inner` on it.
fn composite(anchor: &str, format: &str, inner: &str) -> String {
    let path: Vec<String> = anchor[1..]
        .split('/')
        .map(|key| match key.parse::<usize>() {
            Ok(index) => index.to_string(),
            Err(_) => format!("\"{key}\""),
        })
        .collect();
    let path = path.join(", ");
    format!(
        r#"id: test.inline
description: inline document
severity: error
match:
  format: hcl
check:
  extract: '[{{value: getpath([{path}]), format: "{format}", anchor: "{anchor}"}}]'
  nested:
    id: test.inline.inner
    description: inner
    severity: error
    match:
      format: {format}
    check:
      jq: '{inner}'
      message: inner
    loc:
      pointer: '.pointer'
  message: bad
"#
    )
}

/// The composite rule places its one finding at the mark, with LF and with
/// CRLF line breaks.
fn assert_inside(anchor: &str, format: &str, inner: &str, id: &str, marked: &str) {
    let rule = composite(anchor, format, inner);
    for marked in [marked.to_owned(), marked.replace('\n', "\r\n")] {
        let (text, places) = unmark(&marked);
        assert_eq!(places.len(), 1);
        let files = [("main.hcl", text.as_str()), ("r.yml", rule.as_str())];
        let (code, found) = run(&files, &["lint", "--rules", "r.yml", "main.hcl"]);
        assert_eq!(found, findings("main.hcl", id, &places), "{text:?}");
        assert_eq!(code, 4, "{text:?}");
    }
}

fn assert_parse_error(anchor: &str, format: &str, marked: &str) {
    assert_inside(anchor, format, "empty", "test.inline.parse-failed", marked);
}

#[test]
fn a_json_error_in_a_heredoc_is_on_its_first_line() {
    assert_parse_error("/a", "json", "# c\na = <<EOT\n{\"k\": ‸@}\nEOT\n");
}

#[test]
fn a_json_error_in_a_heredoc_is_on_a_later_line() {
    assert_parse_error(
        "/a",
        "json",
        "a = <<EOT\n{\n  \"k\": 1,\n    \"é\": ‸@\n}\nEOT\n",
    );
}

#[test]
fn an_indented_heredoc_counts_the_indent_it_takes_off_on_the_first_line() {
    assert_parse_error(
        "/r/a",
        "json",
        "r {\n  a = <<-EOT\n    {\"k\": ‸@}\n    EOT\n}\n",
    );
}

#[test]
fn an_indented_heredoc_counts_it_on_a_later_line() {
    assert_parse_error(
        "/r/a",
        "json",
        "r {\n  a = <<-EOT\n    {\n      \"é\": \"é\", \"k\": ‸@\n    }\n  EOT\n}\n",
    );
}

#[test]
fn an_indented_heredoc_indented_with_tabs() {
    assert_parse_error(
        "/a",
        "json",
        "a = <<-EOT\n\t\t{\n\t\t\t\"k\": ‸@\n\t\t}\n\tEOT\n",
    );
}

#[test]
fn a_blank_line_before_the_error_counts() {
    for marked in [
        "a = <<EOT\n{\n\n\n  \"k\": ‸@\n}\nEOT\n",
        "a = <<-EOT\n    {\n\n\n      \"k\": ‸@\n    }\n    EOT\n",
        "a = <<-EOT\n\n    {\"k\": ‸@}\n    EOT\n",
    ] {
        assert_parse_error("/a", "json", marked);
    }
}

#[test]
fn a_heredoc_as_a_list_item() {
    for marked in [
        "a = [\"x\", <<EOT\n{\n  \"k\": ‸@\n}\nEOT\n]\n",
        "a = [\"x\", <<-EOT\n    {\"k\": ‸@}\n    EOT\n]\n",
    ] {
        assert_parse_error("/a/1", "json", marked);
    }
}

#[test]
fn a_heredoc_as_an_object_member() {
    for marked in [
        "a = {\n  k = <<EOT\n{\n  \"k\": ‸@\n}\nEOT\n}\n",
        "a = {\n  k = <<-EOT\n    {\"k\": ‸@}\n    EOT\n}\n",
    ] {
        assert_parse_error("/a/k", "json", marked);
    }
}

#[test]
fn a_heredoc_in_parentheses() {
    for marked in [
        "a = (<<EOT\n{\n  \"k\": ‸@\n}\nEOT\n)\n",
        "a = ((<<-EOT\n    {\"k\": ‸@}\n    EOT\n))\n",
    ] {
        assert_parse_error("/a", "json", marked);
    }
}

#[test]
fn an_interpolation_or_escape_before_the_error_on_its_line() {
    for marked in [
        "a = <<EOT\n{\"v\": \"${var.x}\", \"k\": ‸@}\nEOT\n",
        "a = <<EOT\n{\"v\": \"${ var.x }\", \"k\": ‸@}\nEOT\n",
        "a = <<-EOT\n    {\"v\": \"${ var.x }\", \"k\": ‸@}\n    EOT\n",
        "a = <<EOT\n{\"v\": \"$${x} %%{y}\", \"k\": ‸@}\nEOT\n",
        "a = <<-EOT\n    {\"v\": \"$${x} %%{y}\", \"k\": ‸@}\n    EOT\n",
    ] {
        assert_parse_error("/a", "json", marked);
    }
}

/// A JSON string holds no line break, so the interpolation over several lines
/// is read inside a single-quoted YAML scalar.
#[test]
fn a_multi_line_interpolation_before_the_error() {
    for marked in [
        "a = <<EOT\nv: '${join(\",\", [\n  \"x\",\n])}'\nk: ‸@\nEOT\n",
        "a = <<-EOT\n    v: '${join(\",\", [\n      \"x\",\n      ])}'\n    k: ‸@\n    EOT\n",
        "a = <<-EOT\n    v: '${join(\",\", [\n  \"x\",\n])}'\n    k: ‸@\n    EOT\n",
        // On a line the interpolation runs on to, no indent is taken off.
        "a = <<-EOT\n    v: '${join(\",\", [\n      \"x\",\n      ])}' ‸@\n    EOT\n",
    ] {
        assert_parse_error("/a", "yaml", marked);
    }
}

/// A nested rule's own finding goes the same way as a parse error.
#[test]
fn a_nested_finding_in_a_heredoc_is_at_its_value() {
    for marked in [
        "a = <<EOT\n{\n  \"debug\": ‸true\n}\nEOT\n",
        "a = <<-EOT\n    {\n      \"v\": \"${ var.x }\",\n      \"debug\": ‸true\n    }\n    EOT\n",
    ] {
        assert_inside(
            "/a",
            "json",
            "{pointer: \"/debug\"}",
            "test.inline.inner",
            marked,
        );
    }
}
