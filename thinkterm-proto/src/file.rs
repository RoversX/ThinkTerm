//! A file on the machine that owns a pane, read for a client opening a
//! terminal link that names it: the path means something only over there,
//! not on the machine drawing the window.
use crate::PaneId;
use serde::{Deserialize, Serialize};

/// The most one slice holds. A file is read slice by slice, so no single
/// message is large whatever the file.
pub const MAX_SLICE: u32 = 4 << 20;

/// `length` bytes, at most [`MAX_SLICE`], of the file at `path` on the
/// machine that owns `pane_id`, from `offset`. The path is absolute. Only a
/// client asks, so it needed no codec version of its own: a server from
/// before it answers with an error.
#[derive(Deserialize, Serialize, PartialEq, Eq, Debug, Clone)]
pub struct ReadPaneFile {
    pub pane_id: PaneId,
    pub path: String,
    /// The machine the link named (a `file://host/` URL's), if it named
    /// one: the machine refuses a link naming another, whose same path
    /// would be some other file.
    pub host: Option<String>,
    pub offset: u64,
    pub length: u32,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Debug, Clone)]
pub struct ReadPaneFileResponse {
    pub pane_id: PaneId,
    pub data: Vec<u8>,
    /// The whole file's size.
    pub size: u64,
    /// Which file this is, and as it was: where it lives and when it last
    /// changed. A reader whose slices differ in it has read two files.
    pub version: u64,
}
