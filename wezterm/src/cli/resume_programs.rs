//! `thinkterm cli resume-programs …`: whether this machine starts again
//! the programs its panes ran when the panes come back after a restart, as
//! programs report it with OSC 7577; and what it keeps of them. Off until
//! turned on, on every machine; the desktop's Settings has the same switch
//! for the machine it runs on. See `mux::program_resume`.

use clap::Parser;
use std::time::SystemTime;

#[derive(Debug, Parser, Clone)]
pub struct ResumeProgramsCommand {
    #[command(subcommand)]
    sub: ResumeProgramsSubCommand,
}

#[derive(Debug, Parser, Clone)]
enum ResumeProgramsSubCommand {
    /// Show whether this machine resumes programs.
    #[command(name = "status")]
    Status,

    /// Resume programs that say how, when their pane comes back after
    /// ThinkTerm quits, the machine restarts or something crashes. Panes
    /// started from now on can report.
    #[command(name = "on")]
    On,

    /// Stop resuming programs, and delete the commands kept.
    #[command(name = "off")]
    Off,

    /// List the commands kept on this machine, newest first.
    #[command(name = "list")]
    List,

    /// Delete the commands kept on this machine; programs still running
    /// keep theirs only if they report again.
    #[command(name = "clear")]
    Clear,
}

impl ResumeProgramsCommand {
    pub fn run(&self) -> anyhow::Result<()> {
        match self.sub {
            ResumeProgramsSubCommand::Status if !mux::program_resume::supported() => {
                println!("not supported on this system: it resumes no programs");
                return Ok(());
            }
            ResumeProgramsSubCommand::Status => {}
            ResumeProgramsSubCommand::On => mux::program_resume::set_enabled(true)?,
            ResumeProgramsSubCommand::Off => mux::program_resume::set_enabled(false)?,
            ResumeProgramsSubCommand::List => {
                let saved = mux::program_resume::saved();
                if saved.is_empty() {
                    println!("no commands kept");
                }
                for record in saved {
                    let age = SystemTime::now()
                        .duration_since(record.written)
                        .map(|age| age.as_secs())
                        .unwrap_or_default();
                    println!("{}  ({} ago)", record.shown(), ago(age));
                    if let Some(cwd) = record.shown_cwd() {
                        println!("    in {cwd}");
                    }
                }
                return Ok(());
            }
            ResumeProgramsSubCommand::Clear => {
                mux::program_resume::forget_saved()?;
                println!("deleted the commands kept on this machine");
                return Ok(());
            }
        }
        if mux::program_resume::enabled() {
            println!("on: programs that say how are resumed when their pane comes back");
        } else {
            println!("off: this machine resumes no programs");
        }
        Ok(())
    }
}

fn ago(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m", secs / 60),
        3600..=86399 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}
