//! Soul's tool calls as the chat shows them: from what each was asked (its
//! arguments, the JSON text Soul keeps of them) and how it went.
use super::super::claude::tool_name;
use super::super::opencode::{brief, capped, file_edit, look, questions_of, shown};
use super::super::thumb::{is_picture_path, picture_file};
use super::super::{head, tail};
use crate::{FileEdit, Item, LookKind, Status};
use serde_json::Value;

/// How much of a command is kept, and of its output (its end).
const COMMAND_KEPT: usize = 16 << 10;
const OUTPUT_KEPT: usize = 6 << 10;
/// How much of what a tool was asked is kept, as its line.
const DETAIL_KEPT: usize = 300;
/// How much of what a tool gave back is kept, where it is shown.
const SAID_KEPT: usize = 8 << 10;
/// How much of an edit's diff is made: no more of one is kept
/// (`file_edit`).
const DIFF_MADE: usize = 24 << 10;

/// How a call went, once done: what it gave back, whether it says it
/// failed, and whether the reviewer of what may run turned it down.
#[derive(Clone, Copy)]
pub(super) struct Done<'a> {
    pub output: &'a str,
    pub is_error: bool,
    pub refused: bool,
}

/// A call of tool `name` as an item: still under way without `done`.
/// `args` are what it was asked, where known; `cwd` is where Soul works,
/// paths in it shown from there.
pub(super) fn tool_item(
    id: String,
    name: &str,
    args: Option<&str>,
    done: Option<Done<'_>>,
    cwd: Option<&str>,
) -> Item {
    let status = status_of(name, done.as_ref());
    let Some(args) = args else {
        // What it was asked is not known: what came of it.
        let said = done.map_or("", |done| match name {
            "exec_command" | "write_stdin" => exec_result(done.output).2.trim(),
            _ => done.output.trim(),
        });
        return tool(id, tool_name(name), head(said, SAID_KEPT), status);
    };
    let input: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    let field = |key: &str| input[key].as_str().unwrap_or_default();
    // Why a call failed, where it says, after what it was asked.
    let why = |detail: String| match done {
        Some(done) if status == Status::Failed && !done.output.trim().is_empty() => {
            let mut detail = detail;
            if !detail.is_empty() {
                detail.push_str("\n\n");
            }
            detail.push_str(&head(done.output.trim(), SAID_KEPT));
            detail
        }
        _ => detail,
    };
    match name {
        "exec_command" => {
            let (exit, _, output) = done.map_or((None, false, ""), |done| exec_result(done.output));
            Item::Command {
                id,
                command: head(
                    input["cmd"]
                        .as_str()
                        .or(input["command"].as_str())
                        .unwrap_or_default(),
                    COMMAND_KEPT,
                ),
                status,
                output: tail(output, OUTPUT_KEPT),
                exit,
                looks: Vec::new(),
                pictures: Vec::new(),
            }
        }
        "read_file" => {
            let path = field("path");
            let seen = shown(path.to_string(), cwd);
            let mut item = look(id, format!("read {seen}"), LookKind::Read, seen, status);
            if let Item::Command {
                looks, pictures, ..
            } = &mut item
            {
                // Shown from where Soul works; opened from where it is,
                // which a path not whole is from.
                let whole = match cwd {
                    Some(cwd) if !path.is_empty() && !is_absolute(path) => {
                        format!("{}/{path}", cwd.trim_end_matches('/'))
                    }
                    _ => path.to_string(),
                };
                if !path.is_empty() && is_absolute(&whole) {
                    if let Some(look) = looks.first_mut() {
                        look.path = Some(whole.clone());
                    }
                    // A picture it read: shown under the line.
                    if status == Status::Done && is_picture_path(path) {
                        pictures.push(picture_file(&whole));
                    }
                }
            }
            item
        }
        "grep" | "glob" => {
            let pattern = field("pattern").to_string();
            look(
                id,
                format!("{name} {pattern}"),
                LookKind::Search,
                pattern,
                status,
            )
        }
        "edit_file" | "write_file" => {
            let path = field(if name == "edit_file" {
                "file_path"
            } else {
                "path"
            });
            if path.is_empty() {
                return tool(id, name.to_string(), why(String::new()), status);
            }
            // All of it is new, as far as the chat knows, or the text
            // put for the text it was.
            let (out, put) = if name == "write_file" {
                ("", field("content"))
            } else {
                (field("old_string"), field("new_string"))
            };
            let count = |text: &str| u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
            Item::Edit {
                id,
                status,
                files: capped(vec![FileEdit {
                    // Counted whole, though its diff may not be.
                    added: count(put),
                    removed: count(out),
                    ..file_edit(&shown(path.to_string(), cwd), &edit_diff(out, put))
                }]),
            }
        }
        "web_search" => tool(
            id,
            "web_search".into(),
            head(&field("query"), DETAIL_KEPT),
            status,
        ),
        "web_fetch" => tool(
            id,
            "web_fetch".into(),
            why(head(&field("url"), DETAIL_KEPT)),
            status,
        ),
        "spawn_agent" => {
            let description = field("description");
            let said = if description.trim().is_empty() {
                field("message")
            } else {
                description
            };
            let line = said
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or_default();
            tool(id, "agent".into(), why(head(line, DETAIL_KEPT)), status)
        }
        "ask_user_questions" => tool(
            id,
            "question".into(),
            why(head(&questions_of(&input["questions"]), DETAIL_KEPT * 4)),
            status,
        ),
        "skill" => {
            let skill = field("skill");
            let said = if skill.is_empty() {
                field("query")
            } else {
                skill
            };
            tool(id, "skill".into(), why(head(&said, DETAIL_KEPT)), status)
        }
        "write_stdin" => {
            // What was typed into a command still running, and what it
            // wrote since.
            let typed = field("chars");
            let mut detail = String::new();
            if !typed.trim().is_empty() {
                detail = format!("> {}", head(typed.trim_end(), DETAIL_KEPT));
            }
            let said = done.map_or("", |done| exec_result(done.output).2.trim());
            if !said.is_empty() {
                if !detail.is_empty() {
                    detail.push_str("\n\n");
                }
                detail.push_str(&tail(said, SAID_KEPT));
            }
            tool(id, "write_stdin".into(), detail, status)
        }
        "todo_write" => {
            let todos = input["todos"].as_array().cloned().unwrap_or_default();
            let doing = todos
                .iter()
                .find(|todo| todo["status"] == "in_progress")
                .and_then(|todo| todo["activeForm"].as_str().or(todo["content"].as_str()))
                .unwrap_or_default();
            tool(id, "todo".into(), why(head(doing, DETAIL_KEPT)), status)
        }
        _ => {
            let mut detail = brief(&input);
            let said = done.map_or("", |done| done.output.trim());
            if !said.is_empty() {
                if !detail.is_empty() {
                    detail.push_str("\n\n");
                }
                detail.push_str(&head(said, SAID_KEPT));
            }
            tool(id, tool_name(name), detail, status)
        }
    }
}

/// An edit as a diff: the text it took out, then the text it put, each line
/// signed; made only as far as it is kept, as a file written may be large.
fn edit_diff(out: &str, put: &str) -> String {
    let mut diff = String::from("@@");
    for (text, sign) in [(out, '-'), (put, '+')] {
        for line in text.lines() {
            let room = DIFF_MADE.saturating_sub(diff.len() + 2);
            if room == 0 {
                return diff;
            }
            let mut end = room.min(line.len());
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            diff.push('\n');
            diff.push(sign);
            diff.push_str(&line[..end]);
        }
    }
    diff
}

/// Whether `path` is whole on this machine, where Soul runs, rather than
/// from where Soul works.
fn is_absolute(path: &str) -> bool {
    std::path::Path::new(path).is_absolute()
}

fn tool(id: String, name: String, detail: String, status: Status) -> Item {
    Item::Tool {
        id,
        name,
        detail,
        status,
        pictures: Vec::new(),
    }
}

/// How a call went: under way until done; turned down, by the person or
/// the reviewer; failed, as it says, or, for a command, as it exited.
fn status_of(name: &str, done: Option<&Done<'_>>) -> Status {
    let Some(done) = done else {
        return Status::Running;
    };
    if done.refused || (done.is_error && denied(name, done.output)) {
        return Status::Declined;
    }
    if name == "exec_command" {
        match exec_result(done.output) {
            (_, true, _) => return Status::Failed,
            (Some(code), _, _) => {
                return if code == 0 {
                    Status::Done
                } else {
                    Status::Failed
                };
            }
            // Still running, or refused before it ran: as the call says.
            _ => {}
        }
    }
    if done.is_error {
        Status::Failed
    } else {
        Status::Done
    }
}

/// Whether what a call gave back is Soul's word that the person, or the
/// reviewer of what may run, turned it down: a call kept in the history
/// says so only there.
fn denied(name: &str, output: &str) -> bool {
    output.starts_with("User denied this `")
        || output.starts_with(&format!("tool '{name}' was denied by the user"))
        || output.starts_with("Blocked by permission reviewer ")
}

/// What a command's result says (Soul puts a few lines before the
/// output): the code it exited with, whether it was stopped, and its
/// output. A result without those lines (refused before it ran) is all
/// output.
fn exec_result(result: &str) -> (Option<i32>, bool, &str) {
    let (header, output) = match result.split_once("\nOutput:\n") {
        Some(split) => split,
        None => match result.strip_prefix("Output:\n") {
            Some(output) => ("", output),
            None => return (None, false, result),
        },
    };
    let mut exit = None;
    let mut stopped = false;
    for line in header.lines().map(str::trim) {
        if line.starts_with("Process stopped:") {
            stopped = true;
        } else if let Some(code) = line.strip_prefix("Process exited with code ") {
            exit = code.trim().parse().ok();
        }
    }
    let output = if output.trim() == "[no output]" {
        ""
    } else {
        output
    };
    (exit, stopped, output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FileEdit, Look};

    fn done(output: &str, is_error: bool) -> Option<Done<'_>> {
        Some(Done {
            output,
            is_error,
            refused: false,
        })
    }

    #[test]
    fn a_command_shows_what_ran_its_output_and_how_it_exited() {
        let args = r#"{"cmd":"cargo test","description":"Run the tests"}"#;
        let ran = tool_item(
            "t".into(),
            "exec_command",
            Some(args),
            done(
                "Wall time: 1.2 seconds\nProcess exited with code 101\nOutput:\ntest a ... FAILED",
                true,
            ),
            None,
        );
        assert_eq!(
            ran,
            Item::Command {
                id: "t".into(),
                command: "cargo test".into(),
                status: Status::Failed,
                output: "test a ... FAILED".into(),
                exit: Some(101),
                looks: vec![],
                pictures: vec![],
            }
        );
        let quiet = tool_item(
            "t".into(),
            "exec_command",
            Some(args),
            done(
                "Wall time: 0.1 seconds\nProcess exited with code 0\nOutput:\n[no output]",
                false,
            ),
            None,
        );
        assert!(
            matches!(quiet, Item::Command { status: Status::Done, ref output, exit: Some(0), .. } if output.is_empty())
        );
        // Still running when the call came back: done, with no code.
        let going = tool_item(
            "t".into(),
            "exec_command",
            Some(args),
            done(
                "Wall time: 5.0 seconds\nProcess running with session ID 7\nOutput:\nbuilding",
                false,
            ),
            None,
        );
        assert!(matches!(
            going,
            Item::Command {
                status: Status::Done,
                exit: None,
                ..
            }
        ));
        let stopped = tool_item(
            "t".into(),
            "exec_command",
            Some(args),
            done(
                "Wall time: 9.0 seconds\nProcess stopped: timed out\nOutput:\nhalf",
                false,
            ),
            None,
        );
        assert!(matches!(
            stopped,
            Item::Command {
                status: Status::Failed,
                ..
            }
        ));
        let running = tool_item("t".into(), "exec_command", Some(args), None, None);
        assert!(
            matches!(running, Item::Command { status: Status::Running, ref output, .. } if output.is_empty())
        );
    }

    #[test]
    fn a_call_turned_down_shows_as_declined() {
        let args = r#"{"cmd":"rm -rf build"}"#;
        let denied = tool_item(
            "t".into(),
            "exec_command",
            Some(args),
            done(
                "User denied this `exec_command` tool invocation: rm -rf build. Do not retry.",
                true,
            ),
            None,
        );
        assert!(matches!(
            denied,
            Item::Command {
                status: Status::Declined,
                ..
            }
        ));
        let reviewed = tool_item(
            "t".into(),
            "write_file",
            Some(r#"{"path":"a.txt","content":"x"}"#),
            Some(Done {
                output: "blocked",
                is_error: true,
                refused: true,
            }),
            None,
        );
        assert!(matches!(
            reviewed,
            Item::Edit {
                status: Status::Declined,
                ..
            }
        ));
        // As the history keeps it: the reviewer's word is all there is.
        let kept = tool_item(
            "t".into(),
            "exec_command",
            Some(args),
            done(
                "Blocked by permission reviewer local/small: risk: high: deletes the build (denial d1).",
                true,
            ),
            None,
        );
        assert!(matches!(
            kept,
            Item::Command {
                status: Status::Declined,
                ..
            }
        ));
    }

    #[test]
    fn reads_searches_and_edits_show_what_they_touched_from_where_soul_works() {
        let cwd = Some("/work/app");
        let read = tool_item(
            "r".into(),
            "read_file",
            Some(r#"{"path":"/work/app/src/main.rs","start_line":1}"#),
            done("fn main() {}", false),
            cwd,
        );
        let Item::Command { looks, command, .. } = &read else {
            panic!("{read:?}")
        };
        assert_eq!(command, "read src/main.rs");
        assert_eq!(
            looks,
            &[Look {
                kind: LookKind::Read,
                target: "src/main.rs".into(),
                path: Some("/work/app/src/main.rs".into()),
            }]
        );
        // A path from where Soul works opens from there.
        let near = tool_item(
            "n".into(),
            "read_file",
            Some(r#"{"path":"src/lib.rs"}"#),
            None,
            cwd,
        );
        let Item::Command { looks, .. } = &near else {
            panic!("{near:?}")
        };
        assert_eq!(looks[0].path.as_deref(), Some("/work/app/src/lib.rs"));
        let picture = tool_item(
            "p".into(),
            "read_file",
            Some(r#"{"path":"shot.png"}"#),
            done("", false),
            cwd,
        );
        let Item::Command { pictures, .. } = &picture else {
            panic!()
        };
        assert_eq!(pictures.len(), 1);
        let grep = tool_item(
            "g".into(),
            "grep",
            Some(r#"{"pattern":"fn main","path":"src"}"#),
            None,
            cwd,
        );
        assert!(
            matches!(&grep, Item::Command { looks, command, status: Status::Running, .. }
            if command == "grep fn main" && looks[0].kind == LookKind::Search && looks[0].target == "fn main")
        );
        let edit = tool_item(
            "e".into(),
            "edit_file",
            Some(r#"{"file_path":"/work/app/src/lib.rs","old_string":"a\nb","new_string":"c"}"#),
            done("edited /work/app/src/lib.rs (1 replacement)", false),
            cwd,
        );
        assert_eq!(
            edit,
            Item::Edit {
                id: "e".into(),
                status: Status::Done,
                files: vec![FileEdit {
                    path: "src/lib.rs".into(),
                    added: 1,
                    removed: 2,
                    diff: "@@\n-a\n-b\n+c".into(),
                }],
            }
        );
        let write = tool_item(
            "w".into(),
            "write_file",
            Some(r#"{"path":"notes.md","content":"one\ntwo"}"#),
            None,
            cwd,
        );
        assert!(
            matches!(&write, Item::Edit { files, status: Status::Running, .. }
            if files[0].path == "notes.md" && files[0].added == 2 && files[0].diff == "@@\n+one\n+two")
        );
        // A large file written is made into no more diff than is kept.
        let line = "é".repeat(400);
        let large =
            serde_json::json!({ "path": "big.txt", "content": vec![line; 4000].join("\n") });
        let diff = edit_diff("", large["content"].as_str().unwrap());
        assert!(diff.len() <= DIFF_MADE, "{}", diff.len());
        assert!(diff.len() > DIFF_MADE - 1000, "{}", diff.len());
        assert!(diff.lines().skip(1).all(|line| line.starts_with('+')));
        let written = tool_item(
            "b".into(),
            "write_file",
            Some(&large.to_string()),
            None,
            cwd,
        );
        assert!(matches!(&written, Item::Edit { files, .. }
            if files[0].diff.len() <= DIFF_MADE && files[0].added == 4000 && files[0].removed == 0));
    }

    #[test]
    fn other_tools_say_what_they_were_asked_and_why_they_failed() {
        let detail = |item: Item| match item {
            Item::Tool { name, detail, .. } => (name, detail),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            detail(tool_item(
                "s".into(),
                "web_search",
                Some(r#"{"query":"rust 2024"}"#),
                None,
                None
            )),
            ("web_search".into(), "rust 2024".into())
        );
        assert_eq!(
            detail(tool_item(
                "f".into(),
                "web_fetch",
                Some(r#"{"url":"https://example.com/a"}"#),
                done("HTTP 404", true),
                None,
            )),
            (
                "web_fetch".into(),
                "https://example.com/a\n\nHTTP 404".into()
            )
        );
        assert_eq!(
            detail(tool_item(
                "a".into(),
                "spawn_agent",
                Some(
                    r#"{"message":"Count the words\nin every file","agent_type":"general-purpose"}"#
                ),
                None,
                None,
            )),
            ("agent".into(), "Count the words".into())
        );
        assert_eq!(
            detail(tool_item(
                "q".into(),
                "ask_user_questions",
                Some(
                    r#"{"questions":[{"id":"q1","header":"Mode","question":"Which one?","options":[{"label":"Fast"},{"label":"Safe"}]}]}"#
                ),
                None,
                None,
            )),
            ("question".into(), "Which one?\n1. Fast\n2. Safe".into())
        );
        assert_eq!(
            detail(tool_item(
                "t".into(),
                "todo_write",
                Some(
                    r#"{"todos":[{"content":"Run tests","activeForm":"Running tests","status":"in_progress"}]}"#
                ),
                done("ok", false),
                None,
            )),
            ("todo".into(), "Running tests".into())
        );
        assert_eq!(
            detail(tool_item(
                "m".into(),
                "mcp__docs__lookup",
                Some(r#"{"query":"stream events"}"#),
                done("3 pages found", false),
                None,
            )),
            (
                "docs lookup".into(),
                "stream events\n\n3 pages found".into()
            )
        );
        assert_eq!(
            detail(tool_item(
                "w".into(),
                "write_stdin",
                Some(r#"{"session_id":"7","chars":"y\n"}"#),
                done(
                    "Wall time: 1.0 seconds\nProcess exited with code 0\nOutput:\nDone.",
                    false
                ),
                None,
            )),
            ("write_stdin".into(), "> y\n\nDone.".into())
        );
        // What it was asked is not known: what came of it.
        assert_eq!(
            detail(tool_item(
                "x".into(),
                "exec_command",
                None,
                done(
                    "Wall time: 0.2 seconds\nProcess exited with code 0\nOutput:\nok",
                    false
                ),
                None,
            )),
            ("exec_command".into(), "ok".into())
        );
    }
}
