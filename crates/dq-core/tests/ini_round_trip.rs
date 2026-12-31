//! What the INI writer writes reads back as the value it was given, or the
//! writer refuses the value.
//!
//! The file format holds any value. It has no form for an empty key, nor for
//! a key or a section name with blanks at its ends: the reader takes those
//! off, escaped or not. These may be refused; everything else is written.

use dq_core::{Document, Format, FormatTag, Value};
use pretty_assertions::assert_eq;
use proptest::prelude::*;

type Sections = Vec<(String, Vec<(String, String)>)>;

fn ini() -> &'static dyn Format {
    dq_core::by_name("ini").expect("ini format must be registered")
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

/// The file has a form for all of `sections`.
fn has_a_form(sections: &Sections) -> bool {
    let bare = |name: &str| name.trim() == name;
    sections
        .iter()
        .all(|(name, keys)| bare(name) && keys.iter().all(|(key, _)| !key.is_empty() && bare(key)))
}

fn write(value: &Value) -> dq_core::Result<String> {
    let doc = Document::value_only(value.clone(), FormatTag::Ini);
    let mut out = Vec::new();
    ini().write(&doc, &mut out)?;
    Ok(String::from_utf8(out).expect("UTF-8"))
}

/// What is wrong with the way `sections` are written; `None` when they read
/// back as they are, or are refused where they may be.
fn fault(sections: &Sections) -> Option<String> {
    let value = value_of(sections);
    let text = match write(&value) {
        Ok(text) => text,
        Err(_) if !has_a_form(sections) => return None,
        Err(err) => return Some(format!("{sections:?} is refused: {err}")),
    };
    match ini().parse(text.as_bytes()) {
        Ok(doc) if *doc.value() == value => None,
        Ok(doc) => Some(format!(
            "{sections:?} is written {text:?}, read as {}",
            doc.value().to_serde_json()
        )),
        Err(err) => Some(format!("{sections:?} is written {text:?}: {err}")),
    }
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

/// The form the writer has always given `sections`: `\`, a line feed and a tab
/// are escaped, and nothing else.
fn plain_form(sections: &Sections) -> String {
    let escaped = |text: &str| {
        text.replace('\\', "\\\\")
            .replace('\n', "\\n")
            .replace('\t', "\\t")
    };
    let mut out = String::new();
    // The keys of no section stand above the first header.
    let (anonymous, named): (Vec<_>, Vec<_>) =
        sections.iter().partition(|(name, _)| name.is_empty());
    for (name, keys) in anonymous.into_iter().chain(named) {
        if !out.is_empty() && !keys.is_empty() {
            out.push('\n');
        }
        if !name.is_empty() {
            out.push_str(&format!("[{}]\n", escaped(name)));
        }
        for (key, value) in keys {
            out.push_str(&format!("{}={}\n", escaped(key), escaped(value)));
        }
    }
    out
}

#[test]
fn text_that_needs_no_more_escaping_is_written_as_it_always_was() {
    for (sections, text) in [
        (
            one("s", "k", "http://h:1/?a=b#c"),
            "[s]\nk=http://h:1/?a=b#c\n",
        ),
        (one("s", "k", "a ; b # c"), "[s]\nk=a ; b # c\n"),
        (one("s", "k", "it's \"so\""), "[s]\nk=it's \"so\"\n"),
        (one("s", "k", "[a] = b]"), "[s]\nk=[a] = b]\n"),
        (one("s", "k", "C:\\dir"), "[s]\nk=C:\\\\dir\n"),
        (one("s", "k", "a\nb\tc"), "[s]\nk=a\\nb\\tc\n"),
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
        assert_eq!(plain_form(&sections), text);
    }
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
        sections in prop_oneof![sections(hostile_text().boxed()), sections(mild_text().boxed())],
    ) {
        let fault = fault(&sections);
        prop_assert!(fault.is_none(), "{}", fault.unwrap_or_default());
    }

    /// Only what would not read back is spelled in another way.
    #[test]
    fn sections_whose_plain_form_reads_back_are_written_so(
        sections in sections(mild_text().boxed()),
    ) {
        let value = value_of(&sections);
        let plain = plain_form(&sections);
        let reads_back = ini()
            .parse(plain.as_bytes())
            .is_ok_and(|doc| *doc.value() == value);
        if reads_back {
            prop_assert_eq!(write(&value).expect("written"), plain);
        }
    }
}
