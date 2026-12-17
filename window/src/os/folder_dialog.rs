#![cfg(all(unix, not(target_os = "macos")))]

//! The folder picker on Linux and the BSDs: the xdg-desktop-portal's, and
//! when there is none, the desktop's own dialog program (kdialog, zenity).
//! Unlike the plain picker it tells "no picker could be shown" apart from
//! "the person cancelled", so the caller can offer another way in.

use crate::os::xdg_desktop_portal::{pick_folder_or_why, FolderPortalError};
use crate::FolderPickerOptions;
use futures_lite::future::FutureExt;
use futures_lite::AsyncBufReadExt;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A dialog program that exits with "cancelled" this soon never showed a
/// window a person could have answered: it could not open one.
const TOO_SOON_TO_ANSWER: Duration = Duration::from_millis(500);

pub fn try_pick_folder_async_with_options(
    options: FolderPickerOptions,
    callback: Box<dyn FnOnce(Result<Option<PathBuf>, String>) + 'static>,
) {
    promise::spawn::spawn(async move {
        callback(pick_folder(options).await);
    })
    .detach();
}

async fn pick_folder(options: FolderPickerOptions) -> Result<Option<PathBuf>, String> {
    let portal = match pick_folder_or_why(options.clone()).await {
        Ok(path) => return Ok(path),
        // A portal dialog may still be up: no second one beside it.
        Err(FolderPortalError::MayBeShown(err)) => return Err(format!("{err:#}")),
        Err(FolderPortalError::NotShown(err)) => err,
    };
    log::debug!("no portal folder picker ({portal:#}); trying the desktop's dialog");

    let mut failures = vec![format!("{portal:#}")];
    let kde = std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|desktop| desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE")));
    let dialogs = if kde {
        [Dialog::KDialog, Dialog::Zenity]
    } else {
        [Dialog::Zenity, Dialog::KDialog]
    };
    // Only a dialog that never came up hands over to the next one: once
    // one was on screen, its end is the answer.
    for dialog in dialogs {
        match run(dialog, &options).await {
            Ended::Answer(answer) => return Ok(answer),
            Ended::NotShown(err) => failures.push(err),
            Ended::Failed(err) => {
                failures.push(err);
                break;
            }
        }
    }
    Err(failures.join("; "))
}

/// How a dialog program ended.
#[derive(Debug, PartialEq)]
enum Ended {
    /// The folder chosen, or `None` for a cancel.
    Answer(Option<PathBuf>),
    /// It never came up: the next program can try.
    NotShown(String),
    /// It was up and then failed: no second dialog after it.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dialog {
    KDialog,
    Zenity,
}

impl Dialog {
    fn program(self) -> &'static str {
        match self {
            Self::KDialog => "kdialog",
            Self::Zenity => "zenity",
        }
    }

    fn command(self, options: &FolderPickerOptions) -> Command {
        let mut command = Command::new(self.program());
        match self {
            Self::KDialog => {
                command.arg("--title").arg(&options.title);
                command.arg("--getexistingdirectory");
                if let Some(directory) = &options.directory {
                    command.arg(directory);
                }
            }
            Self::Zenity => {
                command
                    .arg("--file-selection")
                    .arg("--directory")
                    .arg(format!("--title={}", options.title));
                if let Some(directory) = &options.directory {
                    // A trailing slash opens the folder itself, not its parent.
                    let mut start = directory.as_os_str().to_owned();
                    start.push("/");
                    let mut arg = std::ffi::OsString::from("--filename=");
                    arg.push(start);
                    command.arg(arg);
                }
            }
        }
        command
    }
}

/// Run one dialog program to its end.
async fn run(dialog: Dialog, options: &FolderPickerOptions) -> Ended {
    let program = dialog.program();
    let started = Instant::now();
    let mut child = match dialog
        .command(options)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return Ended::NotShown(format!("{program}: {err}")),
    };
    // Read without blocking, and close it with this future: a helper the
    // dialog started may hold its stdout open long after it is gone.
    let stdout = child
        .stdout
        .take()
        .and_then(|stdout| async_io::Async::new(stdout).ok());
    // Wait for the end on a thread of its own, so this one sleeps until then.
    let (done_tx, done_rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = done_tx.send_blocking(child.wait());
    });
    let status = match done_rx.recv().await {
        Ok(Ok(status)) => status,
        Ok(Err(err)) => return Ended::Failed(format!("{program}: {err}")),
        Err(err) => return Ended::Failed(format!("{program}: {err}")),
    };
    let ran_for = started.elapsed();
    let mut line = Vec::new();
    if let (true, Some(mut stdout)) = (status.success(), stdout) {
        // The line was written before the exit, so it is there already.
        let mut reader = futures_lite::io::BufReader::new(&mut stdout);
        async {
            let _ = reader.read_until(b'\n', &mut line).await;
        }
        .or(async {
            async_io::Timer::after(Duration::from_secs(1)).await;
        })
        .await;
    }
    answer(program, status.code(), ran_for, line)
}

/// What a dialog program's end says. Both print the folder and exit 0, and
/// exit 1 on a cancel -- or at once, when they cannot open a window. Any
/// other end is a failure: at once, of a dialog that never came up.
fn answer(program: &str, code: Option<i32>, ran_for: Duration, mut output: Vec<u8>) -> Ended {
    let shown = ran_for >= TOO_SOON_TO_ANSWER;
    match code {
        Some(0) => {
            while output.last().is_some_and(|b| matches!(b, b'\n' | b'\r')) {
                output.pop();
            }
            Ended::Answer(
                (!output.is_empty()).then(|| PathBuf::from(std::ffi::OsString::from_vec(output))),
            )
        }
        Some(1) if shown => Ended::Answer(None),
        Some(1) => Ended::NotShown(format!("{program} could not show its dialog")),
        _ if !shown => Ended::NotShown(format!("{program} failed at once ({code:?})")),
        Some(code) => Ended::Failed(format!("{program} failed with status {code}")),
        None => Ended::Failed(format!("{program} was killed by a signal")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chosen_folder_is_the_line_printed() {
        let up = Duration::from_secs(3);
        assert_eq!(
            answer("zenity", Some(0), up, b"/home/me/proj\n".to_vec()),
            Ended::Answer(Some(PathBuf::from("/home/me/proj")))
        );
        assert_eq!(
            answer("zenity", Some(0), up, b"\n".to_vec()),
            Ended::Answer(None)
        );
        // Not UTF-8, and spaces at either end: the folder's name as it is.
        assert_eq!(
            answer("kdialog", Some(0), up, b" /srv/caf\xe9 \n".to_vec()),
            Ended::Answer(Some(PathBuf::from(std::ffi::OsString::from_vec(
                b" /srv/caf\xe9 ".to_vec()
            ))))
        );
    }

    #[test]
    fn a_cancel_is_no_answer() {
        let up = Duration::from_secs(2);
        assert_eq!(
            answer("kdialog", Some(1), up, Vec::new()),
            Ended::Answer(None)
        );
    }

    #[test]
    fn a_dialog_that_never_came_up_hands_over() {
        let at_once = Duration::from_millis(15);
        for code in [Some(1), Some(255), None] {
            assert!(matches!(
                answer("zenity", code, at_once, Vec::new()),
                Ended::NotShown(_)
            ));
        }
    }

    #[test]
    fn a_dialog_that_failed_after_it_was_up_ends_the_search() {
        let up = Duration::from_secs(2);
        assert!(matches!(
            answer("zenity", Some(255), up, Vec::new()),
            Ended::Failed(_)
        ));
        // kdialog aborting on a display it cannot use, a moment in.
        assert!(matches!(
            answer("kdialog", None, Duration::from_millis(700), Vec::new()),
            Ended::Failed(_)
        ));
    }

    #[test]
    fn zenity_opens_the_start_folder_itself() {
        let options = FolderPickerOptions {
            directory: Some(PathBuf::from("/srv/code")),
            ..Default::default()
        };
        let command = Dialog::Zenity.command(&options);
        let args: Vec<_> = command.get_args().collect();
        assert!(args.contains(&std::ffi::OsStr::new("--filename=/srv/code/")));
    }
}
