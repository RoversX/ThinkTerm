//! The wire side of OSC 7577: the token a pane's first process is given, the
//! report a program sends back, and the checks the specification puts
//! between the two, in its order -- the signature over the bytes as they
//! came, then the clock, then every key.

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::convert::TryFrom;

/// The variable the token is in.
pub const TOKEN_ENV: &str = "OSC7577_TOKEN";
/// 32 characters of 64 symbols: 192 bits, past the 128 the specification
/// asks for.
const TOKEN_LEN: usize = 32;
const TOKEN_SYMBOLS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
/// How far a report's time may be from this clock, either way.
pub(crate) const WINDOW_SECS: u64 = 60;
/// The longest body held. Past the 2048 bytes a terminal must take, with
/// room for long paths; a longer one cannot be held whole and is ignored.
pub(crate) const MAX_BODY: usize = 16 * 1024;
/// The most elements a command may have; more is rejected.
pub(crate) const MAX_ARGV: usize = 256;
/// What this terminal implements, for `need`.
const KNOWN_KEYS: &[&str] = &["pid", "time", "mac", "argv", "cwd", "clear", "need"];

/// A new token, from the system's secure source; none if it fails.
pub(crate) fn new_token() -> Option<String> {
    let mut bytes = [0u8; TOKEN_LEN];
    getrandom::fill(&mut bytes).ok()?;
    // 256 is a multiple of 64: every symbol is as likely as the next.
    Some(
        bytes
            .iter()
            .map(|byte| TOKEN_SYMBOLS[(byte & 63) as usize] as char)
            .collect(),
    )
}

/// What a report comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// No effect at all: from what came, nothing can be known of who sent
    /// it, or it says nothing new.
    Ignored(&'static str),
    /// Signed and on time, but not acceptable: the records of `owner`, when
    /// it names one, go.
    Rejected { owner: Option<u32>, why: String },
    /// `pid` asks that its record go.
    Clear { pid: u32, time: u64 },
    /// `pid` can be brought back with `argv`, in `cwd` when it gave one.
    Resume {
        pid: u32,
        time: u64,
        argv: Vec<String>,
        cwd: Option<String>,
    },
}

/// Judge `body`, signed with `token` or not, received at `now` (Unix
/// seconds), with `last_accepted` the time of the last report accepted for
/// a pid.
pub(crate) fn judge(
    body: &[u8],
    token: &str,
    now: u64,
    last_accepted: impl Fn(u32) -> Option<u64>,
) -> Verdict {
    if body.len() > MAX_BODY {
        return Verdict::Ignored("longer than this terminal holds");
    }
    // The signature first, over the bytes exactly as they came: nothing
    // else is read before it holds.
    let Some(at) = rfind(body, b":mac=") else {
        return Verdict::Ignored("no mac");
    };
    let (signed, mac) = (&body[..at], &body[at + b":mac=".len()..]);
    if mac.len() != 64 || !mac.iter().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
        // Something after it, or not a hash at all: mac is not last.
        return Verdict::Ignored("mac is not the last key");
    }
    if !same(signature(signed, token).as_bytes(), mac) {
        return Verdict::Ignored("mac does not match");
    }

    let pairs: Vec<(&[u8], Option<&[u8]>)> = signed
        .split(|b| *b == b':')
        .map(|pair| match pair.iter().position(|b| *b == b'=') {
            Some(eq) => (&pair[..eq], Some(&pair[eq + 1..])),
            None => (pair, None),
        })
        .collect();
    // The one value of `key`; none when it is missing or repeats.
    let single = |key: &[u8]| -> Option<&[u8]> {
        let mut found = pairs.iter().filter(|(k, v)| *k == key && v.is_some());
        let first = found.next()?.1;
        found.next().is_none().then_some(first).flatten()
    };

    // Then the clock: a report without a time that can be checked is
    // ignored, as one outside the window is.
    let Some(time) = single(b"time").and_then(number) else {
        return Verdict::Ignored("no time to check");
    };
    if now.abs_diff(time) > WINDOW_SECS {
        return Verdict::Ignored("time is too far from this clock");
    }
    let pid = single(b"pid").and_then(number).and_then(as_pid);
    if let Some(pid) = pid {
        if last_accepted(pid).is_some_and(|last| time < last) {
            return Verdict::Ignored("older than the last report accepted for it");
        }
    }

    // From here on, a report that does not hold costs its owner its records.
    match keys(&pairs) {
        Ok(Keys::Clear) => match pid {
            Some(pid) => Verdict::Clear { pid, time },
            None => Verdict::Rejected {
                owner: None,
                why: "pid does not fit".into(),
            },
        },
        Ok(Keys::Resume { argv, cwd }) => match pid {
            Some(pid) => Verdict::Resume {
                pid,
                time,
                argv,
                cwd,
            },
            None => Verdict::Rejected {
                owner: None,
                why: "pid does not fit".into(),
            },
        },
        Err(why) => Verdict::Rejected { owner: pid, why },
    }
}

enum Keys {
    Clear,
    Resume {
        argv: Vec<String>,
        cwd: Option<String>,
    },
}

/// Every pair, strictly: one that is malformed, repeats, does not fit its
/// key or names a key it needs that this terminal lacks costs the report.
fn keys(pairs: &[(&[u8], Option<&[u8]>)]) -> Result<Keys, String> {
    let mut seen = HashSet::new();
    let (mut argv, mut cwd, mut clear, mut need) = (None, None, false, None);
    for (key, value) in pairs {
        let Some(value) = value else {
            return Err("a pair without a value".into());
        };
        if key.is_empty() || !key.iter().all(u8::is_ascii_lowercase) {
            return Err("a malformed key".into());
        }
        if !value.iter().all(|b| is_value_byte(*b)) {
            return Err("a malformed value".into());
        }
        // Both checked to be ASCII.
        let key = std::str::from_utf8(key).unwrap_or_default();
        let value = std::str::from_utf8(value).unwrap_or_default();
        if !seen.insert(key) {
            return Err(format!("{key} repeats"));
        }
        match key {
            "pid" => {
                number(value.as_bytes())
                    .and_then(as_pid)
                    .ok_or_else(|| "pid does not fit".to_string())?;
            }
            "time" => {}
            // Signed only up to the last one: an earlier mac is another key
            // repeating it.
            "mac" => return Err("mac repeats".into()),
            "argv" => argv = Some(value),
            "cwd" => cwd = Some(value),
            "clear" if value == "1" => clear = true,
            "clear" => return Err("clear is not 1".into()),
            "need" => need = Some(value),
            // Unknown, and not needed: ignored, as extensions are.
            _ => {}
        }
    }
    if !seen.contains("pid") {
        return Err("no pid".into());
    }
    if let Some(need) = need {
        for name in need.split(',') {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase()) {
                return Err("need is malformed".into());
            }
            if !KNOWN_KEYS.contains(&name) {
                return Err(format!("needs {name}, which this terminal lacks"));
            }
        }
    }
    match (argv, clear) {
        (Some(_), true) => Err("both argv and clear".into()),
        (None, false) => Err("neither argv nor clear".into()),
        (None, true) => Ok(Keys::Clear),
        (Some(argv), false) => {
            let elements: Vec<&str> = argv.split(',').collect();
            if elements.len() > MAX_ARGV {
                return Err(format!("more than {MAX_ARGV} elements"));
            }
            let argv = elements
                .into_iter()
                .map(decode)
                .collect::<Result<Vec<_>, _>>()?;
            check_program(&argv[0])?;
            let cwd = match cwd {
                Some(cwd) => {
                    let cwd = decode(cwd)?;
                    if !cwd.starts_with('/') {
                        return Err("cwd is not an absolute path".into());
                    }
                    Some(cwd)
                }
                None => None,
            };
            Ok(Keys::Resume { argv, cwd })
        }
    }
}

/// The first element: a bare command name, looked up on PATH, or an
/// absolute path. One with `=` anywhere in it is refused too, as this
/// terminal's choice: the `env` that starts it would take it for a
/// variable, and run the next element in its place.
fn check_program(program: &str) -> Result<(), String> {
    if program.is_empty() {
        return Err("no program".into());
    }
    if program.contains('=') {
        return Err("the program has = in it".into());
    }
    if program.contains('/') {
        if !program.starts_with('/') {
            return Err("the program is a relative path".into());
        }
    } else if program.starts_with('-') {
        return Err("the program starts with -".into());
    }
    Ok(())
}

/// Standard base64 of UTF-8 text with no control character. Padding may be
/// left out, but padding there must be all of it.
fn decode(element: &str) -> Result<String, String> {
    let padding = if element.contains('=') {
        DecodePaddingMode::RequireCanonical
    } else {
        DecodePaddingMode::RequireNone
    };
    let engine = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(padding),
    );
    let bytes = engine
        .decode(element)
        .map_err(|_| "base64 does not decode".to_string())?;
    let text = String::from_utf8(bytes).map_err(|_| "not UTF-8".to_string())?;
    // C0, DEL and C1.
    if text.chars().any(char::is_control) {
        return Err("a control character".into());
    }
    Ok(text)
}

/// `[1-9][0-9]*`, when it fits.
fn number(value: &[u8]) -> Option<u64> {
    if value.first().map_or(true, |b| !(b'1'..=b'9').contains(b))
        || !value.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    std::str::from_utf8(value).ok()?.parse().ok()
}

/// A number as a process id, when the system could have given it.
fn as_pid(value: u64) -> Option<u32> {
    u32::try_from(value).ok().filter(|pid| *pid <= i32::MAX as u32)
}

fn is_value_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
}

/// The hex SHA-256 of `signed`, `:` and `token`: what a report's mac is.
fn signature(signed: &[u8], token: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(signed);
    hash.update(b":");
    hash.update(token.as_bytes());
    hex(&hash.finalize())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Equal, taking as long whatever the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn rfind(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .rposition(|window| window == needle)
}

/// The whole sequence a program sends to be brought back with `argv`, in
/// `cwd` when given, as `pid` at `time`: for a helper reporting for the
/// program it serves, such as an agent's session hook.
pub fn resume_sequence(
    pid: u32,
    time: u64,
    argv: &[&str],
    cwd: Option<&str>,
    token: &str,
) -> String {
    let argv: Vec<String> = argv.iter().map(|arg| STANDARD.encode(arg)).collect();
    let mut body = format!("pid={pid}:time={time}:argv={}", argv.join(","));
    if let Some(cwd) = cwd {
        body.push_str(&format!(":cwd={}", STANDARD.encode(cwd)));
    }
    sequence(&body, token)
}

/// The whole sequence that asks for `pid`'s record to go.
pub fn clear_sequence(pid: u32, time: u64, token: &str) -> String {
    sequence(&format!("pid={pid}:time={time}:clear=1"), token)
}

fn sequence(body: &str, token: &str) -> String {
    let mac = signature(body.as_bytes(), token);
    format!("\x1b]7577;{body}:mac={mac}\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The specification's examples use this token, with each mac the real
    /// hash of its report.
    const TOKEN: &str = "dummy-token-replace-me";
    const AT: u64 = 1795543200;

    fn judged(body: &str) -> Verdict {
        judge(body.as_bytes(), TOKEN, AT, |_| None)
    }

    /// `body` signed with the test token.
    fn signed(body: &str) -> String {
        format!("{body}:mac={}", signature(body.as_bytes(), TOKEN))
    }

    #[test]
    fn tokens_are_long_random_and_of_the_allowed_symbols() {
        let (a, b) = (new_token().unwrap(), new_token().unwrap());
        assert_ne!(a, b);
        assert_eq!(a.len(), TOKEN_LEN);
        assert!(a
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    }

    #[test]
    fn the_specifications_valid_examples_are_accepted() {
        assert_eq!(
            judged("pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b"),
            Verdict::Resume {
                pid: 74877,
                time: AT,
                argv: vec![
                    "nvim".into(),
                    "-S".into(),
                    "/home/user/.local/state/nvim/sessions/8f2c1d.vim".into()
                ],
                cwd: None,
            }
        );
        assert_eq!(
            judged("pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93"),
            Verdict::Clear { pid: 74877, time: AT }
        );
        assert_eq!(
            judged("pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1"),
            Verdict::Resume {
                pid: 74877,
                time: AT,
                argv: vec!["lazygit".into()],
                cwd: Some("/home/user/src/project".into()),
            }
        );
        assert_eq!(
            judged("pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65"),
            Verdict::Resume {
                pid: 90412,
                time: AT,
                argv: vec!["resume-wrap".into(), "ssh".into(), "devbox".into()],
                cwd: None,
            }
        );
    }

    #[test]
    fn what_we_send_is_what_we_accept() {
        let sent = resume_sequence(42, AT, &["claude", "--resume", "", "a b"], Some("/tmp/x"), TOKEN);
        let body = sent
            .strip_prefix("\x1b]7577;")
            .and_then(|rest| rest.strip_suffix("\x1b\\"))
            .unwrap();
        assert_eq!(
            judged(body),
            Verdict::Resume {
                pid: 42,
                time: AT,
                argv: vec!["claude".into(), "--resume".into(), "".into(), "a b".into()],
                cwd: Some("/tmp/x".into()),
            }
        );
        let sent = clear_sequence(42, AT, TOKEN);
        let body = &sent["\x1b]7577;".len()..sent.len() - 2];
        assert_eq!(judged(body), Verdict::Clear { pid: 42, time: AT });
    }

    #[test]
    fn the_specifications_ignored_examples_change_nothing() {
        let zeros = "0".repeat(64);
        for body in [
            format!("pid=74877:time={AT}:argv=bnZpbQ==:mac={zeros}"),
            format!("pid=74877:time={AT}:argv=bnZpbQ=="),
            format!(
                "mac={}:pid=74877:time={AT}:argv=bnZpbQ==",
                signature(format!("pid=74877:time={AT}:argv=bnZpbQ==").as_bytes(), TOKEN)
            ),
            signed("pid=74877:time=1000000000:argv=bnZpbQ=="),
            signed("pid=74877:argv=bnZpbQ=="),
        ] {
            assert!(
                matches!(judged(&body), Verdict::Ignored(_)),
                "{} was not ignored",
                body
            );
        }
    }

    #[test]
    fn the_specifications_rejected_examples_cost_the_owner() {
        for body in [
            format!("pid=74877:time={AT}:argv=Li9ydW4uc2g="),
            format!("pid=74877:time={AT}:argv=bnZpbQ==:clear=1"),
            format!("pid=74877:time={AT}:argv=bnZpbQ==:cwd=cHJvamVjdA=="),
            format!("pid=74877:time={AT}:argv=bnZpbQ==:need=later"),
        ] {
            assert!(
                matches!(
                    judged(&signed(&body)),
                    Verdict::Rejected { owner: Some(74877), .. }
                ),
                "{} was not rejected",
                body
            );
        }
    }

    #[test]
    fn signed_but_broken_reports_are_rejected() {
        let bad = [
            // A pair without a value, an empty key, a capital in a key.
            "pid=7:time=T:argv=bnZpbQ==:x",
            "pid=7:time=T:argv=bnZpbQ==:=1",
            "pid=7:time=T:argv=bnZpbQ==:Key=1",
            // A byte outside the value set, a repeated key.
            "pid=7:time=T:argv=bnZpbQ==:x=a;b",
            "pid=7:time=T:argv=bnZpbQ==:argv=bnZpbQ==",
            // argv= with no value: an empty first element.
            "pid=7:time=T:argv=",
            // Padding there but short; not base64; not UTF-8; a newline.
            "pid=7:time=T:argv=bnZpbQ=",
            "pid=7:time=T:argv=!!!!",
            "pid=7:time=T:argv=/w==",
            "pid=7:time=T:argv=bnZpbQ==,YQpi",
            // A program that is an option, or holds `=`, as a name or a
            // path ("/a=b/c").
            "pid=7:time=T:argv=LXJm",
            "pid=7:time=T:argv=YT1i",
            "pid=7:time=T:argv=L2E9Yi9j",
            // clear that is not 1; a malformed need; no pid at all.
            "pid=7:time=T:clear=2",
            "pid=7:time=T:argv=bnZpbQ==:need=",
            "time=T:argv=bnZpbQ==",
            // Too many elements.
            &format!("pid=7:time=T:argv={}", vec!["YQ=="; MAX_ARGV + 1].join(",")),
        ];
        for body in bad {
            let body = body.replace("time=T", &format!("time={AT}"));
            let owner = if body.starts_with("pid=7") { Some(7) } else { None };
            assert!(
                matches!(
                    judged(&signed(&body)),
                    Verdict::Rejected { owner: o, .. } if o == owner
                ),
                "{body}: {:?}",
                judged(&signed(&body))
            );
        }
    }

    #[test]
    fn unknown_keys_are_ignored_and_known_needs_are_met() {
        assert!(matches!(
            judged(&signed(&format!("pid=7:time={AT}:argv=bnZpbQ==:later=x:need=cwd,argv"))),
            Verdict::Resume { pid: 7, .. }
        ));
        // Padding may be left out.
        assert!(matches!(
            judged(&signed(&format!("pid=7:time={AT}:argv=bnZpbQ"))),
            Verdict::Resume { .. }
        ));
    }

    #[test]
    fn a_pid_that_cannot_be_one_owns_nothing() {
        for pid in ["0", "07", "99999999999"] {
            assert!(
                matches!(
                    judged(&signed(&format!("pid={pid}:time={AT}:argv=bnZpbQ=="))),
                    Verdict::Rejected { owner: None, .. }
                ),
                "{}",
                pid
            );
        }
    }

    #[test]
    fn the_clock_and_the_order_of_reports_hold() {
        let body = signed(&format!("pid=7:time={}:argv=bnZpbQ==", AT - 30));
        assert!(matches!(
            judge(body.as_bytes(), TOKEN, AT, |_| None),
            Verdict::Resume { .. }
        ));
        // An earlier report than one already taken for the same pid.
        assert!(matches!(
            judge(body.as_bytes(), TOKEN, AT, |pid| (pid == 7).then_some(AT - 10)),
            Verdict::Ignored(_)
        ));
        // A time too large to hold.
        assert!(matches!(
            judged(&signed("pid=7:time=99999999999999999999999:argv=bnZpbQ==")),
            Verdict::Ignored(_)
        ));
        // Another token's report, a cut one, a reserved body, an oversized one.
        let other = format!("pid=7:time={AT}:argv=bnZpbQ==");
        let other = format!("{other}:mac={}", signature(other.as_bytes(), "another-token-entirely"));
        assert!(matches!(judged(&other), Verdict::Ignored(_)));
        assert!(matches!(judged(&body[..body.len() - 1]), Verdict::Ignored(_)));
        assert!(matches!(judged("?"), Verdict::Ignored(_)));
        let huge = signed(&format!("pid=7:time={AT}:argv=bnZpbQ==:x={}", "a".repeat(MAX_BODY)));
        assert!(matches!(judged(&huge), Verdict::Ignored(_)));
    }
}
