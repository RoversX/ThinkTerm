//! Pure-data types shared by the mux protocol (codec), the mux server and
//! every client. Moved here verbatim from `mux` and `config`, which
//! re-export them from their original paths, so the rest of the tree is
//! unaffected by the move.
//!
//! Two encodings depend on these definitions staying put, and codec's
//! `golden` test module pins both:
//! * the wire: varbincode is positional, so **field order** is the contract;
//! * saved Thread layouts: serde_json, so **field names** are the contract.
//!
//! The ids are `usize`. On the wire they travel as leb128 varints, so a
//! 32-bit peer (wasm) caps out at `u32::MAX` of them per session — accepted
//! deliberately; they are per-session counters and never get near that.

pub mod agent;
pub mod image;
pub mod client;
pub mod command;
pub mod file;
pub mod host;
pub mod keyassignment;
pub mod layout;
pub mod page;
pub mod pane;
pub mod program;
pub mod renderable;
pub mod run_state;
pub mod split;

pub use agent::{
    AgentEvidence, AgentState, AgentStatus, ProgramBlockedKind, ProgramReport, ProgramReportChild,
    ProgramReportState,
};
pub use client::{ClientId, ClientInfo};
pub use command::{CommandSpec, EnvVar};
pub use keyassignment::{PaneDirection, ScrollbackEraseMode, SpawnTabDomain};
pub use layout::{PaneEntry, PaneNode, PaneStackEntry, SerdeUrl};
pub use page::{PageEdit, PageSpec, PAGE_ARGS_LIMIT};
pub use pane::{Pattern, SearchResult};
pub use program::{ForegroundProgram, TaskReading, TaskState};
pub use renderable::{RenderableDimensions, StableCursorPosition};
pub use run_state::{PaneExit, PaneRunState, ProgramState, ShellCommands};
pub use split::{SplitDirection, SplitDirectionAndSize, SplitRequest, SplitSize};

pub type WindowId = usize;
pub type TabId = usize;
pub type PaneId = usize;
