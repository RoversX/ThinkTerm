//! JSON from an agent that is written in JavaScript. Such a one counts text
//! in UTF-16's units, so what it cuts may end or begin with one half of a
//! character, which its JSON says by number (`\ud83d`). That is no character,
//! and serde_json refuses all of the text it is in.

use serde_json::Value;
use std::borrow::Cow;

/// `text` as JSON, with U+FFFD for each half of a character in it.
pub(super) fn read(text: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(text).or_else(|err| match std::str::from_utf8(text).map(whole) {
        Ok(Cow::Owned(text)) => serde_json::from_str(&text),
        _ => Err(err),
    })
}

/// `json` with U+FFFD for each half of a character that stands alone in it.
pub(super) fn whole(json: &str) -> Cow<'_, str> {
    let bytes = json.as_bytes();
    let half = |at: usize| {
        let digits = bytes.get(at..at + 6)?.strip_prefix(b"\\u")?;
        let unit = u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
        (0xd800..=0xdfff).contains(&unit).then_some(unit)
    };
    let mut whole = String::new();
    let (mut copied, mut at) = (0, 0);
    while let Some(next) = bytes
        .get(at..)
        .and_then(|rest| rest.iter().position(|&b| b == b'\\'))
    {
        at += next;
        at += match (half(at), half(at + 6)) {
            (Some(0xd800..=0xdbff), Some(0xdc00..=0xdfff)) => 12,
            (Some(_), _) => {
                whole.push_str(&json[copied..at]);
                whole.push_str("\\ufffd");
                copied = at + 6;
                6
            }
            // What a backslash stands before begins no escape of its own.
            _ => 2,
        };
    }
    if copied == 0 {
        return Cow::Borrowed(json);
    }
    whole.push_str(&json[copied..]);
    Cow::Owned(whole)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn half_a_character_takes_nothing_else_with_it() {
        for (said, read_as) in [
            (
                r#"{"a": "cut \ud83d", "b": 1}"#,
                json!({ "a": "cut \u{fffd}", "b": 1 }),
            ),
            (r#"["\ude00 cut", "x"]"#, json!(["\u{fffd} cut", "x"])),
            (
                r#""\ud83d\ud83d\ude00\ude00""#,
                json!("\u{fffd}\u{1f600}\u{fffd}"),
            ),
            (r#""\uD83Dabc\uDE00""#, json!("\u{fffd}abc\u{fffd}")),
            // Whole ones, and what only looks like one, stay as they are.
            (r#""\ud83d\ude00 \u00e9""#, json!("\u{1f600} \u{e9}")),
            (
                r#""\\ud83d \\\\ud83d \\\ud83d""#,
                json!("\\ud83d \\\\ud83d \\\u{fffd}"),
            ),
        ] {
            assert_eq!(read(said.as_bytes()).unwrap(), read_as, "{said}");
        }
        assert!(matches!(
            whole(r#""\ud83d\ude00 \\ud83d""#),
            Cow::Borrowed(_)
        ));
        for bad in [r#"{"a": "\ud83d"#, r#""\ud83""#, "\"\\", "", "no"] {
            assert!(read(bad.as_bytes()).is_err(), "{bad}");
        }
        assert!(read(b"\"\xff\\ud83d\"").is_err());
    }
}
