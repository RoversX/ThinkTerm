//! The desktop's tab icon cards, for a phone to draw, as its scripts print
//! them on a host with an `sh` (`thinkterm-mobile`'s `icons`).

use std::io::{Read, Write};
use std::path::Path;
use thinkterm_proto::host::{TAB_ICONS, TAB_ICONS_END, TAB_ICON_SVG_LIMIT};

/// The most of a settings file read.
const SETTINGS_LIMIT: u64 = 4 << 20;

/// Prints what the desktop's settings at `path` say of its tab icons, and
/// nothing else of them; nothing between the two lines where there are none.
pub fn write_settings(path: &Path, out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(out, "\n{}", TAB_ICONS)?;
    if let Some(icons) = tab_icons(path) {
        write!(out, "{}", serde_json::json!({ "tab_icons": icons }))?;
    }
    writeln!(out, "\n{}", TAB_ICONS_END)
}

fn tab_icons(path: &Path) -> Option<serde_json::Value> {
    let text = read_up_to(path, SETTINGS_LIMIT)?;
    let mut settings: serde_json::Value = serde_json::from_slice(&text).ok()?;
    settings.get_mut("tab_icons").map(serde_json::Value::take)
}

/// Prints the imported glyphs `hashes` names, kept in `folder`, each as a
/// line with its hash and length and then the file as it is. One gone, or
/// larger than the desktop keeps, is left out, and so is a name that is not
/// a glyph's.
pub fn write_glyphs(folder: &Path, hashes: &[String], out: &mut dyn Write) -> std::io::Result<()> {
    writeln!(out, "\n{}", TAB_ICONS)?;
    for hash in hashes.iter().filter(|hash| is_glyph(hash)) {
        let path = folder.join(format!("{}.svg", hash));
        if let Some(svg) = read_up_to(&path, TAB_ICON_SVG_LIMIT as u64) {
            writeln!(out, "{} {}", hash, svg.len())?;
            out.write_all(&svg)?;
        }
    }
    writeln!(out, "{}", TAB_ICONS_END)
}

/// A glyph is kept under its hash (`thinkterm_tab_icons::is_svg_id`), so
/// nothing asked for can name another file.
fn is_glyph(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The file at `path`, where there is one no larger than `limit`.
fn read_up_to(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_icons_of_the_settings_are_printed() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let print = |text: Option<&str>| {
            let _ = std::fs::remove_file(&path);
            if let Some(text) = text {
                std::fs::write(&path, text).unwrap();
            }
            let mut out = vec![];
            write_settings(&path, &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(
            print(Some(r#"{"secret":"s","tab_icons":{"cards":[{"id":"custom-1"}]}}"#)),
            "\nthinkterm-tab-icons\n{\"tab_icons\":{\"cards\":[{\"id\":\"custom-1\"}]}}\nthinkterm-tab-icons-end\n"
        );
        for none in [
            None,
            Some(r#"{"secret":"s"}"#),
            Some("not json"),
            Some("[]"),
        ] {
            assert_eq!(
                print(none),
                "\nthinkterm-tab-icons\n\nthinkterm-tab-icons-end\n"
            );
        }
    }

    #[test]
    fn a_glyph_is_named_by_its_hash_and_nothing_else_is_read() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("tab-icons");
        std::fs::create_dir(&folder).unwrap();
        let hash = |c: &str| c.repeat(64);
        std::fs::write(folder.join(format!("{}.svg", hash("a"))), "<svg/>").unwrap();
        std::fs::write(
            folder.join(format!("{}.svg", hash("b"))),
            [0x1f, 0x8b, 0, 10],
        )
        .unwrap();
        let large = vec![b' '; TAB_ICON_SVG_LIMIT + 1];
        std::fs::write(folder.join(format!("{}.svg", hash("c"))), large).unwrap();
        std::fs::write(home.path().join("other.svg"), "no").unwrap();
        let asked: Vec<String> = [
            hash("a"),
            "../other".into(),
            hash("A"),
            hash("b"),
            hash("c"),
            hash("d"),
        ]
        .into();
        let mut out = vec![];
        write_glyphs(&folder, &asked, &mut out).unwrap();
        let mut expected = format!(
            "\nthinkterm-tab-icons\n{} 6\n<svg/>{} 4\n",
            hash("a"),
            hash("b")
        );
        expected.push_str("\u{1f}");
        let mut expected = expected.into_bytes();
        expected.extend_from_slice(&[0x8b, 0, 10]);
        expected.extend_from_slice(b"thinkterm-tab-icons-end\n");
        assert_eq!(out, expected);
    }
}
