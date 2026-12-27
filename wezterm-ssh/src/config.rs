//! Parse an ssh_config(5) formatted config file
use regex::{Captures, Regex};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub type ConfigMap = BTreeMap<String, String>;

const DEFAULT_BACKEND: &str = if cfg!(feature = "libssh-rs") {
    "libssh"
} else {
    "ssh2"
};

pub(crate) fn ssh_backend(config: &ConfigMap) -> &str {
    config
        .get("wezterm_ssh_backend")
        .map(String::as_str)
        .unwrap_or(DEFAULT_BACKEND)
}

/// ThinkTerm: set to "no", a session's libssh does not read the ssh config
/// files itself (wezterm-ssh's own reading of them still stands). For tests,
/// which would otherwise see the machine's own config.
pub const LIBSSH_READS_CONFIG: &str = "wezterm_ssh_libssh_reads_config";

/// ThinkTerm: this machine's ProgramData folder on Windows: %ProgramData%,
/// else %SystemDrive%\ProgramData. None where neither is set, as on unix.
pub(crate) fn program_data() -> Option<PathBuf> {
    std::env::var_os("ProgramData")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("SystemDrive")
                .ok()
                .filter(|drive| !drive.is_empty())
                .map(|drive| PathBuf::from(format!("{}\\ProgramData", drive)))
        })
}

/// ThinkTerm: the options whose value is a list of files, apart by white space.
const FILE_LISTS: &[&str] = &[
    "certificatefile",
    "globalknownhostsfile",
    "identityfile",
    "userknownhostsfile",
];

/// ThinkTerm: the files a list-of-files option names (IdentityFile, UserKnownHostsFile), apart
/// by white space; a path in double quotes -- one in a home folder with a space in its name,
/// say -- stays whole, without its quotes.
pub fn split_file_list(value: &str) -> Vec<String> {
    let mut files = vec![];
    let mut file = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in value.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    files.push(std::mem::take(&mut file));
                    started = false;
                }
            }
            c => {
                file.push(c);
                started = true;
            }
        }
    }
    if started {
        files.push(file);
    }
    files
}

/// ThinkTerm: `files` as a list-of-files option's value, which `split_file_list` takes apart
/// again: a path with white space in it goes in double quotes.
pub fn join_file_list(files: &[String]) -> String {
    files
        .iter()
        .map(|file| {
            if file.chars().any(char::is_whitespace) {
                format!("\"{file}\"")
            } else {
                file.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// ThinkTerm: the options whose value is a command ssh runs. ssh takes the rest of their line
/// whole, `#` and all; other values end where a comment starts (`without_comment`).
const WHOLE_LINE: &[&str] = &[
    "knownhostscommand",
    "localcommand",
    "proxycommand",
    "remotecommand",
];

/// ThinkTerm: `value` without the comment after it. As ssh reads a line since OpenSSH 8.7, a
/// `#` that starts a word outside quotes starts a comment.
fn without_comment(value: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut word_start = true;
    for (at, c) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if let Some(open) = quote {
            if c == open {
                quote = None;
            }
        } else if c == ' ' || c == '\t' {
            word_start = true;
            continue;
        } else if c == '#' && word_start {
            return value[..at].trim_end();
        } else if c == '"' || c == '\'' {
            quote = Some(c);
        }
        word_start = false;
    }
    value
}

/// ThinkTerm: whether a yes/no option's value says yes, as ssh reads one: `yes` or `true`, in
/// any case.
pub(crate) fn is_yes(value: &str) -> bool {
    value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true")
}

/// ThinkTerm: whether a yes/no option's value says no: `no` or `false`, in any case.
pub(crate) fn is_no(value: &str) -> bool {
    value.eq_ignore_ascii_case("no") || value.eq_ignore_ascii_case("false")
}

/// ThinkTerm: whether the yes/no option `key` is on in `config`.
pub(crate) fn option_is_yes(config: &ConfigMap, key: &str) -> bool {
    config.get(key).is_some_and(|value| is_yes(value))
}

/// Whether this SSH configuration requests forwarding an agent (including
/// a socket path or an environment variable naming one).
pub fn forwards_agent(config: &ConfigMap) -> bool {
    config
        .get("forwardagent")
        .is_some_and(|value| !value.is_empty() && !is_no(value))
}

/// A Pattern in a `Host` list
#[derive(Debug, PartialEq, Eq, Clone)]
struct Pattern {
    negated: bool,
    pattern: String,
    original: String,
    is_literal: bool,
}

/// Compile a glob style pattern string into a regex pattern string
fn wildcard_to_pattern(s: &str) -> (String, bool) {
    let mut pattern = String::new();
    let mut is_literal = true;
    pattern.push('^');
    for c in s.chars() {
        if c == '*' {
            pattern.push_str(".*");
            is_literal = false;
        } else if c == '?' {
            pattern.push('.');
            is_literal = false;
        } else {
            let s = regex::escape(&c.to_string());
            pattern.push_str(&s);
        }
    }
    pattern.push('$');
    (pattern, is_literal)
}

impl Pattern {
    /// Returns true if this pattern matches the provided hostname
    fn match_text(&self, hostname: &str) -> bool {
        if let Ok(re) = Regex::new(&self.pattern) {
            re.is_match(hostname)
        } else {
            false
        }
    }

    fn new(token: &str, hostname: bool) -> Self {
        let text = token.strip_prefix('!').unwrap_or(token);
        let (mut pattern, is_literal) = wildcard_to_pattern(text);
        if hostname {
            pattern.make_ascii_lowercase();
        }
        Self {
            pattern,
            is_literal,
            negated: text != token,
            original: text.to_string(),
        }
    }

    /// Returns true if hostname matches the
    /// condition specified by a list of patterns
    fn match_group(hostname: &str, patterns: &[Self]) -> bool {
        // A negation that matches rules the name out whatever else in the
        // list matches it, before or after (ssh_config(5)): `Host * !gw`
        // is every host but gw. Otherwise any match lets it in.
        let mut matched = false;
        for pat in patterns {
            if pat.match_text(hostname) {
                if pat.negated {
                    return false;
                }
                matched = true;
            }
        }
        matched
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
enum Criteria {
    Host(Vec<Pattern>),
    Unsupported,
    Not(Box<Criteria>),
    OriginalHost(Vec<Pattern>),
    User(Vec<Pattern>),
    LocalUser(Vec<Pattern>),
    All,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum Context {
    FirstPass,
    Canonical,
    Final,
}

/// Represents `Host pattern,list` stanza in the config,
/// and the options that it logically contains
#[derive(Debug, PartialEq, Eq, Clone)]
struct MatchGroup {
    criteria: Vec<Criteria>,
    context: Context,
    options: ConfigMap,
}

impl Criteria {
    fn matches(&self, hostname: &str, user: &str, local_user: &str) -> bool {
        match self {
            Self::Host(patterns) | Self::OriginalHost(patterns) => {
                Pattern::match_group(&hostname.to_ascii_lowercase(), patterns)
            }
            Self::User(patterns) => Pattern::match_group(user, patterns),
            Self::LocalUser(patterns) => Pattern::match_group(local_user, patterns),
            Self::All => true,
            Self::Not(inner) => !inner.matches(hostname, user, local_user),
            Self::Unsupported => false,
        }
    }
}

impl MatchGroup {
    fn is_match(&self, hostname: &str, user: &str, local_user: &str, context: Context) -> bool {
        self.context == context
            && self
                .criteria
                .iter()
                .all(|c| c.matches(hostname, user, local_user))
    }
}

/// Holds the ordered set of parsed options.
/// The config file semantics are that the first matching value
/// for a given option takes precedence
#[derive(Debug, PartialEq, Eq, Clone)]
struct ParsedConfigFile {
    /// options that appeared before any `Host` stanza
    options: ConfigMap,
    /// options inside a `Host` stanza
    groups: Vec<MatchGroup>,
    /// list of loaded file names
    loaded_files: Vec<PathBuf>,
}

impl ParsedConfigFile {
    fn parse(s: &str, cwd: Option<&Path>, source_file: Option<&Path>) -> Self {
        let mut options = ConfigMap::new();
        let mut groups = vec![];
        let mut loaded_files = vec![];

        if let Some(source) = source_file {
            loaded_files.push(source.to_path_buf());
        }

        Self::parse_impl(s, cwd, &mut options, &mut groups, &mut loaded_files);

        Self {
            options,
            groups,
            loaded_files,
        }
    }

    fn do_include(
        pattern: &str,
        cwd: Option<&Path>,
        options: &mut ConfigMap,
        groups: &mut Vec<MatchGroup>,
        loaded_files: &mut Vec<PathBuf>,
    ) {
        match filenamegen::Glob::new(&pattern) {
            Ok(g) => {
                match cwd
                    .as_ref()
                    .map(|p| p.to_path_buf())
                    .or_else(|| std::env::current_dir().ok())
                {
                    Some(cwd) => {
                        for path in g.walk(&cwd) {
                            let path = if path.is_absolute() {
                                path
                            } else {
                                cwd.join(path)
                            };
                            match std::fs::read_to_string(&path) {
                                Ok(data) => {
                                    loaded_files.push(path.clone());
                                    Self::parse_impl(
                                        &data,
                                        Some(&cwd),
                                        options,
                                        groups,
                                        loaded_files,
                                    );
                                }
                                Err(err) => {
                                    log::error!(
                                        "error expanding `Include {}`: unable to open {}: {:#}",
                                        pattern,
                                        path.display(),
                                        err
                                    );
                                }
                            }
                        }
                    }
                    None => {
                        log::error!(
                            "error expanding `Include {}`: unable to determine cwd",
                            pattern
                        );
                    }
                }
            }
            Err(err) => {
                log::error!("error expanding `Include {}`: {:#}", pattern, err);
            }
        }
    }

    fn parse_impl(
        s: &str,
        cwd: Option<&Path>,
        options: &mut ConfigMap,
        groups: &mut Vec<MatchGroup>,
        loaded_files: &mut Vec<PathBuf>,
    ) {
        for line in s.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if let Some(sep) = line.find(|c: char| c == '=' || c.is_whitespace()) {
                let (k, v) = line.split_at(sep);
                let k = k.trim().to_lowercase();
                // ThinkTerm: past the separator by its length, which a space other than ASCII
                // (pasted from a web page, say) has more than one byte of.
                let mut rest = v.chars();
                let separator = rest.next();
                let mut v = rest.as_str().trim();
                // ThinkTerm: `Key = value` -- white space, then the one `=` ssh allows.
                if separator != Some('=') {
                    if let Some(after) = v.strip_prefix('=') {
                        v = after.trim_start();
                    }
                }
                if !WHOLE_LINE.contains(&k.as_str()) {
                    v = without_comment(v);
                }

                // ThinkTerm: a list of files keeps the quotes of a path with a space in it, so
                // that it stays one file (`split_file_list`); other quotes go, as before.
                let file_list;
                let v = if FILE_LISTS.contains(&k.as_str()) {
                    file_list = join_file_list(&split_file_list(v));
                    file_list.as_str()
                } else if !matches!(k.as_str(), "host" | "match") {
                    v.strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(v)
                } else {
                    v
                };

                fn parse_pattern_list(v: &str, hostname: bool) -> Vec<Pattern> {
                    v.split(',')
                        .map(|p| Pattern::new(p.trim(), hostname))
                        .collect()
                }

                if k == "include" {
                    Self::do_include(v, cwd, options, groups, loaded_files);
                    continue;
                }

                if k == "host" {
                    let patterns = split_file_list(v)
                        .into_iter()
                        .take_while(|p| !p.starts_with('#'))
                        .map(|p| Pattern::new(&p, true))
                        .collect();
                    groups.push(MatchGroup {
                        criteria: vec![Criteria::Host(patterns)],
                        options: ConfigMap::new(),
                        context: Context::FirstPass,
                    });
                    continue;
                }

                if k == "match" {
                    let mut criteria = vec![];
                    let mut context = Context::FirstPass;

                    let words = split_file_list(v);
                    let mut tokens = words.iter().map(String::as_str);

                    while let Some(cname) = tokens.next() {
                        if cname.starts_with('#') {
                            break;
                        }
                        let name = cname.strip_prefix('!').unwrap_or(cname);
                        let negated = name != cname;
                        let criterion = match name.to_ascii_lowercase().as_str() {
                            "all" => Criteria::All,
                            "canonical" if !negated => {
                                context = Context::Canonical;
                                continue;
                            }
                            "final" if !negated => {
                                context = Context::Final;
                                continue;
                            }
                            "host" => Criteria::Host(parse_pattern_list(
                                tokens.next().unwrap_or(""),
                                true,
                            )),
                            "originalhost" => Criteria::OriginalHost(parse_pattern_list(
                                tokens.next().unwrap_or(""),
                                true,
                            )),
                            "user" => Criteria::User(parse_pattern_list(
                                tokens.next().unwrap_or(""),
                                false,
                            )),
                            "localuser" => Criteria::LocalUser(parse_pattern_list(
                                tokens.next().unwrap_or(""),
                                false,
                            )),
                            // An unevaluated condition cannot select a trust file.
                            // This parser does not execute Match exec commands.
                            _ => {
                                criteria.push(Criteria::Unsupported);
                                break;
                            }
                        };
                        criteria.push(if negated {
                            Criteria::Not(Box::new(criterion))
                        } else {
                            criterion
                        });
                    }

                    groups.push(MatchGroup {
                        criteria,
                        options: ConfigMap::new(),
                        context,
                    });
                    continue;
                }

                fn add_option(options: &mut ConfigMap, k: String, v: &str) {
                    // Of ProxyCommand and ProxyJump, the first in the stanza
                    // keeps the other from taking effect: decided here, as
                    // the map does not keep the order they came in.
                    let rival = match k.as_str() {
                        "proxycommand" => Some("proxyjump"),
                        "proxyjump" => Some("proxycommand"),
                        _ => None,
                    };
                    if rival.is_some_and(|rival| options.contains_key(rival)) {
                        return;
                    }
                    // first option wins in ssh_config, except for identityfile
                    // which explicitly allows multiple entries to combine together
                    let is_identity_file = k == "identityfile";
                    options
                        .entry(k)
                        .and_modify(|e| {
                            if is_identity_file {
                                e.push(' ');
                                e.push_str(v);
                            }
                        })
                        .or_insert_with(|| v.to_string());
                }

                if let Some(group) = groups.last_mut() {
                    add_option(&mut group.options, k, v);
                } else {
                    add_option(options, k, v);
                }
            }
        }
    }

    /// Apply configuration values that match the specified hostname to target,
    /// but only if a given key is not already present in target, because the
    /// semantics are that the first match wins
    fn apply_matches(
        &self,
        hostname: &str,
        user: &str,
        local_user: &str,
        context: Context,
        target: &mut ConfigMap,
    ) -> bool {
        let mut needs_reparse = false;

        for (k, v) in &self.options {
            insert_obtained(target, k, v);
        }
        for group in &self.groups {
            if group.context != Context::FirstPass {
                needs_reparse = true;
            }
            let remote_user = target.get("user").map(String::as_str).unwrap_or(user);
            if group.is_match(hostname, remote_user, local_user, context) {
                for (k, v) in &group.options {
                    insert_obtained(target, k, v);
                }
            }
        }

        needs_reparse
    }
}

/// Puts an option found in a config file into `target`, unless an earlier
/// value of it is there already: the first obtained value is the one used.
/// ProxyCommand and ProxyJump go together that way too: whichever is
/// obtained first keeps the other from taking effect (ssh_config(5)).
fn insert_obtained(target: &mut ConfigMap, key: &str, value: &str) {
    let rival = match key {
        "proxycommand" => Some("proxyjump"),
        "proxyjump" => Some("proxycommand"),
        _ => None,
    };
    if rival.is_some_and(|rival| target.contains_key(rival)) {
        return;
    }
    target
        .entry(key.to_string())
        .or_insert_with(|| value.to_string());
}

/// A context for resolving configuration values.
/// Holds a combination of environment and token expansion state,
/// as well as the set of configs that should be consulted.
#[derive(Debug, Clone)]
pub struct Config {
    config_files: Vec<ParsedConfigFile>,
    options: ConfigMap,
    tokens: ConfigMap,
    environment: Option<ConfigMap>,
}

impl Config {
    /// Create a new context without any config files loaded
    pub fn new() -> Self {
        Self {
            config_files: vec![],
            options: ConfigMap::new(),
            tokens: ConfigMap::new(),
            environment: None,
        }
    }

    /// Assign a fake environment map, useful for testing.
    /// The environment is used to expand certain values
    /// from the config.
    pub fn assign_environment(&mut self, env: ConfigMap) {
        self.environment.replace(env);
    }

    /// Assigns token names and expansions for use with a number of
    /// options.  The names and expansions are specified
    /// by `man 5 ssh_config`
    pub fn assign_tokens(&mut self, tokens: ConfigMap) {
        self.tokens = tokens;
    }

    /// Assign the value for an option.
    /// This is logically equivalent to the user specifying command
    /// line options to override config values.
    /// These values take precedence over any values found in config files.
    pub fn set_option<K: AsRef<str>, V: AsRef<str>>(&mut self, key: K, value: V) {
        self.options
            .insert(key.as_ref().to_lowercase(), value.as_ref().to_string());
    }

    /// Parse `config_string` as if it were the contents of an `ssh_config` file,
    /// and add that to the list of configs.
    pub fn add_config_string(&mut self, config_string: &str) {
        self.config_files
            .push(ParsedConfigFile::parse(config_string, None, None));
    }

    /// Open `path`, read its contents and parse it as an `ssh_config` file,
    /// adding that to the list of configs
    pub fn add_config_file<P: AsRef<Path>>(&mut self, path: P) {
        if let Ok(data) = std::fs::read_to_string(path.as_ref()) {
            self.config_files.push(ParsedConfigFile::parse(
                &data,
                path.as_ref().parent(),
                Some(path.as_ref()),
            ));
        }
    }

    /// This context for another host than the one its options were set for:
    /// the same files and environment, none of the overrides (see
    /// [`Config::set_option`]), which, as on ssh's command line, were for
    /// that host alone.
    pub(crate) fn for_another_host(&self) -> Self {
        let mut config = self.clone();
        config.options.clear();
        config
    }

    /// Add `~/.ssh/config` and the system-wide file to the list of configs:
    /// `/etc/ssh/ssh_config`, or on Windows `ssh\ssh_config` in this
    /// machine's ProgramData ([`program_data`]).
    pub fn add_default_config_files(&mut self) {
        if let Some(home) = dirs_next::home_dir() {
            self.add_config_file(home.join(".ssh").join("config"));
        }
        if cfg!(windows) {
            // Not "/etc/ssh/ssh_config": on Windows that is \etc\ssh on the
            // current drive, a folder any local user may create, and the
            // file can name a ProxyCommand (libssh's CVE-2025-14821 is the
            // same mistake).
            if let Some(dir) = program_data() {
                self.add_config_file(dir.join("ssh").join("ssh_config"));
            }
        } else {
            self.add_config_file("/etc/ssh/ssh_config");
        }
    }

    fn resolve_local_host(&self, include_domain_name: bool) -> String {
        let hostname = if cfg!(test) {
            // Use a fixed and plausible name for the local hostname
            // when running tests.  This isn't an ideal solution, but
            // it is convenient and sufficient at the time of writing
            "localhost".to_string()
        } else {
            gethostname::gethostname().to_string_lossy().to_string()
        };

        if include_domain_name {
            hostname
        } else {
            match hostname.split_once('.') {
                Some((hostname, _domain)) => hostname.to_string(),
                None => hostname,
            }
        }
    }

    fn resolve_local_user(&self) -> String {
        for user in &["USER", "USERNAME"] {
            if let Some(user) = self.resolve_env(user) {
                return user;
            }
        }
        "unknown-user".to_string()
    }

    /// Resolve the configuration for a given host.
    /// The returned map will expand environment and tokens for options
    /// where that is specified.
    /// Note that in some configurations, the config should be parsed once
    /// to resolve the main configuration, and then based on some options
    /// (such as CanonicalHostname), the tokens should be updated and
    /// the config parsed a second time in order for value expansion
    /// to have the same results as `ssh`.
    pub fn for_host<H: AsRef<str>>(&self, host: H) -> ConfigMap {
        self.for_host_with_default_backend(host.as_ref(), DEFAULT_BACKEND)
    }

    /// A jump host may inherit its backend from the destination.
    pub(crate) fn for_host_with_default_backend(
        &self,
        host: &str,
        default_backend: &str,
    ) -> ConfigMap {
        self.resolve_host(host, default_backend, false)
    }

    /// The catalog already has the exact fingerprint for this system.
    /// Keep a user's explicitly configured files as additional checks,
    /// even if they happen to have the same names as the defaults.
    pub fn for_pinned_host(&self, host: &str) -> ConfigMap {
        self.resolve_host(host, DEFAULT_BACKEND, true)
    }

    fn resolve_host(&self, host: &str, default_backend: &str, pinned: bool) -> ConfigMap {
        let local_user = self.resolve_local_user();
        // The user signed in as, where it was given ahead of the files, as
        // `ssh -l` gives it: `Match user` is about that one.
        let target_user = &self
            .options
            .get("user")
            .cloned()
            .unwrap_or_else(|| local_user.clone());

        let mut result = self.options.clone();
        let mut needs_reparse = false;

        for config in &self.config_files {
            if config.apply_matches(
                host,
                target_user,
                &local_user,
                Context::FirstPass,
                &mut result,
            ) {
                needs_reparse = true;
            }
        }

        if needs_reparse {
            log::debug!(
                "ssh configuration uses options that require two-phase \
                parsing, which isn't supported"
            );
        }

        let mut token_map = self.tokens.clone();
        token_map.insert("%h".to_string(), host.to_string());
        result
            .entry("hostname".to_string())
            .and_modify(|curr| {
                if let Some(tokens) = self.should_expand_tokens("hostname") {
                    self.expand_tokens(curr, tokens, &token_map);
                }
            })
            .or_insert_with(|| host.to_string());
        token_map.insert("%h".to_string(), result["hostname"].to_string());
        token_map.insert("%n".to_string(), host.to_string());
        // %r is the remote user name: a `User` the files give counts.
        token_map.insert(
            "%r".to_string(),
            result
                .get("user")
                .cloned()
                .unwrap_or_else(|| target_user.to_string()),
        );
        token_map.insert(
            "%p".to_string(),
            result
                .get("port")
                .map(|p| p.to_string())
                .unwrap_or_else(|| "22".to_string()),
        );

        for (k, v) in &mut result {
            if let Some(tokens) = self.should_expand_tokens(k) {
                if FILE_LISTS.contains(&k.as_str()) {
                    // ThinkTerm: each file of a list on its own, so that a home folder with a
                    // space in it leaves each path whole.
                    let mut files = split_file_list(v);
                    for file in &mut files {
                        self.expand_tokens(file, tokens, &token_map);
                    }
                    *v = join_file_list(&files);
                } else {
                    self.expand_tokens(v, tokens, &token_map);
                }
            }

            if self.should_expand_environment(k) {
                self.expand_environment(v);
            }
        }

        result
            .entry("port".to_string())
            .or_insert_with(|| "22".to_string());

        result
            .entry("user".to_string())
            .or_insert_with(|| target_user.clone());

        if !result.contains_key("userknownhostsfile") {
            if let Some(home) = self.resolve_home() {
                let files = if pinned {
                    // Preserve libssh's preference for algorithms already
                    // seen at this address. History never authorizes a pin.
                    result.insert(
                        crate::HOST_KEY_HISTORY.into(),
                        format!("{home}/.ssh/known_hosts"),
                    );
                    vec![format!("{home}/.ssh/known_hosts.thinkterm-systems")]
                } else {
                    vec![
                        format!("{home}/.ssh/known_hosts"),
                        format!("{home}/.ssh/known_hosts2"),
                    ]
                };
                result.insert("userknownhostsfile".to_string(), join_file_list(&files));
            }
        }

        if !result.contains_key("identityfile") {
            if let Some(home) = self.resolve_home() {
                let backend = result
                    .get("wezterm_ssh_backend")
                    .map_or(default_backend, String::as_str);
                let mut files = Vec::new();
                // libssh ends public-key authentication if it encounters a DSA key.
                if backend == "ssh2" {
                    files.push(format!("{home}/.ssh/id_dsa"));
                }
                for name in ["id_ecdsa", "id_ed25519", "id_rsa"] {
                    files.push(format!("{home}/.ssh/{name}"));
                }
                result.insert("identityfile".to_string(), join_file_list(&files));
            }
        }

        if !result.contains_key("identityagent") {
            if let Some(sock_path) = self.resolve_env("SSH_AUTH_SOCK") {
                result.insert("identityagent".to_string(), sock_path);
            }
        }

        result
    }

    /// Return true if a given option name is subject to environment variable
    /// expansion.
    fn should_expand_environment(&self, key: &str) -> bool {
        match key {
            "certificatefile" | "controlpath" | "forwardagent" | "identityagent"
            | "identityfile" | "userknownhostsfile" | "localforward" | "remoteforward" => true,
            _ => false,
        }
    }

    /// Returns a set of tokens that should be expanded for a given option name
    fn should_expand_tokens(&self, key: &str) -> Option<&[&str]> {
        match key {
            "certificatefile" | "controlpath" | "forwardagent" | "identityagent"
            | "identityfile" | "localforward" | "remotecommand" | "remoteforward"
            | "userknownhostsfile" => {
                Some(&["%C", "%d", "%h", "%i", "%L", "%l", "%n", "%p", "%r", "%u"])
            }
            "hostname" => Some(&["%h"]),
            "localcommand" => Some(&[
                "%C", "%d", "%h", "%i", "%k", "%L", "%l", "%n", "%p", "%r", "%T", "%u",
            ]),
            "proxycommand" => Some(&["%h", "%n", "%p", "%r"]),
            _ => None,
        }
    }

    /// Resolve the home directory.
    /// For the sake of unit testing, this will look for HOME in the provided
    /// environment override before asking the system for the home directory.
    fn resolve_home(&self) -> Option<String> {
        if let Some(env) = self.environment.as_ref() {
            if let Some(home) = env.get("HOME") {
                return Some(home.to_string());
            }
        }
        if let Some(home) = dirs_next::home_dir() {
            if let Some(home) = home.to_str() {
                return Some(home.to_string());
            }
        }
        None
    }

    fn resolve_uid(&self) -> String {
        #[cfg(test)]
        if let Some(env) = self.environment.as_ref() {
            // For testing purposes only, allow pretending that we
            // have a specific fixed UID so that test expectations
            // are easier to handle with snapshots
            if let Some(uid) = env.get("WEZTERM_SSH_UID") {
                return uid.to_string();
            }
        }

        #[cfg(unix)]
        {
            let uid = unsafe { libc::getuid() };
            return uid.to_string();
        }

        #[cfg(not(unix))]
        {
            String::new()
        }
    }

    /// Perform token substitution
    fn expand_tokens(&self, value: &mut String, tokens: &[&str], token_map: &ConfigMap) {
        let orig_value = value.to_string();
        for &t in tokens {
            if let Some(v) = token_map.get(t) {
                *value = value.replace(t, v);
            } else if t == "%i" {
                *value = value.replace(t, &self.resolve_uid());
            } else if t == "%u" {
                *value = value.replace(t, &self.resolve_local_user());
            } else if t == "%l" {
                *value = value.replace(t, &self.resolve_local_host(false));
            } else if t == "%L" {
                *value = value.replace(t, &self.resolve_local_host(true));
            } else if t == "%d" {
                if let Some(home) = self.resolve_home() {
                    let mut items = value
                        .split_whitespace()
                        .map(|s| s.to_string())
                        .collect::<Vec<String>>();
                    for item in &mut items {
                        if item.starts_with("~/") {
                            item.replace_range(0..1, &home);
                        } else {
                            *item = item.replace(t, &home);
                        }
                    }
                    *value = items.join(" ");
                }
            } else if t == "%j" {
                // %j: The contents of the ProxyJump option, or the empty string if this option is unset
                // We don't directly support ProxyJump, and this %j token referencing
                // may technically put this into two-phase evaluation territory which
                // we don't support.
                // Let's silently gloss over this and treat this token as the empty
                // string.
                // Someone in the future will probably curse this.
                *value = value.replace(t, "");
            } else if t == "%T" {
                // %T: The local tun(4) or tap(4) network interface assigned if tunnel
                // forwarding was requested, or "NONE" otherwise.
                // We don't support this function, so it is always NONE
                *value = value.replace(t, "NONE");
            } else if t == "%C" && value.contains("%C") {
                // %C: Hash of %l%h%p%r%j
                use sha2::Digest;
                let mut c_value = "%l%h%p%r%j".to_string();
                self.expand_tokens(&mut c_value, tokens, token_map);
                let hashed = hex::encode(sha2::Sha256::digest(&c_value.as_bytes()));
                *value = value.replace("%C", &hashed);
            } else if value.contains(t) {
                log::warn!("Unsupported token {t} when evaluating `{orig_value}`");
            }
        }

        *value = value.replace("%%", "%");
    }

    /// Resolve an environment variable; if an override is set use that,
    /// otherwise read from the real environment.
    fn resolve_env(&self, name: &str) -> Option<String> {
        if let Some(env) = self.environment.as_ref() {
            env.get(name).cloned()
        } else {
            std::env::var(name).ok()
        }
    }

    /// Look for `${NAME}` and substitute the value of the `NAME` env var
    /// into the provided string.
    fn expand_environment(&self, value: &mut String) {
        let re = Regex::new(r#"\$\{([a-zA-Z_][a-zA-Z_0-9]+)\}"#).unwrap();
        *value = re
            .replace_all(value, |caps: &Captures| -> String {
                if let Some(rep) = self.resolve_env(&caps[1]) {
                    rep
                } else {
                    caps[0].to_string()
                }
            })
            .to_string();
    }

    /// Returns the list of file names that were loaded as part of parsing
    /// the ssh config
    pub fn loaded_config_files(&self) -> Vec<PathBuf> {
        let mut files = vec![];

        for config in &self.config_files {
            for file in &config.loaded_files {
                if !files.contains(file) {
                    files.push(file.to_path_buf());
                }
            }
        }

        files
    }

    /// Returns the list of host names that have defined ssh config entries.
    /// The host names are literal (non-pattern), non-negated hosts extracted
    /// from `Host` and `Match` stanzas in the ssh config.
    pub fn enumerate_hosts(&self) -> Vec<String> {
        let mut hosts = vec![];

        for config in &self.config_files {
            for group in &config.groups {
                for c in &group.criteria {
                    if let Criteria::Host(patterns) = c {
                        for pattern in patterns {
                            if pattern.is_literal && !pattern.negated {
                                if !hosts.contains(&pattern.original) {
                                    hosts.push(pattern.original.clone());
                                }
                            }
                        }
                    }
                }
            }
        }

        hosts
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use k9::snapshot;

    #[test]
    fn parse_keepalive() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host foo
            ServerAliveInterval 60
            "#,
        );
        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        let opts = config.for_host_with_default_backend("foo", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "foo",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "serveraliveinterval": "60",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    // ThinkTerm: as `ssh` does, a UserKnownHostsFile written with `~` or `%d` names the file in
    // the home folder, not one under wherever the program was started.
    #[test]
    fn user_known_hosts_files_are_expanded() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host foo
            UserKnownHostsFile ~/.ssh/known_hosts %d/.ssh/known_hosts_%h
            "#,
        );
        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        let opts = config.for_host("foo");
        assert_eq!(
            opts.get("userknownhostsfile").map(String::as_str),
            Some("/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts_foo")
        );
    }

    // ThinkTerm: a home folder with a space in its name -- common on Windows -- leaves each file
    // of a list whole: the defaults, `~` and `%d`, and a quoted path in the file alike.
    #[test]
    fn a_home_with_a_space_leaves_each_file_whole() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host listed
            UserKnownHostsFile ~/.ssh/known_hosts "%d/My Keys/known_hosts"
            IdentityFile "/keys/a key"
            IdentityFile ~/.ssh/id_work
        "#,
        );
        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/Ada Lovelace".to_string());
        fake_env.insert("USER".to_string(), "ada".to_string());
        config.assign_environment(fake_env);

        let defaults = config.for_host_with_default_backend("other", "libssh");
        assert_eq!(
            split_file_list(&defaults["userknownhostsfile"]),
            [
                "/home/Ada Lovelace/.ssh/known_hosts",
                "/home/Ada Lovelace/.ssh/known_hosts2"
            ]
        );
        assert_eq!(split_file_list(&defaults["identityfile"]).len(), 3);
        assert!(split_file_list(&defaults["identityfile"])
            .iter()
            .all(|file| file.starts_with("/home/Ada Lovelace/.ssh/id_")));

        let listed = config.for_host("listed");
        assert_eq!(
            split_file_list(&listed["userknownhostsfile"]),
            [
                "/home/Ada Lovelace/.ssh/known_hosts",
                "/home/Ada Lovelace/My Keys/known_hosts"
            ]
        );
        assert_eq!(
            split_file_list(&listed["identityfile"]),
            ["/keys/a key", "/home/Ada Lovelace/.ssh/id_work"]
        );
    }

    #[test]
    fn global_known_hosts_accepts_openssh_option_separators() {
        for separator in [" ", "=", "= ", " =", " = ", "\t=\t"] {
            let mut config = Config::new();
            config.add_config_string(&format!(
                "GlobalKnownHostsFile{separator}\"C:/Corp SSH/hosts=prod\" C:/Corp/backup"
            ));
            let host = config.for_host("example");
            assert_eq!(
                split_file_list(&host["globalknownhostsfile"]),
                ["C:/Corp SSH/hosts=prod", "C:/Corp/backup"],
                "separator {:?}",
                separator
            );
        }
    }

    #[test]
    fn trust_files_follow_match_conditions() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
            Host work
                User alice
            Match !user alice
                GlobalKnownHostsFile = C:/Corp/other
            Match !exec "ignored command"
                GlobalKnownHostsFile = C:/Corp/exec
            Match user alice unknown-condition argument
                GlobalKnownHostsFile = C:/Corp/unknown
            Match all
                GlobalKnownHostsFile = C:/Corp/hosts
        "#,
        );
        assert_eq!(
            config.for_host("work")["globalknownhostsfile"],
            "C:/Corp/hosts"
        );
        config.set_option("user", "bob");
        assert_eq!(
            config.for_host("work")["globalknownhostsfile"],
            "C:/Corp/other"
        );
    }

    #[test]
    fn quoted_hosts_select_pins_without_folding_usernames() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
            Host "BUILD" "staging"
                User Alice
            Match host "BUILD,STAGING" user alice
                GlobalKnownHostsFile = C:/Corp/lowercase-user
            Match host "BUILD,STAGING" user Alice
                GlobalKnownHostsFile = C:/Corp/hosts
        "#,
        );
        for host in ["build", "STAGING"] {
            assert_eq!(
                config.for_host(host)["globalknownhostsfile"],
                "C:/Corp/hosts"
            );
        }
    }

    #[test]
    fn libssh_omits_dsa_only_from_its_default_identities() {
        let mut config = Config::new();
        config.assign_environment(ConfigMap::from([("HOME".into(), "/home/me".into())]));
        config.add_config_string(
            "Host listed\n IdentityFile ~/.ssh/id_dsa\n IdentityFile ~/.ssh/id_work",
        );
        config.set_option("wezterm_ssh_backend", "libssh");
        assert_eq!(
            split_file_list(&config.for_host("defaults")["identityfile"]),
            [
                "/home/me/.ssh/id_ecdsa",
                "/home/me/.ssh/id_ed25519",
                "/home/me/.ssh/id_rsa"
            ]
        );
        assert_eq!(
            split_file_list(&config.for_host("listed")["identityfile"]),
            ["/home/me/.ssh/id_dsa", "/home/me/.ssh/id_work"]
        );
        config.set_option("wezterm_ssh_backend", "ssh2");
        assert_eq!(
            split_file_list(&config.for_host("defaults")["identityfile"])[0],
            "/home/me/.ssh/id_dsa"
        );
    }

    #[test]
    fn file_lists_split_at_white_space_outside_quotes() {
        assert_eq!(
            split_file_list(r#" a  "b c"   d"e f"g "" "#),
            ["a", "b c", "de fg", ""]
        );
        let files = vec!["/x y/z".to_string(), "/plain".to_string()];
        assert_eq!(join_file_list(&files), r#""/x y/z" /plain"#);
        assert_eq!(split_file_list(&join_file_list(&files)), files);
    }

    #[test]
    fn parse_proxy_command_tokens() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host foo
            ProxyCommand /usr/bin/corp-ssh-helper -dst_username=%r %h %p
            Port 2222
            "#,
        );
        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        let opts = config.for_host_with_default_backend("foo", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "foo",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "2222",
    "proxycommand": "/usr/bin/corp-ssh-helper -dst_username=me foo 2222",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn parse_proxy_command() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host foo
            ProxyCommand /usr/bin/ssh-proxy-helper -oX=Y host 22
            "#,
        );

        snapshot!(
            &config,
            r#"
Config {
    config_files: [
        ParsedConfigFile {
            options: {},
            groups: [
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^foo$",
                                    original: "foo",
                                    is_literal: true,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "proxycommand": "/usr/bin/ssh-proxy-helper -oX=Y host 22",
                    },
                },
            ],
            loaded_files: [],
        },
    ],
    options: {},
    tokens: {},
    environment: None,
}
"#
        );
    }

    #[test]
    fn misc_tokens() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        fake_env.insert("WEZTERM_SSH_UID".to_string(), "1000".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        Host target-host
            LocalCommand C=%C d=%d h=%h i=%i L=%L l=%L n=%n p=%p r=%r T=%T u=%u
            "#,
        );

        let opts = config.for_host_with_default_backend("target-host", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "target-host",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "localcommand": "C=8de28522efb92214d9c442ea0402863e34d095a4006467ad9136a48e930870ea d=/home/me h=target-host i=1000 L=localhost l=localhost n=target-host p=22 r=me T=NONE u=me",
    "port": "22",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn parse_user() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        Host foo
            HostName 10.0.0.1
            User foo
            IdentityFile "%d/.ssh/id_pub.dsa"
            "#,
        );

        snapshot!(
            &config,
            r#"
Config {
    config_files: [
        ParsedConfigFile {
            options: {},
            groups: [
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^foo$",
                                    original: "foo",
                                    is_literal: true,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "hostname": "10.0.0.1",
                        "identityfile": "%d/.ssh/id_pub.dsa",
                        "user": "foo",
                    },
                },
            ],
            loaded_files: [],
        },
    ],
    options: {},
    tokens: {},
    environment: Some(
        {
            "HOME": "/home/me",
            "USER": "me",
        },
    ),
}
"#
        );

        let opts = config.for_host("foo");
        snapshot!(
            opts,
            r#"
{
    "hostname": "10.0.0.1",
    "identityfile": "/home/me/.ssh/id_pub.dsa",
    "port": "22",
    "user": "foo",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn hostname_expansion() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        Host foo0 foo1 foo2
            HostName server-%h
            "#,
        );

        let opts = config.for_host_with_default_backend("foo0", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "server-foo0",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host_with_default_backend("foo1", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "server-foo1",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host_with_default_backend("foo2", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "server-foo2",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn parse_proxy_command_hostname_expansion() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        Host foo
            HostName server-%h
            ProxyCommand nc -x localhost:1080 %h %p
            "#,
        );

        let opts = config.for_host_with_default_backend("foo", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "server-foo",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "proxycommand": "nc -x localhost:1080 server-foo 22",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn multiple_identityfile() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        Host foo
            HostName 10.0.0.1
            User foo
            IdentityFile "~/.ssh/id_pub.dsa"
            IdentityFile "~/.ssh/id_pub.rsa"
            "#,
        );

        let opts = config.for_host("foo");
        snapshot!(
            opts,
            r#"
{
    "hostname": "10.0.0.1",
    "identityfile": "/home/me/.ssh/id_pub.dsa /home/me/.ssh/id_pub.rsa",
    "port": "22",
    "user": "foo",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn sub_tilde() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        Host foo
            HostName 10.0.0.1
            User foo
            IdentityFile "~/.ssh/id_pub.dsa"
            "#,
        );

        let opts = config.for_host("foo");
        snapshot!(
            opts,
            r#"
{
    "hostname": "10.0.0.1",
    "identityfile": "/home/me/.ssh/id_pub.dsa",
    "port": "22",
    "user": "foo",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn parse_match() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        # I am a comment
        Something first
        # the prior Something takes precedence
        Something ignored
        Match Host 192.168.1.8,wopr
            FowardAgent yes
            IdentityFile "%d/.ssh/id_pub.dsa"

        Match Host !a.b,*.b User fred
            ForwardAgent no
            IdentityAgent "${HOME}/.ssh/agent"

        Match Host !a.b,*.b User me
            ForwardAgent no
            IdentityAgent "${HOME}/.ssh/agent-me"

        Host *
            Something  else
            "#,
        );

        snapshot!(
            &config,
            r#"
Config {
    config_files: [
        ParsedConfigFile {
            options: {
                "something": "first",
            },
            groups: [
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^192\\.168\\.1\\.8$",
                                    original: "192.168.1.8",
                                    is_literal: true,
                                },
                                Pattern {
                                    negated: false,
                                    pattern: "^wopr$",
                                    original: "wopr",
                                    is_literal: true,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "fowardagent": "yes",
                        "identityfile": "%d/.ssh/id_pub.dsa",
                    },
                },
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: true,
                                    pattern: "^a\\.b$",
                                    original: "a.b",
                                    is_literal: true,
                                },
                                Pattern {
                                    negated: false,
                                    pattern: "^.*\\.b$",
                                    original: "*.b",
                                    is_literal: false,
                                },
                            ],
                        ),
                        User(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^fred$",
                                    original: "fred",
                                    is_literal: true,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "forwardagent": "no",
                        "identityagent": "${HOME}/.ssh/agent",
                    },
                },
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: true,
                                    pattern: "^a\\.b$",
                                    original: "a.b",
                                    is_literal: true,
                                },
                                Pattern {
                                    negated: false,
                                    pattern: "^.*\\.b$",
                                    original: "*.b",
                                    is_literal: false,
                                },
                            ],
                        ),
                        User(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^me$",
                                    original: "me",
                                    is_literal: true,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "forwardagent": "no",
                        "identityagent": "${HOME}/.ssh/agent-me",
                    },
                },
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^.*$",
                                    original: "*",
                                    is_literal: false,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "something": "else",
                    },
                },
            ],
            loaded_files: [],
        },
    ],
    options: {},
    tokens: {},
    environment: Some(
        {
            "HOME": "/home/me",
            "USER": "me",
        },
    ),
}
"#
        );

        snapshot!(
            config.enumerate_hosts(),
            r#"
[
    "192.168.1.8",
    "wopr",
]
"#
        );

        let opts = config.for_host_with_default_backend("random", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "random",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host("192.168.1.8");
        snapshot!(
            opts,
            r#"
{
    "fowardagent": "yes",
    "hostname": "192.168.1.8",
    "identityfile": "/home/me/.ssh/id_pub.dsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host_with_default_backend("a.b", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "a.b",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host_with_default_backend("b.b", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "forwardagent": "no",
    "hostname": "b.b",
    "identityagent": "/home/me/.ssh/agent-me",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/fred".to_string());
        fake_env.insert("USER".to_string(), "fred".to_string());
        config.assign_environment(fake_env);

        let opts = config.for_host_with_default_backend("b.b", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "forwardagent": "no",
    "hostname": "b.b",
    "identityagent": "/home/fred/.ssh/agent",
    "identityfile": "/home/fred/.ssh/id_dsa /home/fred/.ssh/id_ecdsa /home/fred/.ssh/id_ed25519 /home/fred/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "fred",
    "userknownhostsfile": "/home/fred/.ssh/known_hosts /home/fred/.ssh/known_hosts2",
}
"#
        );
    }

    #[test]
    fn parse_simple() {
        let mut config = Config::new();

        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        config.assign_environment(fake_env);

        config.add_config_string(
            r#"
        # I am a comment
        Something first
        # the prior Something takes precedence
        Something ignored
        Host 192.168.1.8 wopr
            FowardAgent yes
            IdentityFile "%d/.ssh/id_pub.dsa"

        Host !a.b *.b
            ForwardAgent no
            IdentityAgent "${HOME}/.ssh/agent"

        Host *
            Something  else
            "#,
        );

        snapshot!(
            &config,
            r#"
Config {
    config_files: [
        ParsedConfigFile {
            options: {
                "something": "first",
            },
            groups: [
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^192\\.168\\.1\\.8$",
                                    original: "192.168.1.8",
                                    is_literal: true,
                                },
                                Pattern {
                                    negated: false,
                                    pattern: "^wopr$",
                                    original: "wopr",
                                    is_literal: true,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "fowardagent": "yes",
                        "identityfile": "%d/.ssh/id_pub.dsa",
                    },
                },
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: true,
                                    pattern: "^a\\.b$",
                                    original: "a.b",
                                    is_literal: true,
                                },
                                Pattern {
                                    negated: false,
                                    pattern: "^.*\\.b$",
                                    original: "*.b",
                                    is_literal: false,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "forwardagent": "no",
                        "identityagent": "${HOME}/.ssh/agent",
                    },
                },
                MatchGroup {
                    criteria: [
                        Host(
                            [
                                Pattern {
                                    negated: false,
                                    pattern: "^.*$",
                                    original: "*",
                                    is_literal: false,
                                },
                            ],
                        ),
                    ],
                    context: FirstPass,
                    options: {
                        "something": "else",
                    },
                },
            ],
            loaded_files: [],
        },
    ],
    options: {},
    tokens: {},
    environment: Some(
        {
            "HOME": "/home/me",
            "USER": "me",
        },
    ),
}
"#
        );

        let opts = config.for_host_with_default_backend("random", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "random",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host("192.168.1.8");
        snapshot!(
            opts,
            r#"
{
    "fowardagent": "yes",
    "hostname": "192.168.1.8",
    "identityfile": "/home/me/.ssh/id_pub.dsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host_with_default_backend("a.b", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "hostname": "a.b",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );

        let opts = config.for_host_with_default_backend("b.b", "ssh2");
        snapshot!(
            opts,
            r#"
{
    "forwardagent": "no",
    "hostname": "b.b",
    "identityagent": "/home/me/.ssh/agent",
    "identityfile": "/home/me/.ssh/id_dsa /home/me/.ssh/id_ecdsa /home/me/.ssh/id_ed25519 /home/me/.ssh/id_rsa",
    "port": "22",
    "something": "first",
    "user": "me",
    "userknownhostsfile": "/home/me/.ssh/known_hosts /home/me/.ssh/known_hosts2",
}
"#
        );
    }

    fn me(config: &mut Config) {
        let mut fake_env = ConfigMap::new();
        fake_env.insert("HOME".to_string(), "/home/me".to_string());
        fake_env.insert("USER".to_string(), "me".to_string());
        fake_env.insert("AGENTS".to_string(), "/run/agents".to_string());
        config.assign_environment(fake_env);
    }

    // ThinkTerm: as OpenSSH reads a line (checked against 10.2's `ssh -G`): `Key = value`, and a
    // comment after a value, except after a command ssh runs.
    #[test]
    fn lines_are_read_as_ssh_reads_them() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host foo # the build box
            Port = 2222
            User =bob
            HostName= foo.example.com
            ForwardAgent yes # work laptop
            IdentitiesOnly yes	#tab before it
            SetEnv GREETING="hi #there"
            LogLevel=quiet#not-a-comment
            ProxyCommand nc %h %p # ssh runs this whole
            "#,
        );
        me(&mut config);

        let opts = config.for_host("foo");
        assert_eq!(opts["port"], "2222");
        assert_eq!(opts["user"], "bob");
        assert_eq!(opts["hostname"], "foo.example.com");
        assert_eq!(opts["forwardagent"], "yes");
        assert_eq!(opts["identitiesonly"], "yes");
        assert_eq!(opts["setenv"], r#"GREETING="hi #there""#);
        assert_eq!(opts["loglevel"], "quiet#not-a-comment");
        assert_eq!(
            opts["proxycommand"],
            "nc foo.example.com 2222 # ssh runs this whole"
        );

        // The comment's words are not more hosts.
        assert_eq!(config.for_host("box").get("port"), Some(&"22".to_string()));
    }

    // ThinkTerm: a space other than ASCII between an option and its value (pasted from a web
    // page, say) used to cut a character in two, and panic.
    #[test]
    fn a_wide_space_after_an_option_is_read_as_a_space() {
        let mut config = Config::new();
        config.add_config_string("Host\u{a0}foo\n    Port\u{3000}2222\n");
        me(&mut config);
        assert_eq!(config.for_host("foo")["port"], "2222");
    }

    // ThinkTerm: `ForwardAgent` may name the agent to forward, as `IdentityAgent` does, with `~`,
    // tokens and `${NAME}` expanded alike.
    #[test]
    fn the_agent_forward_agent_names_is_expanded() {
        let mut config = Config::new();
        config.add_config_string(
            r#"
        Host home
            ForwardAgent ~/.1password/agent.sock
        Host run
            ForwardAgent ${AGENTS}/%h.sock
        Host plain
            ForwardAgent Yes
            "#,
        );
        me(&mut config);
        assert_eq!(
            config.for_host("home")["forwardagent"],
            "/home/me/.1password/agent.sock"
        );
        assert_eq!(
            config.for_host("run")["forwardagent"],
            "/run/agents/run.sock"
        );
        assert_eq!(config.for_host("plain")["forwardagent"], "Yes");
    }

    // ThinkTerm: yes/no options as ssh reads them: yes or true, no or false, in any case.
    #[test]
    fn yes_and_no_are_read_in_any_case() {
        for yes in ["yes", "Yes", "YES", "true", "True"] {
            assert!(is_yes(yes) && !is_no(yes), "{}", yes);
        }
        for no in ["no", "No", "NO", "false", "False"] {
            assert!(is_no(no) && !is_yes(no), "{}", no);
        }
        for neither in ["", "y", "1", "ask", "/run/agent.sock", "$SSH_AUTH_SOCK"] {
            assert!(!is_yes(neither) && !is_no(neither), "{}", neither);
        }
        let config = ConfigMap::from([
            ("forwardagent".to_string(), "True".to_string()),
            ("identitiesonly".to_string(), "no".to_string()),
        ]);
        assert!(option_is_yes(&config, "forwardagent"));
        assert!(!option_is_yes(&config, "identitiesonly"));
        assert!(!option_is_yes(&config, "proxyusefdpass"));
    }
}
