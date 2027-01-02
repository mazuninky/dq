//! Human-readable console reporter.
//!
//! Scalars are written as their textual form; a string that is itself a
//! result keeps its line breaks. Arrays render one element per line, objects
//! `key: value` per line, a string there on one line. A collection nested in a
//! line is YAML flow (`{a: [1, '{{ .p }}']}`): a string in it is quoted
//! where YAML would not read it back as written. When `use_color` is `true`,
//! object keys are coloured cyan and the type tag (`null`, `bool`, ...) green;
//! the findings of `lint` and `check` are a line each, as compilers print them,
//! the severity alone coloured;
//! when `use_color` is `false`, no ANSI escapes are emitted under any
//! conditions, regardless of the surrounding TTY state.

use std::borrow::Cow;
use std::io::Write;

use dq_exec::{Diagnostic, Severity};

use super::{Findings, Reporter};

/// Console reporter.
///
/// What stdout is, is captured at construction: whether it takes colour (see
/// [`crate::output::resolve_color`]), and whether it is a terminal, which
/// decides how a string that is itself a result is written.
#[derive(Debug, Clone, Copy)]
pub struct ConsoleReporter {
    use_color: bool,
    exact_strings: bool,
}

impl ConsoleReporter {
    /// Build a reporter for a terminal, choosing whether it emits ANSI
    /// escapes. A string that is a result keeps its line feeds and tabs;
    /// any other control character in it is escaped.
    #[must_use]
    pub fn new(use_color: bool) -> Self {
        Self {
            use_color,
            exact_strings: false,
        }
    }

    /// Whether a string that is a result is written as it is, no character
    /// of it escaped: for an output that is no terminal, where a file's
    /// certificate or script has to arrive intact.
    #[must_use]
    pub fn with_exact_strings(mut self, exact: bool) -> Self {
        self.exact_strings = exact;
        self
    }

    /// `value`, one result, and a line break: a collection on one line.
    fn write_result(self, value: &dq_core::Value, w: &mut dyn Write) -> std::io::Result<()> {
        match value {
            dq_core::Value::String(s) if self.exact_strings => w.write_all(s.as_bytes())?,
            dq_core::Value::String(s) => {
                w.write_all(escape_control_but(s, &['\n', '\t']).as_bytes())?;
            }
            other => write_flow(other, w, self.use_color)?,
        }
        w.write_all(b"\n")
    }

    /// `value`, the one result there is: a collection as a row for each of
    /// its members.
    fn write_top(self, value: &dq_core::Value, w: &mut dyn Write) -> std::io::Result<()> {
        match value {
            dq_core::Value::Array(items) => {
                for item in items {
                    write_inline(item, w, self.use_color)?;
                    w.write_all(b"\n")?;
                }
                Ok(())
            }
            dq_core::Value::Map(map) => {
                for (k, v) in map {
                    let safe_key = escape_control(k);
                    if self.use_color {
                        write!(w, "\x1b[36m{safe_key}\x1b[0m: ")?;
                    } else {
                        write!(w, "{safe_key}: ")?;
                    }
                    write_inline(v, w, self.use_color)?;
                    w.write_all(b"\n")?;
                }
                Ok(())
            }
            scalar => self.write_result(scalar, w),
        }
    }

    /// `finding` as `PATH:LINE:COL: SEVERITY: MESSAGE [RULE]`, from the
    /// severity on when it is about no file. One line whatever its texts hold,
    /// for `grep` and for a CI that reads the log.
    fn write_finding(self, finding: &Diagnostic, w: &mut dyn Write) -> std::io::Result<()> {
        let path = finding.file.as_ref().map(|path| path.as_str());
        if let Some(path) = path.filter(|path| !path.is_empty()) {
            let (line, col) = (finding.line, finding.col);
            write!(w, "{}:{line}:{col}: ", escape_control(path))?;
        }
        let severity = finding.severity.as_str();
        if self.use_color {
            write!(w, "{}{severity}\x1b[0m", severity_color(finding.severity))?;
        } else {
            w.write_all(severity.as_bytes())?;
        }
        let message = escape_control(&finding.message);
        writeln!(w, ": {message} [{}]", escape_control(&finding.rule_id))
    }
}

fn severity_color(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "\x1b[31m",
        Severity::Warn => "\x1b[33m",
        Severity::Info => "\x1b[36m",
    }
}

impl Reporter for ConsoleReporter {
    fn report(&self, value: &serde_json::Value, w: &mut dyn Write) -> anyhow::Result<()> {
        self.write_top(&dq_core::Value::from_serde_json(value), w)?;
        Ok(())
    }

    /// A line per finding (`references` are left to the data formats), and one
    /// that says so when there is none.
    fn report_findings(&self, findings: Findings, w: &mut dyn Write) -> anyhow::Result<()> {
        for finding in &findings.diagnostics {
            self.write_finding(finding, w)?;
        }
        if findings.diagnostics.is_empty() {
            let none = if findings.nothing_checked {
                "nothing checked"
            } else {
                "no findings"
            };
            writeln!(w, "{none}")?;
        }
        Ok(())
    }

    /// Renders `value` itself, not its JSON form: a NaN or an infinity
    /// (`.nan`, `.inf`) is told apart from the string `".nan"`, which a
    /// collection quotes.
    fn report_value(&self, value: &dq_core::Value, w: &mut dyn Write) -> anyhow::Result<()> {
        self.write_top(value, w)?;
        Ok(())
    }

    /// One result after the other, a string among them as
    /// [`ConsoleReporter::report_value`] writes one.
    fn report_results(
        &self,
        results: Vec<dq_core::Value>,
        w: &mut dyn Write,
    ) -> anyhow::Result<()> {
        for result in &results {
            self.write_result(result, w)?;
        }
        Ok(())
    }
}

/// Escape every control character in `s` — C0 (`< 0x20`, including
/// `\n`/`\t`/`\r`/`\x1b`), DEL (`0x7f`) and C1 (U+0080–U+009F, including
/// U+009B CSI and U+0085 NEL) — as `\xNN`.
///
/// `NN` is the character's code point in two lowercase hex digits, the way
/// YAML and Python read `\xNN` and the way dq's YAML writer spells these
/// characters: U+009B prints as `\x9b`, although its UTF-8 bytes are
/// `c2 9b`. A C1 control is escaped for the same reason as ESC: U+009B
/// starts a terminal control sequence on its own.
///
/// The invisible direction controls (U+061C ALM, U+200E LRM, U+200F RLM, U+202A–U+202E
/// embeddings and overrides, U+2066–U+2069 isolates — the characters of
/// Trojan Source) and the separators U+2028 / U+2029 print as `\uNNNN`, four
/// lowercase hex digits, as a YAML double-quoted string reads them
/// (`\u202e`): they reorder or break the line a terminal shows while being
/// invisible themselves.
///
/// Returns the borrowed input when no escaping is needed. Otherwise
/// allocates a new `String`. Every other character, non-ASCII included
/// (é, NBSP, emoji), is copied whole: the walk is over chars, not bytes,
/// so a multi-byte character next to an escaped control stays intact.
pub(crate) fn escape_control(s: &str) -> Cow<'_, str> {
    escape_control_but(s, &[])
}

/// [`escape_control`], the characters of `kept` left as they are.
fn escape_control_but<'a>(s: &'a str, kept: &[char]) -> Cow<'a, str> {
    let escaped = |c: char| !kept.contains(&c) && (is_escaped_control(c) || is_invisible_layout(c));
    if !s.chars().any(escaped) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match escaped_char(c).filter(|_| escaped(c)) {
            Some(escape) => out.push_str(&escape),
            None => out.push(c),
        }
    }
    Cow::Owned(out)
}

/// What [`escape_control`] prints for `c`, in ASCII; `None` for a character
/// it prints as it is.
pub(crate) fn escaped_char(c: char) -> Option<String> {
    if is_escaped_control(c) {
        Some(format!("\\x{:02x}", u32::from(c)))
    } else if is_invisible_layout(c) {
        Some(format!("\\u{:04x}", u32::from(c)))
    } else {
        None
    }
}

/// A C0 control, DEL or a C1 control: Unicode's `Cc` category, the set
/// `char::is_control` tests, spelled out so the ranges are visible.
fn is_escaped_control(c: char) -> bool {
    matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}')
}

/// A bidi control that changes the order a terminal shows text in (ALM,
/// LRM, RLM, the embeddings, overrides and isolates) or a line / paragraph
/// separator.
fn is_invisible_layout(c: char) -> bool {
    matches!(
        c,
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}'
    )
}

/// A number as the console prints it: `.nan`, `.inf`, `-.inf`; an integer
/// as its literal, a float as dq's YAML writer spells it (`3.0`,
/// `1.0e+300`, `1.0e+400`), so `get` and `-F yaml` agree — not
/// serde_json's `1e+300`.
fn number_text(v: &dq_core::Value) -> String {
    if let Some(spelling) = v.non_finite_spelling() {
        return spelling.to_owned();
    }
    let literal = match v.to_serde_json() {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => return s,
        other => return other.to_string(),
    };
    dq_core::Value::from_number_literal(&literal)
        .as_ref()
        .and_then(dq_core::parsers::yaml_float_text)
        .unwrap_or(literal)
}

/// `value`, an item of a list on a line of its own or a member after
/// `key: `: a string as it is (with controls escaped), a collection as YAML
/// flow ([`write_flow`]).
fn write_inline(value: &dq_core::Value, w: &mut dyn Write, use_color: bool) -> std::io::Result<()> {
    match value {
        dq_core::Value::String(s) => w.write_all(escape_control(s).as_bytes()),
        other => write_flow(other, w, use_color),
    }
}

/// `value` inside a collection, as YAML flow: a string is quoted where a
/// plain scalar would not read back as it (`'{{ .p }}'`, `'a #b'`, `'on'`).
fn write_flow(value: &dq_core::Value, w: &mut dyn Write, use_color: bool) -> std::io::Result<()> {
    match value {
        dq_core::Value::Null => {
            if use_color {
                w.write_all(b"\x1b[32mnull\x1b[0m")
            } else {
                w.write_all(b"null")
            }
        }
        dq_core::Value::Bool(b) => write!(w, "{b}"),
        dq_core::Value::Int(_)
        | dq_core::Value::BigInt(_)
        | dq_core::Value::Float(_)
        | dq_core::Value::BigFloat(_) => w.write_all(number_text(value).as_bytes()),
        dq_core::Value::String(s) => w.write_all(flow_string(s).as_bytes()),
        dq_core::Value::Array(items) => {
            // Inline arrays compactly so a `key: [...]` row stays on one line.
            w.write_all(b"[")?;
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    w.write_all(b", ")?;
                }
                write_flow(item, w, use_color)?;
            }
            w.write_all(b"]")
        }
        dq_core::Value::Map(map) => {
            w.write_all(b"{")?;
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    w.write_all(b", ")?;
                }
                w.write_all(flow_string(k).as_bytes())?;
                w.write_all(b": ")?;
                write_flow(v, w, use_color)?;
            }
            w.write_all(b"}")
        }
    }
}

/// A string inside a collection: as dq's YAML writer spells it in flow
/// ([`dq_core::parsers::yaml_flow_string`]), or — when it holds a
/// character the console never prints raw ([`escape_control`]) — a
/// double-quoted scalar with that character escaped, which reads back as
/// the same string.
fn flow_string(s: &str) -> String {
    if !s
        .chars()
        .any(|c| is_escaped_control(c) || is_invisible_layout(c))
    {
        return dq_core::parsers::yaml_flow_string(s);
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c => match escaped_char(c) {
                Some(escape) => out.push_str(&escape),
                None => out.push(c),
            },
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(file: Option<&str>, message: &str, severity: Severity, rule: &str) -> Diagnostic {
        Diagnostic {
            rule_id: rule.to_owned(),
            severity,
            message: message.to_owned(),
            file: file.map(Into::into),
            line: 12,
            col: 5,
            references: vec!["https://a".to_owned()],
        }
    }

    fn findings(diagnostics: Vec<Diagnostic>, nothing_checked: bool, use_color: bool) -> String {
        let findings = Findings {
            diagnostics,
            nothing_checked,
            ..Findings::default()
        };
        let mut out = Vec::new();
        ConsoleReporter::new(use_color)
            .report_findings(findings, &mut out)
            .expect("report");
        String::from_utf8(out).expect("utf-8")
    }

    #[test]
    fn a_finding_is_a_line() {
        let (api, text) = (Some("jobs/api.hcl"), "port 443 needs a reason");
        let list = vec![
            finding(api, text, Severity::Error, "org.no-low-ports"),
            finding(None, "no file", Severity::Warn, "b"),
            finding(Some(""), "a path of no letters", Severity::Info, "c"),
        ];
        assert_eq!(
            findings(list.clone(), false, false),
            "jobs/api.hcl:12:5: error: port 443 needs a reason [org.no-low-ports]\n\
             warn: no file [b]\ninfo: a path of no letters [c]\n"
        );
        assert_eq!(
            findings(list, false, true),
            "jobs/api.hcl:12:5: \x1b[31merror\x1b[0m: port 443 needs a reason \
             [org.no-low-ports]\n\x1b[33mwarn\x1b[0m: no file [b]\n\
             \x1b[36minfo\x1b[0m: a path of no letters [c]\n"
        );
    }

    #[test]
    fn a_finding_stays_on_its_line_whatever_it_holds() {
        let message = "x\r\ny\u{2028}\u{61c}\u{1b}[2Kz";
        let list = vec![finding(Some("a\nb"), message, Severity::Info, "r\n1")];
        assert_eq!(
            findings(list, false, false),
            "a\\x0ab:12:5: info: x\\x0d\\x0ay\\u2028\\u061c\\x1b[2Kz [r\\x0a1]\n"
        );
    }

    #[test]
    fn no_finding_is_said_in_words() {
        assert_eq!(findings(Vec::new(), false, true), "no findings\n");
        assert_eq!(findings(Vec::new(), true, true), "nothing checked\n");
    }

    #[test]
    fn a_document_with_diagnostics_prints_as_the_document_it_is() {
        assert_eq!(
            render(
                &serde_json::json!({ "diagnostics": [{ "message": "m" }] }),
                false
            ),
            "diagnostics: [{message: m}]\n"
        );
    }

    #[test]
    fn report_value_spells_non_finite_floats_the_yaml_way() {
        let mut map = dq_core::Map::new();
        map.insert("t".to_owned(), dq_core::Value::BigFloat("+inf".to_owned()));
        map.insert("y".to_owned(), dq_core::Value::BigFloat(".NaN".to_owned()));
        let value = dq_core::Value::Array(vec![
            dq_core::Value::Float(f64::NAN),
            dq_core::Value::Float(f64::INFINITY),
            dq_core::Value::Array(vec![dq_core::Value::Float(f64::NEG_INFINITY)]),
            dq_core::Value::Map(map),
            dq_core::Value::Float(1.5),
        ]);
        let mut buf: Vec<u8> = Vec::new();
        ConsoleReporter::new(false)
            .report_value(&value, &mut buf)
            .unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            ".nan\n.inf\n[-.inf]\n{t: .inf, 'y': .nan}\n1.5\n"
        );
    }

    #[test]
    fn report_value_spells_floats_as_the_yaml_writer_does() {
        let value = dq_core::Value::Array(vec![
            dq_core::Value::Float(1e300),
            dq_core::Value::Float(3.0),
            dq_core::Value::Float(1e-7),
            dq_core::Value::BigFloat("1e400".to_owned()),
            dq_core::Value::BigInt("18446744073709551617".to_owned()),
            dq_core::Value::Int(7),
        ]);
        let mut buf: Vec<u8> = Vec::new();
        ConsoleReporter::new(false)
            .report_value(&value, &mut buf)
            .unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "1.0e+300\n3.0\n1.0e-7\n1.0e+400\n18446744073709551617\n7\n"
        );
    }

    fn render(value: &serde_json::Value, use_color: bool) -> String {
        let reporter = ConsoleReporter::new(use_color);
        let mut buf: Vec<u8> = Vec::new();
        reporter.report(value, &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn a_string_among_results_is_written_as_one_alone() {
        let text = "a\n\tb\r\u{1b}";
        let results = || {
            vec![
                dq_core::Value::String(text.to_owned()),
                dq_core::Value::Array(vec![dq_core::Value::String(text.to_owned())]),
                dq_core::Value::Null,
            ]
        };
        let terminal = ConsoleReporter::new(false);
        for (reporter, shown) in [
            (terminal, "a\n\tb\\x0d\\x1b"),
            (terminal.with_exact_strings(true), text),
        ] {
            let mut buf: Vec<u8> = Vec::new();
            reporter.report_results(results(), &mut buf).unwrap();
            assert_eq!(
                String::from_utf8(buf).unwrap(),
                format!("{shown}\n[\"a\\x0a\\x09b\\x0d\\x1b\"]\nnull\n")
            );
            let mut buf: Vec<u8> = Vec::new();
            reporter.report_value(&results()[0], &mut buf).unwrap();
            assert_eq!(String::from_utf8(buf).unwrap(), format!("{shown}\n"));
        }
    }

    #[test]
    fn renders_scalar_without_color() {
        let out = render(&serde_json::json!("hello"), false);
        assert_eq!(out, "hello\n");
        assert!(!out.contains("\x1b["), "no ANSI when use_color = false");
    }

    #[test]
    fn renders_object_one_per_line_no_color() {
        let out = render(&serde_json::json!({"a": 1, "b": "x"}), false);
        // serde_json::Value uses BTreeMap by default unless preserve_order is on;
        // dq-cli enables preserve_order, so "a" comes first.
        assert_eq!(out, "a: 1\nb: x\n");
        assert!(!out.contains("\x1b["));
    }

    #[test]
    fn renders_object_with_ansi_when_color_on() {
        let out = render(&serde_json::json!({"a": 1}), true);
        assert!(out.contains("\x1b[36m"), "expected cyan key, got: {out:?}");
    }

    #[test]
    fn strings_inside_a_collection_are_flow_yaml() {
        let out = render(
            &serde_json::json!({"a": {"name": "{{ .p }}", "b": ["x", "{y}", "on", "a #b"]}}),
            false,
        );
        assert_eq!(out, "a: {name: '{{ .p }}', b: [x, '{y}', 'on', 'a #b']}\n");
        // Outside a collection a string prints as it is.
        assert_eq!(render(&serde_json::json!("{{ .p }}"), false), "{{ .p }}\n");
        assert_eq!(
            render(&serde_json::json!({"a": "{{ .p }}"}), false),
            "a: {{ .p }}\n"
        );
    }

    #[test]
    fn a_collection_prints_as_flow_yaml_that_reads_back_as_the_same_value() {
        use dq_core::Format as _;
        for text in [
            "{{ .p }}",
            "{a}",
            "[b",
            "x]",
            "a,b",
            "#c",
            "a #b",
            "- x",
            "? x",
            ": x",
            "a: b",
            "a:",
            "!x",
            "&a",
            "*a",
            "|",
            ">",
            "%x",
            "@x",
            "`x",
            "'q",
            "\"q",
            "",
            "~",
            "null",
            "true",
            "on",
            "y",
            "1e3",
            "0x1F",
            ".inf",
            "1",
            "a\nb",
            "\u{1b}[31m",
            "a\u{202e}b",
            "é",
        ] {
            let value = serde_json::json!([text, {text: text}]);
            let out = render(&serde_json::json!({ "k": value }), false);
            let flow = out
                .strip_prefix("k: ")
                .and_then(|s| s.strip_suffix('\n'))
                .unwrap_or_else(|| panic!("{text:?}: {out:?}"));
            assert!(
                !flow.contains(['\u{1b}', '\u{202e}', '\n']),
                "{text:?}: {flow:?}"
            );
            let read = dq_core::parsers::Yaml
                .parse(flow.as_bytes())
                .unwrap_or_else(|err| panic!("{text:?} as {flow:?}: {err}"));
            assert_eq!(
                read.value(),
                &dq_core::Value::from_serde_json(&value),
                "{text:?} as {flow:?}"
            );
        }
    }

    #[test]
    fn renders_array_one_per_line() {
        let out = render(&serde_json::json!(["a", "b"]), false);
        assert_eq!(out, "a\nb\n");
    }

    #[test]
    fn escape_control_passes_through_clean_strings() {
        let s = "hello world";
        match escape_control(s) {
            Cow::Borrowed(b) => assert_eq!(b, "hello world"),
            Cow::Owned(_) => panic!("clean string must be borrowed"),
        }
    }

    #[test]
    fn escape_control_escapes_ansi_csi() {
        // ESC ([1B) starts CSI sequences; this would otherwise colour the terminal.
        let s = "\x1b[31mfake error\x1b[0m";
        let escaped = escape_control(s).into_owned();
        assert!(
            !escaped.contains('\x1b'),
            "ESC must be escaped: {escaped:?}"
        );
        assert!(escaped.contains("\\x1b"));
    }

    #[test]
    fn escape_control_escapes_newlines_and_tabs_in_data() {
        let s = "a\nb\tc\rd";
        let escaped = escape_control(s).into_owned();
        assert_eq!(escaped, "a\\x0ab\\x09c\\x0dd");
    }

    #[test]
    fn escape_control_keeps_multi_byte_characters_whole() {
        assert_eq!(
            escape_control("é\u{1}ж\u{7f}🦀").into_owned(),
            "é\\x01ж\\x7f🦀"
        );
    }

    #[test]
    fn escape_control_escapes_c1_controls_by_code_point() {
        assert_eq!(
            escape_control("\u{80}a\u{85}\u{9b}31m\u{9f}").into_owned(),
            "\\x80a\\x85\\x9b31m\\x9f"
        );
    }

    #[test]
    fn escape_control_escapes_direction_controls_as_u_escapes() {
        assert_eq!(
            escape_control("a\u{202e}b\u{2066}c\u{2028}\u{1b}").into_owned(),
            "a\\u202eb\\u2066c\\u2028\\x1b"
        );
        let near = "\u{200d}\u{2065}\u{206a}\u{202f}";
        assert!(matches!(escape_control(near), Cow::Borrowed(b) if b == near));
    }

    #[test]
    fn escape_control_borrows_non_control_non_ascii() {
        // U+00A0 (NBSP) is the first character after the C1 block.
        let s = "é\u{a0}ж🦀";
        assert!(matches!(escape_control(s), Cow::Borrowed(b) if b == s));
    }

    #[test]
    fn is_escaped_control_matches_char_is_control() {
        for c in ('\u{0}'..='\u{2ff}').chain(['\u{feff}', '\u{2028}']) {
            assert_eq!(is_escaped_control(c), c.is_control(), "{c:?}");
        }
    }

    #[test]
    fn renders_value_with_ansi_escape_sanitizes_to_terminal() {
        let out = render(&serde_json::json!("\x1b[31mfake\x1b[0m"), false);
        // Output must NOT contain the raw ESC byte.
        assert!(!out.contains('\x1b'), "raw ESC leaked into output: {out:?}");
        assert!(out.contains("\\x1b"));
    }

    #[test]
    fn renders_object_key_with_control_byte_is_sanitized() {
        let mut obj = serde_json::Map::new();
        obj.insert("ev\x1bil".to_owned(), serde_json::json!("ok"));
        let out = render(&serde_json::Value::Object(obj), false);
        assert!(!out.contains('\x1b'), "raw ESC leaked into key: {out:?}");
        assert!(out.contains("ev\\x1bil"));
    }
}
