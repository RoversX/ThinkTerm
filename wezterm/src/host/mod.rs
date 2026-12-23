//! `thinkterm host ...`: what ThinkTerm on another device asks of this
//! computer over ssh, beside the protocol. A host with an `sh` is asked with
//! scripts, which work whatever version it has; one without (Windows) is
//! asked with these, which say the same things in the same words
//! (`thinkterm_proto::host`). Each runs as whoever signed in over ssh, and
//! does nothing they could not do there by hand.

use clap::Parser;
use std::io::Write;
use std::path::{Path, PathBuf};

mod icons;
#[cfg(any(windows, all(test, target_os = "linux")))]
mod status;
mod upload;

#[derive(Debug, Parser, Clone)]
pub struct HostCommand {
    #[command(subcommand)]
    ask: Ask,
}

#[derive(Debug, Parser, Clone)]
enum Ask {
    /// A local Pi extension's note, received over stdin and stored privately.
    #[cfg(windows)]
    PiNote,

    /// Leave what stdin holds in the uploads folder, and print where it is.
    Upload {
        /// The file's name, as `thinkterm_proto::host::word` writes it.
        #[arg(long, value_name = "WORD", value_parser = unword)]
        name: String,
        /// How many bytes it is; nothing is kept of one that came short.
        #[arg(long)]
        size: u64,
    },

    /// Take away a file `upload` left.
    UploadRemove {
        /// Where it is, as a word.
        #[arg(value_name = "WORD", value_parser = unword)]
        path: String,
        /// For a discarded draft, require the contents that were uploaded.
        #[arg(long)]
        if_sha256: Option<String>,
    },

    /// Print the desktop's tab icon settings.
    TabIcons,

    /// Print the imported tab icon glyphs that are named.
    TabIconFiles {
        #[arg(value_name = "HASH")]
        hashes: Vec<String>,
    },

    /// Print what this computer is doing, every few seconds for a while.
    Stats {
        #[command(flatten)]
        pace: Pace,
    },

    /// Print its busiest programs, every few seconds for a while.
    Processes {
        #[command(flatten)]
        pace: Pace,
        /// Only those whose name holds this, as a word.
        #[arg(long, value_name = "WORD", value_parser = unword)]
        find: Option<String>,
    },
}

/// How often something is read, and how many times: a device that went away
/// without a word leaves nothing running here for long.
#[derive(Debug, Parser, Clone, Copy)]
struct Pace {
    /// Seconds between two readings.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u32).range(1..=60))]
    interval: u32,
    /// How many readings before it ends.
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(1..=60))]
    samples: u32,
}

/// Reads an argument that came as a word.
pub fn unword(word: &str) -> Result<String, String> {
    thinkterm_proto::host::unword(word).ok_or_else(|| "not a word another ThinkTerm wrote".into())
}

impl HostCommand {
    pub fn run(self) -> anyhow::Result<()> {
        match self.answer() {
            // Shown on the other device as it is, without a log line's head.
            Err(err) if !crate::reader_closed(&err) => {
                eprintln!("{:#}", err);
                std::process::exit(1);
            }
            answered => answered,
        }
    }

    fn answer(self) -> anyhow::Result<()> {
        let stdout = std::io::stdout();
        let mut out = std::io::BufWriter::new(stdout.lock());
        match self.ask {
            #[cfg(windows)]
            Ask::PiNote => thinkterm_agent_chat::host::pi::publish_note(std::io::stdin().lock())?,
            Ask::Upload { name, size } => {
                let path = upload::take(&uploads(), &name, size, &mut std::io::stdin().lock())?;
                writeln!(
                    out,
                    "\n{}{}",
                    thinkterm_proto::host::UPLOADED,
                    path.display()
                )
                .map_err(crate::stdout_error)?;
            }
            Ask::UploadRemove { path, if_sha256 } => {
                let folder = uploads();
                let file = Path::new(&path);
                if let Some(digest) = if_sha256 {
                    upload::discard(&folder, file, &digest)?;
                    writeln!(out, "thinkterm-discarded").map_err(crate::stdout_error)?;
                } else {
                    upload::remove(&folder, file)?;
                }
            }
            Ask::TabIcons => icons::write_settings(&config::native_settings_path(), &mut out)
                .map_err(crate::stdout_error)?,
            Ask::TabIconFiles { hashes } => {
                let folder = config::native_settings_path().with_file_name("tab-icons");
                icons::write_glyphs(&folder, &hashes, &mut out).map_err(crate::stdout_error)?
            }
            Ask::Stats { pace } => stats(pace, &mut out)?,
            Ask::Processes { pace, find } => processes(pace, find.as_deref(), &mut out)?,
        }
        out.flush().map_err(crate::stdout_error)
    }
}

/// The uploads folder, under the home of whoever signed in.
fn uploads() -> PathBuf {
    config::HOME_DIR.join(thinkterm_proto::host::UPLOADS)
}

#[cfg(windows)]
fn stats(pace: Pace, out: &mut dyn Write) -> anyhow::Result<()> {
    status::stats(pace.interval, pace.samples, out)
}

#[cfg(windows)]
fn processes(pace: Pace, find: Option<&str>, out: &mut dyn Write) -> anyhow::Result<()> {
    status::processes(pace.interval, pace.samples, find, out)
}

/// Elsewhere the system's own files and tools say it, to a script.
#[cfg(not(windows))]
fn stats(_: Pace, _: &mut dyn Write) -> anyhow::Result<()> {
    anyhow::bail!("this computer's status is read with its own tools, not with this command")
}

#[cfg(not(windows))]
fn processes(pace: Pace, _: Option<&str>, out: &mut dyn Write) -> anyhow::Result<()> {
    stats(pace, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> Result<Ask, clap::Error> {
        HostCommand::try_parse_from(args.split(' ')).map(|command| command.ask)
    }

    #[test]
    fn a_name_comes_as_a_word_and_nothing_else_is_taken() {
        let name = "it's & 100% \"mine\"; $(x).png";
        let word = thinkterm_proto::host::word(name);
        match parse(&format!("host upload --name {} --size 12", word)) {
            Ok(Ask::Upload {
                name: came,
                size: 12,
            }) => assert_eq!(came, name),
            other => panic!("{:?}", other),
        }
        assert!(parse("host upload --name a.png --size 12").is_err());
        assert!(parse(&format!("host upload --name {} --size -1", word)).is_err());
        let digest = "a3".repeat(32);
        for expected in [Some(&digest), None] {
            let check = expected.map(|hash| format!(" --if-sha256 {hash}")).unwrap_or_default();
            match parse(&format!("host upload-remove{check} {word}")) {
                Ok(Ask::UploadRemove { path, if_sha256 }) => {
                    assert_eq!(path, name);
                    assert_eq!(if_sha256.as_ref(), expected);
                }
                other => panic!("{:?}", other),
            }
        }
        match parse(&format!(
            "host processes --interval 3 --samples 20 --find {}",
            word
        )) {
            Ok(Ask::Processes { pace, find }) => {
                assert_eq!((pace.interval, pace.samples), (3, 20));
                assert_eq!(find.as_deref(), Some(name));
            }
            other => panic!("{:?}", other),
        }
        // A reading that would not end is not begun.
        assert!(parse("host stats --samples 100000").is_err());
        assert!(parse("host stats --interval 0").is_err());
    }
}
