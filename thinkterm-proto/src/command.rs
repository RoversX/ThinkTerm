use serde::{Deserialize, Serialize};

/// A command to spawn, in a form that survives the wire.
///
/// Not `portable_pty::CommandBuilder`: that type is built out of `OsString`,
/// which has no serde impl at all on wasm, and whose wire encoding is an
/// OS-tagged enum -- a unix decoder *errors* on a windows-encoded value, so
/// the cross-OS spawn it appeared to support never worked. It also carried a
/// `#[cfg(unix)]` umask field, which under positional encoding meant unix
/// and windows peers disagreed about the field count of the same struct.
///
/// Byte strings, not `String`: on unix an argv entry, an env value or a path
/// is an arbitrary byte string, and unix->unix is the path that matters.
/// The bytes carry the sender's convention:
///   * unix: the raw `OsStr` bytes, lossless;
///   * windows: utf-8 (unpaired surrogates, which a well-formed win32
///     environment cannot contain, are replaced);
///   * wasm and anything else: utf-8.
///
/// Field order is the wire contract; varbincode is positional.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    /// argv, argv[0] first. Empty means "the receiver's default program",
    /// i.e. a login shell -- `CommandBuilder::is_default_prog()`.
    pub args: Vec<Vec<u8>>,

    /// The complete environment unless the first entry is
    /// `EnvVar::HOST_BASE`. In that case the host supplies its own base
    /// environment and applies only explicit overrides. Inherited entries
    /// after the marker are defaults for older hosts.
    /// An empty list still means an intentionally empty environment.
    pub env: Vec<EnvVar>,

    /// Working directory, if the sender chose one.
    pub cwd: Option<Vec<u8>>,

    /// unix `mode_t`; `None` from senders that have no umask concept.
    /// Carried for fidelity rather than effect: every spawn path on the
    /// receiving side runs `Config::apply_cmd_defaults`, which overwrites
    /// this with the server's own saved umask.
    pub umask: Option<u32>,

    /// Whether the pty becomes the child's controlling terminal. False when
    /// spawning across a flatpak boundary.
    pub controlling_tty: bool,

    /// Whether `cwd` is a requirement (the spawn fails if it cannot be
    /// opened) or a preference (degrades to the home directory). Carried so
    /// a server refuses out loud instead of silently substituting `$HOME`
    /// for a directory the sender named on purpose.
    pub require_cwd: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct EnvVar {
    /// The name in the sender's preferred casing. The receiver derives its
    /// own case-folded lookup key from this (lowercasing on windows), so the
    /// folded key is deliberately not on the wire: it is the one piece of
    /// the old encoding that was meaningless to a differently-OS'd peer.
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    /// True when the sender inherited this rather than setting it for this
    /// spawn. Not cosmetic: it decides which variables get forwarded to an
    /// ssh host or passed through `flatpak-spawn --env=`.
    pub is_from_base_env: bool,
}

impl EnvVar {
    /// An unnamed base entry stands for the receiving machine's environment.
    /// It occupies the existing base entries' place on the wire and never
    /// becomes a variable in the child.
    pub const HOST_BASE: Self = Self {
        key: Vec::new(),
        value: Vec::new(),
        is_from_base_env: true,
    };
}

// Derived Debug would print the environment as thousands of integers into
// trace logs; render lossy strings like CommandBuilder's Debug did.
impl std::fmt::Debug for CommandSpec {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
        fmt.debug_struct("CommandSpec")
            .field(
                "args",
                &self
                    .args
                    .iter()
                    .map(|a| String::from_utf8_lossy(a))
                    .collect::<Vec<_>>(),
            )
            .field("env", &self.env)
            .field("cwd", &self.cwd.as_deref().map(String::from_utf8_lossy))
            .field("umask", &self.umask)
            .field("controlling_tty", &self.controlling_tty)
            .field("require_cwd", &self.require_cwd)
            .finish()
    }
}

impl std::fmt::Debug for EnvVar {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            fmt,
            "{}={:?}{}",
            String::from_utf8_lossy(&self.key),
            String::from_utf8_lossy(&self.value),
            if self.is_from_base_env { " (base)" } else { "" }
        )
    }
}
