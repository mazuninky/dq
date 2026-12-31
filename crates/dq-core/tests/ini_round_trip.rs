//! What the INI writer writes reads back as the value it was given, or the
//! writer refuses the value.
//!
//! `.properties` has escapes and holds any value. It has no form for an empty
//! key, nor for a key or a section name with blanks at its ends: the reader
//! takes those off, escaped or not. These may be refused; everything else is
//! written.
//!
//! INI has no escapes. A value stands as it is, on several lines if it has
//! them, or, on one line, in quotes; one that neither can hold, and a name
//! with a character that ends it or makes the line another one, may be refused
//! too. Every line that is not empty and begins no key and no section is
//! indented, or another reader would take it for a key.

use camino::Utf8Path;
use dq_core::{Document, Format, FormatTag, Value};
use pretty_assertions::assert_eq;
use proptest::prelude::*;

type Sections = Vec<(String, Vec<(String, String)>)>;

fn ini() -> &'static dyn Format {
    dq_core::by_name("ini").expect("ini format must be registered")
}

fn properties() -> &'static dyn Format {
    dq_core::detect(Utf8Path::new("app.properties")).expect("a format for .properties")
}

fn one(section: &str, key: &str, value: &str) -> Sections {
    vec![(section.to_owned(), vec![(key.to_owned(), value.to_owned())])]
}

fn value_of(sections: &Sections) -> Value {
    Value::Map(
        sections
            .iter()
            .map(|(name, keys)| {
                let keys = keys
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect();
                (name.clone(), Value::Map(keys))
            })
            .collect(),
    )
}

/// `.properties` has a form for all of `sections`.
fn has_an_escaped_form(sections: &Sections) -> bool {
    let bare = |name: &str| name.trim() == name;
    sections
        .iter()
        .all(|(name, keys)| bare(name) && keys.iter().all(|(key, _)| !key.is_empty() && bare(key)))
}

/// INI has a form for all of `sections`.
fn has_a_form(sections: &Sections) -> bool {
    let names_fit = sections.iter().all(|(name, keys)| {
        !name.contains([']', '\n', '\r'])
            && keys.iter().enumerate().all(|(at, (key, _))| {
                // At the top of a file it is a byte order mark.
                let mark = name.is_empty() && at == 0 && key.starts_with('\u{feff}');
                !key.contains(['=', ':', '\n', '\r']) && !key.starts_with(['[', ';', '#']) && !mark
            })
    });
    has_an_escaped_form(sections)
        && names_fit
        && sections
            .iter()
            .flat_map(|(_, keys)| keys)
            .all(|(_, value)| ini_form(value).is_some())
}

fn write(value: &Value) -> dq_core::Result<String> {
    write_as(ini(), value)
}

fn write_as(format: &dyn Format, value: &Value) -> dq_core::Result<String> {
    let doc = Document::value_only(value.clone(), FormatTag::Ini);
    let mut out = Vec::new();
    format.write(&doc, &mut out)?;
    Ok(String::from_utf8(out).expect("UTF-8"))
}

/// What is wrong with the way `sections` are written; `None` when they read
/// back as they are, or are refused where they may be, as INI and as
/// `.properties`.
fn fault(sections: &Sections) -> Option<String> {
    fault_as(ini(), has_a_form(sections), sections).or_else(|| {
        fault_as(properties(), has_an_escaped_form(sections), sections)
            .map(|fault| format!(".properties: {fault}"))
    })
}

fn fault_as(format: &dyn Format, has_a_form: bool, sections: &Sections) -> Option<String> {
    let value = value_of(sections);
    let text = match write_as(format, &value) {
        Ok(text) => text,
        Err(_) if !has_a_form => return None,
        Err(err) => return Some(format!("{sections:?} is refused: {err}")),
    };
    match format.parse(text.as_bytes()) {
        Ok(doc) if *doc.value() == value => (format.extensions() == ini().extensions()
            && !lines_are_indented(sections, &text))
        .then(|| format!("{sections:?} is written {text:?}, with a line not indented")),
        Ok(doc) => Some(format!(
            "{sections:?} is written {text:?}, read as {}",
            doc.value().to_serde_json()
        )),
        Err(err) => Some(format!("{sections:?} is written {text:?}: {err}")),
    }
}

/// Of the lines of `text`, only those of the headers and the keys of
/// `sections` are neither empty nor indented.
fn lines_are_indented(sections: &Sections, text: &str) -> bool {
    let headers = sections.iter().filter(|(name, _)| !name.is_empty()).count();
    let keys: usize = sections.iter().map(|(_, keys)| keys.len()).sum();
    let begins_one = |line: &&str| !line.is_empty() && !line.starts_with([' ', '\t']);
    text.split(['\n', '\r']).filter(begins_one).count() == headers + keys
}

/// Each of these as a value, a key and a section name, and as the first key
/// of the file.
#[test]
fn what_is_written_as_ini_reads_back_as_the_same_value() {
    let texts = [
        "",
        " ",
        " \t ",
        "a=b",
        "=b",
        "a:b",
        ":b",
        "#a",
        "a #b",
        ";a",
        "a ;b",
        "[a",
        "[a]",
        "a]",
        "a]b",
        "a[b",
        "\\",
        "a\\",
        "a\\\\",
        "\\n",
        "a\\=b",
        "\"",
        "'",
        "\"a\"",
        "'a'",
        "'a",
        "it's",
        "a\"b",
        "\"a' b",
        "\"a\" b",
        "\"a\" 'b'",
        "\"a\"b\"",
        "\"\"",
        "\"a\"\nb",
        "\"a\nb\"\nc",
        "\"a\nb\" c",
        " a",
        "a ",
        "\ta\t",
        " \"a\" ",
        "a\tb",
        "\n",
        "a\nb",
        "a\n",
        "\na",
        "a\n[s]\nk=1",
        "\na\nb=c",
        "a\n\nb",
        "\n\na",
        "a\n b",
        "a \nb",
        "a\n\tb",
        "a\n#b",
        "#a\nb",
        "a\n;b\nc",
        "a\n\n",
        "a\n ",
        "a\n \nb",
        "a\\\nb",
        "'a\nb'",
        "a\n\"b",
        "a\n\u{a0}b",
        "a\n\u{feff}b",
        "a\rb",
        "a\r\nb",
        "a\r",
        "\0",
        "a\0b",
        "\u{1}\u{7}\u{8}\u{b}\u{c}\u{1b}\u{1f}\u{7f}",
        "x\u{b}y",
        "a\u{85}b",
        "\u{85}a",
        "a\u{2028}b",
        "a\u{2028}",
        "\u{a0}a",
        "ключ é 中文 😀",
        "\u{feff}",
        "\u{feff}a",
        "\\x0041",
        "a = b",
        "a, b; c",
    ];
    let mut faults = Vec::new();
    for text in texts {
        faults.extend(
            [
                one("s", "k", text),
                one("s", text, "v"),
                one("", text, "v"),
                one(text, "k", "v"),
            ]
            .iter()
            .filter_map(fault),
        );
        // With neighbours below, which an open quote or a `\` would take in.
        faults.extend(fault(&vec![
            (
                "s".to_owned(),
                vec![
                    ("k".to_owned(), text.to_owned()),
                    ("l".to_owned(), "1".to_owned()),
                ],
            ),
            ("t".to_owned(), vec![]),
        ]));
    }
    assert!(
        faults.is_empty(),
        "{} faults:\n{}",
        faults.len(),
        faults.join("\n")
    );
}

/// Every line of `value` can be a line of the file: none has blanks around
/// it, which the reader would take off, none after the first, which stands
/// behind the `=`, begins as a comment, and the last is not empty; nor has the
/// value, one line, the quotes the reader would take off.
fn is_written_in_lines(value: &str) -> bool {
    let bare = |line: &str| line.trim() == line;
    let comment = |line: &str| line.starts_with([';', '#']);
    let quoted = |quote: char| {
        let inside = value
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote));
        inside.is_some_and(|inside| !inside.contains([quote, '\n']))
    };
    !quoted('"')
        && !quoted('\'')
        && value.split('\n').all(bare)
        && !value.split('\n').skip(1).any(comment)
        && !value.ends_with('\n')
}

/// `value` as INI spells it, if it can: in lines, or else, one line, in quotes.
fn ini_form(value: &str) -> Option<String> {
    if value.contains('\r') {
        return None;
    }
    if !is_written_in_lines(value) {
        if value.contains('\n') {
            return None;
        }
        let quote = ['"', '\''].into_iter().find(|&q| !value.contains(q))?;
        return Some(format!("{quote}{value}{quote}"));
    }
    let mut lines = value.split('\n');
    let first = lines.next().unwrap_or_default().to_owned();
    Some(lines.fold(first, |text, line| match line {
        "" => text + "\n",
        line => text + "\n    " + line,
    }))
}

/// `text` with no more escaped than a `\`, a tab and a line feed.
fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

/// The file of `sections`, each name and each value spelled by its function;
/// `None` when a value has no spelling.
fn file_of(
    sections: &Sections,
    name_form: impl Fn(&str) -> String,
    value_form: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let mut out = String::new();
    // The keys of no section stand above the first header.
    let (anonymous, named): (Vec<_>, Vec<_>) =
        sections.iter().partition(|(name, _)| name.is_empty());
    for (name, keys) in anonymous.into_iter().chain(named) {
        if !out.is_empty() && !keys.is_empty() {
            out.push('\n');
        }
        if !name.is_empty() {
            out.push_str(&format!("[{}]\n", name_form(name)));
        }
        for (key, value) in keys {
            out.push_str(&format!("{}={}\n", name_form(key), value_form(value)?));
        }
    }
    Some(out)
}

fn plain_ini(sections: &Sections) -> Option<String> {
    file_of(sections, str::to_owned, ini_form)
}

fn plain_properties(sections: &Sections) -> Option<String> {
    file_of(sections, escaped, |value| Some(escaped(value)))
}

#[test]
fn text_that_needs_no_quotes_and_no_escapes_is_written_as_it_is() {
    for (sections, text) in [
        (
            one("s", "k", "http://h:1/?a=b#c"),
            "[s]\nk=http://h:1/?a=b#c\n",
        ),
        (one("s", "k", "a ; b # c"), "[s]\nk=a ; b # c\n"),
        (one("s", "k", "it's \"so\""), "[s]\nk=it's \"so\"\n"),
        (one("s", "k", "\"C:\\a b\" --c"), "[s]\nk=\"C:\\a b\" --c\n"),
        (one("s", "k", "\"a\" 'b'"), "[s]\nk=\"a\" 'b'\n"),
        (one("s", "k", "'tis"), "[s]\nk='tis\n"),
        (one("s", "k", "\""), "[s]\nk=\"\n"),
        (one("s", "k", "\"a' b"), "[s]\nk=\"a' b\n"),
        (one("s", "k", "[a] = b]"), "[s]\nk=[a] = b]\n"),
        (one("s", "k", "C:\\dir"), "[s]\nk=C:\\dir\n"),
        (one("s", "k", "a\nb\tc"), "[s]\nk=a\n    b\tc\n"),
        (one("a\\n", "\\(\\", "1"), "[a\\n]\n\\(\\=1\n"),
        (one("s", "k", ""), "[s]\nk=\n"),
        (one("a=b;c#d:[e 'f'", "k", "1"), "[a=b;c#d:[e 'f']\nk=1\n"),
        (one("", "a b#;]['\"c", "1"), "a b#;]['\"c=1\n"),
        (one("", "ключ", "é 中文 😀"), "ключ=é 中文 😀\n"),
        // Keys of no section go first, sections are apart by a blank line.
        (
            [one("s", "a", "1"), one("t", "b", "2"), one("", "c", "3")].concat(),
            "c=3\n\n[s]\na=1\n\n[t]\nb=2\n",
        ),
        // Without keys: the header.
        (
            vec![("s".to_owned(), vec![]), ("t".to_owned(), vec![])],
            "[s]\n[t]\n",
        ),
    ] {
        assert_eq!(write(&value_of(&sections)).expect("written"), text);
        assert_eq!(plain_ini(&sections).as_deref(), Some(text));
    }
}

/// The first line behind the `=`, the others behind four blanks, an empty one
/// without any.
#[test]
fn an_ini_value_of_several_lines_is_written_as_several() {
    for (value, text) in [
        ("\npytest\ncoverage>=7", "k=\n    pytest\n    coverage>=7\n"),
        ("a\nb", "k=a\n    b\n"),
        ("a\nb=c\n[d]\ne: f", "k=a\n    b=c\n    [d]\n    e: f\n"),
        // Nothing but the first line is read for a quote.
        ("a\n\"b\"\n'c", "k=a\n    \"b\"\n    'c\n"),
        ("a\nb # c ; d", "k=a\n    b # c ; d\n"),
        ("a\\\nb", "k=a\\\n    b\n"),
        // Behind the `=` nothing begins a comment.
        ("#a\nb", "k=#a\n    b\n"),
        (";a\nb", "k=;a\n    b\n"),
        // Quotes around a part of the value, or several lines, are characters
        // of it.
        ("\"a\nb\"", "k=\"a\n    b\"\n"),
        ("'a\nb", "k='a\n    b\n"),
        ("\"a\"\nb", "k=\"a\"\n    b\n"),
        ("\"a\" b\n'c'", "k=\"a\" b\n    'c'\n"),
        // Blank lines inside, one at the start.
        ("a\n\nb", "k=a\n\n    b\n"),
        ("a\n\n\nb", "k=a\n\n\n    b\n"),
        ("\n\na", "k=\n\n    a\n"),
    ] {
        let sections = one("", "k", value);
        assert_eq!(
            write(&value_of(&sections)).expect("written"),
            text,
            "{value:?}"
        );
        assert_eq!(fault(&sections), None);
    }
}

/// One line that would not read back as it stands goes in quotes.
#[test]
fn an_ini_value_that_would_not_read_back_is_written_in_quotes() {
    for (value, text) in [
        // Outer blanks.
        (" a ", "k=\" a \"\n"),
        ("\ta", "k=\"\ta\"\n"),
        // Quotes around it, and the other kind around these.
        ("\"a\"", "k='\"a\"'\n"),
        ("'a'", "k=\"'a'\"\n"),
        ("\"\"", "k='\"\"'\n"),
        // A `\` escapes nothing there.
        ("a\\ ", "k=\"a\\ \"\n"),
        (" a\\", "k=\" a\\\"\n"),
    ] {
        let sections = one("", "k", value);
        assert_eq!(
            write(&value_of(&sections)).expect("written"),
            text,
            "{value:?}"
        );
        assert_eq!(fault(&sections), None);
    }
}

/// With both kinds of quotes in it a value may still stand as it is; where it
/// cannot, and for what no quotes hold, there is no spelling.
#[test]
fn what_ini_has_no_spelling_for_is_refused() {
    for value in ["it's \"so\"", "a\n\"b\" 'c'"] {
        assert_eq!(fault(&one("s", "k", value)), None);
        assert!(write(&value_of(&one("s", "k", value))).is_ok(), "{value:?}");
    }
    for sections in [
        one("s", "k", "\"a'b\""),
        one("s", "k", " \"a' b"),
        one("s", "k", " \"a' "),
        one("s", "k", "a\n#\"b'"),
        // Several lines go in no quotes: one with outer blanks, a comment, a
        // line break at the end, a CRLF.
        one("s", "k", " a\nb"),
        one("s", "k", "a\n b"),
        one("s", "k", "a \nb"),
        one("s", "k", "a\n\tb"),
        one("s", "k", "a\n \nb"),
        one("s", "k", "a\nb "),
        one("s", "k", "a\n#b"),
        one("s", "k", "a\n;b\nc"),
        one("s", "k", "a\n"),
        one("s", "k", "a\nb\n"),
        one("s", "k", "\n"),
        one("s", "k", "a\r\nb"),
        one("s", "k", "a\rb"),
        one("s", "k", "a\r"),
        one("s", "k", "a\n\rb"),
        one("s", "a=b", "1"),
        one("s", "a:b", "1"),
        one("s", "a\nb", "1"),
        one("s", "a\rb", "1"),
        one("s", "[a", "1"),
        one("s", "#a", "1"),
        one("s", ";a", "1"),
        one("", "\u{feff}a", "1"),
        one("a]b", "k", "1"),
        one("a\nb", "k", "1"),
    ] {
        let value = value_of(&sections);
        assert!(!has_a_form(&sections), "{sections:?}");
        match write(&value) {
            Err(dq_core::Error::EditRejected { .. }) => {}
            other => panic!("{sections:?}: {other:?}"),
        }
        // The escapes of `.properties` spell all of them.
        assert!(write_as(properties(), &value).is_ok(), "{sections:?}");
    }
}

/// `.properties` is written as it always was.
#[test]
fn a_properties_file_is_written_with_escapes() {
    for (sections, text) in [
        (one("s", "k", "C:\\dir"), "[s]\nk=C:\\\\dir\n"),
        (one("s", "k", "a ; b # c"), "[s]\nk=a ; b # c\n"),
        (one("s", "k", "it's \"so\""), "[s]\nk=it's \"so\"\n"),
        (one("s", "a\nb", "1"), "[s]\na\\nb=1\n"),
        (one("s", "a=b", "1"), "[s]\na\\=b=1\n"),
        (one("a]b", "k", "1"), "[a\\]b]\nk=1\n"),
        (one("", "k", "a\nb\tc"), "k=a\\nb\\tc\n"),
        (one("", "k", "a\n b"), "k=a\\n b\n"),
        (one("", "k", "a\n\tb"), "k=a\\n\\tb\n"),
        (one("", "k", " a\nb"), "k=\" a\\nb\"\n"),
        (one("", "k", "a\nb "), "k=\"a\\nb \"\n"),
        (one("", "k", "a\n#b"), "k=a\\n#b\n"),
        (one("", "k", "a\r\nb"), "k=a\\r\\nb\n"),
        (one("", "k", "a\nb\n"), "k=\"a\\nb\\n\"\n"),
        (one("", "k", "\n"), "k=\"\\n\"\n"),
    ] {
        assert_eq!(
            write_as(properties(), &value_of(&sections)).expect("written"),
            text,
            "{sections:?}"
        );
    }
}

/// A deeper `.properties` line is a key of its own, so a value stays on the
/// line of its key, in a new file and in one that is edited.
#[test]
fn a_properties_value_of_several_lines_is_written_in_one() {
    let sections = one("", "k", "a\nb=c");
    let written = write_as(properties(), &value_of(&sections)).expect("written");
    assert_eq!(written, "k=a\\nb=c\n");
    assert_eq!(fault(&sections), None);

    let mut doc = properties()
        .parse(b"[s]\nk = a\\nb=c\nj = 1\n")
        .expect("read");
    let pointer = dq_core::Pointer::parse("/s/j").expect("a pointer");
    doc.set_at(&pointer, Value::String("2".to_owned()))
        .expect("set");
    assert_eq!(
        String::from_utf8_lossy(doc.original_bytes()),
        "[s]\nk=a\\nb=c\nj=2\n"
    );
}

/// Text heavy with what the format gives a meaning to.
fn hostile_text() -> impl Strategy<Value = String> {
    let c = prop_oneof![
        6 => prop::sample::select("=:#;[]\\\"' \t\n\r\0".chars().collect::<Vec<_>>()),
        3 => prop::sample::select("abnrtx0é\u{b}\u{c}\u{85}\u{a0}\u{2028}\u{feff}".chars().collect::<Vec<_>>()),
        1 => any::<char>(),
    ];
    prop::collection::vec(c, 0..7).prop_map(|chars| chars.into_iter().collect())
}

/// Text that often needs no escaping.
fn mild_text() -> impl Strategy<Value = String> {
    "[a-c]{1,3}([a-c =:#;'\"\\[\\]\\\\é\t]{0,4}[a-c])?"
}

/// Several lines, some of them empty, indented, or with what may begin a
/// comment, a header or a key.
fn text_of_lines() -> impl Strategy<Value = String> {
    let line = "( {1,4}|\t)?[;#\\['\"]?([a-c]{1,2}[ =:\\\\]?){0,2}\r?";
    let plain = "([a-c\\[][a-c=:\\]]{0,3})?";
    prop_oneof![
        prop::collection::vec(plain, 1..5),
        prop::collection::vec(line, 1..5),
    ]
    .prop_map(|lines| lines.join("\n"))
}

/// Sections of different names, each with different keys.
fn sections(text: impl Strategy<Value = String> + Clone) -> impl Strategy<Value = Sections> {
    let keys = prop::collection::btree_map(text.clone(), text.clone(), 1..4);
    prop::collection::btree_map(text, keys, 0..4).prop_map(|sections| {
        sections
            .into_iter()
            .map(|(name, keys)| (name, keys.into_iter().collect()))
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 4096,
        // No regressions file next to the test: none is tracked here.
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn any_sections_written_read_back(
        sections in prop_oneof![
            sections(hostile_text().boxed()),
            sections(mild_text().boxed()),
            sections(text_of_lines().boxed()),
        ],
    ) {
        let fault = fault(&sections);
        prop_assert!(fault.is_none(), "{}", fault.unwrap_or_default());
    }

    /// Only what would not read back is spelled in another way.
    #[test]
    fn sections_whose_plain_form_reads_back_are_written_so(
        sections in prop_oneof![
            sections(mild_text().boxed()),
            sections(text_of_lines().boxed()),
        ],
    ) {
        let value = value_of(&sections);
        for (format, plain) in [
            (ini(), plain_ini(&sections)),
            (properties(), plain_properties(&sections)),
        ] {
            let Some(plain) = plain else { continue };
            let reads_back = format
                .parse(plain.as_bytes())
                .is_ok_and(|doc| *doc.value() == value);
            if reads_back {
                prop_assert_eq!(write_as(format, &value).expect("written"), plain);
            }
        }
    }
}
