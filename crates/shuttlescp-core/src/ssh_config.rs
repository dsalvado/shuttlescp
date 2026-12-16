//! OpenSSH client configuration (`~/.ssh/config`) parser and host resolver.
//!
//! Reads the user's `~/.ssh/config` (and any files pulled in by `Include`) following
//! OpenSSH's `ssh_config(5)` rules:
//!
//! * First-match-wins for single-valued directives (`HostName`, `Port`, `User`,
//!   `IdentitiesOnly`, `HostKeyAlias`, `ProxyJump`, `ProxyCommand`).
//! * Multiple `IdentityFile` directives accumulate in order across all matching blocks.
//! * `Host` blocks support multiple whitespace-separated patterns, `*` and `?` wildcards,
//!   and `!` negation.
//! * `Include` supports relative paths (relative to the root config's directory, typically
//!   `~/.ssh`), leading `~`, multiple patterns, globs (`*`, `?`, `[...]`), conditional
//!   scoping inside `Host`/`Match` blocks, and cycle protection.
//! * `Match` blocks with `all` or `host`/`originalhost` criteria are evaluated; unsupported
//!   `Match` criteria (such as `exec` or `user`) are skipped safely without leaking their
//!   options into unrelated hosts.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::sites::{
    DEFAULT_FILES_AT_ONCE, DEFAULT_PARTS_PER_FILE, FtpOptions, Protocol, Site, SiteVerify, SshAuth,
};

/// Prefix for deterministic [`Site::id`] values built from `~/.ssh/config` entries.
///
/// Distinct from [`crate::sites::new_site_id`], which is always 32 lowercase hex digits.
pub const SITE_ID_PREFIX: &str = "ssh-config:";

/// Default SSH port when no `Port` directive matches.
const DEFAULT_SSH_PORT: u16 = 22;

/// Maximum nesting depth for `Include` directives to guard against pathological trees.
const MAX_INCLUDE_DEPTH: usize = 16;

/// Maximum total number of included files processed from one root config.
const MAX_INCLUDED_FILES: usize = 256;

/// Whether `site_id` identifies a site built from `~/.ssh/config` via
/// [`SshConfigHost::to_site`].
pub fn is_ssh_config_site_id(site_id: &str) -> bool {
    site_id.starts_with(SITE_ID_PREFIX)
}

/// Default location of the user's OpenSSH client config: `~/.ssh/config`.
pub fn default_path() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".ssh").join("config"))
}

/// The current user's home directory.
fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// Current local OS username, used as OpenSSH's default when `User` is omitted.
pub fn current_username() -> Option<String> {
    #[cfg(unix)]
    {
        if let Ok(Some(user)) = nix::unistd::User::from_uid(nix::unistd::Uid::current())
            && !user.name.is_empty()
        {
            return Some(user.name);
        }
        std::env::var("USER").ok().filter(|name| !name.is_empty())
    }
    #[cfg(not(unix))]
    {
        std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .ok()
            .filter(|name| !name.is_empty())
    }
}

/// Parsed OpenSSH client configuration, including any files pulled in by `Include`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshConfig {
    sections: Vec<Section>,
    home_dir: Option<PathBuf>,
    warnings: Vec<String>,
}

/// A resolved host entry from `~/.ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshConfigHost {
    /// The `Host` alias (or the queried host name when resolved dynamically).
    pub alias: String,
    /// Effective remote host name or IP (`HostName`, or `alias` when unset).
    pub hostname: String,
    /// Effective remote port (`Port`, or `22` when unset).
    pub port: u16,
    /// Configured `User` from SSH config (or explicit override), if any.
    pub user: Option<String>,
    /// Resolved `IdentityFile` paths in priority order (`~` and tokens expanded, deduplicated).
    pub identity_files: Vec<PathBuf>,
    /// Whether `IdentitiesOnly yes` applies to this host.
    pub identities_only: bool,
    /// `HostKeyAlias` used for `known_hosts` lookups instead of the real host name, if set.
    pub host_key_alias: Option<String>,
    /// Active `ProxyJump` specification (e.g. `"bastion"` or `"user@jump1:2222,jump2"`), if any.
    pub proxy_jump: Option<String>,
    /// Active `ProxyCommand` specification, if any. Unsupported for direct connection; exposed
    /// so front ends can show a hint to the user.
    pub proxy_command: Option<String>,
    /// Path to the config file that first declared this concrete `Host` alias, if known.
    pub source: Option<PathBuf>,
    /// Whether any `Host`, `Match`, or top-level directive matched this host.
    pub matched: bool,
}

/// One hop in a `ProxyJump` chain (`[user@]host[:port]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpSpec {
    /// Login user name for this jump host, if given in the jump spec.
    pub user: Option<String>,
    /// Jump host alias, host name, or IP address (without IPv6 brackets).
    pub host: String,
    /// Jump host port, if given in the jump spec.
    pub port: Option<u16>,
}

impl JumpSpec {
    /// Parse a comma-separated `ProxyJump` list such as `"jump1,alice@jump2:2222"`.
    ///
    /// # Errors
    ///
    /// Returns a readable reason if the specification is empty or any hop is malformed
    pub fn parse_chain(spec: &str) -> Result<Vec<Self>, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(String::from("ProxyJump is empty"));
        }
        trimmed
            .split(',')
            .map(|part| Self::parse_one(part.trim()))
            .collect()
    }

    /// Parse a single `[user@]host[:port]` jump hop (including bracketed IPv6).
    ///
    /// # Errors
    ///
    /// Returns a readable reason if the hop has an empty host or invalid port
    pub fn parse_one(spec: &str) -> Result<Self, String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err(String::from("empty jump host in ProxyJump"));
        }

        let (user, host_port) = match spec.rsplit_once('@') {
            Some((user, rest)) => {
                if user.is_empty() {
                    return Err(format!("missing user name in ProxyJump hop '{spec}'"));
                }
                (Some(user.to_owned()), rest)
            }
            None => (None, spec),
        };

        let (host, port) = if let Some(after_open) = host_port.strip_prefix('[') {
            let Some((bracketed, rest)) = after_open.split_once(']') else {
                return Err(format!("unclosed '[' in ProxyJump hop '{spec}'"));
            };
            if bracketed.is_empty() {
                return Err(format!("empty host in ProxyJump hop '{spec}'"));
            }
            let port = if rest.is_empty() {
                None
            } else if let Some(port_text) = rest.strip_prefix(':') {
                Some(parse_port_str(port_text, spec)?)
            } else {
                return Err(format!(
                    "unexpected trailing text in ProxyJump hop '{spec}'"
                ));
            };
            (bracketed.to_owned(), port)
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            // Multiple colons without brackets indicates a bare IPv6 literal (no port).
            if h.contains(':') {
                (host_port.to_owned(), None)
            } else {
                (h.to_owned(), Some(parse_port_str(p, spec)?))
            }
        } else {
            (host_port.to_owned(), None)
        };

        if host.is_empty() {
            return Err(format!("missing host name in ProxyJump hop '{spec}'"));
        }
        Ok(Self { user, host, port })
    }
}

/// Parse a non-zero TCP port inside a `ProxyJump` hop.
fn parse_port_str(text: &str, context: &str) -> Result<u16, String> {
    let port: u16 = text
        .parse()
        .map_err(|_| format!("invalid port '{text}' in ProxyJump hop '{context}'"))?;
    if port == 0 {
        return Err(format!("port 0 is invalid in ProxyJump hop '{context}'"));
    }
    Ok(port)
}

impl SshConfigHost {
    /// Deterministic site identifier (`"ssh-config:<alias>"`).
    pub fn site_id(&self) -> String {
        format!("{SITE_ID_PREFIX}{}", self.alias)
    }

    /// Effective login username: configured [`Self::user`], or else [`current_username`].
    pub fn effective_user(&self) -> Option<String> {
        self.user
            .as_deref()
            .filter(|user| !user.is_empty())
            .map(str::to_owned)
            .or_else(current_username)
    }

    /// Effective `(host, port)` pair used when checking or learning `~/.ssh/known_hosts`.
    ///
    /// Matches OpenSSH: when `HostKeyAlias` is set, the alias is looked up directly (without
    /// `[host]:port` bracketing, equivalent to port 22); otherwise the resolved `HostName`
    /// and effective `Port` are used.
    pub fn known_hosts_target(&self) -> (&str, u16) {
        match self.host_key_alias.as_deref() {
            Some(alias) => (alias, DEFAULT_SSH_PORT),
            None => (self.hostname.as_str(), self.port),
        }
    }

    /// Build a [`Site`] ready for direct SFTP connection via [`crate::session::login`] or
    /// [`crate::remote::connect`].
    ///
    /// Keeps `site.host = self.alias` so the SSH backend resolves `HostName`, `Port`, `User`,
    /// multiple `IdentityFile`s, `IdentitiesOnly`, `HostKeyAlias`, and `ProxyJump` on initial
    /// connection, reconnect, and twin transfer sessions.
    pub fn to_site(&self) -> Site {
        Site {
            id: self.site_id(),
            protocol: Protocol::Sftp,
            host: self.alias.clone(),
            port: self.port,
            user: self.effective_user().unwrap_or_default(),
            password_saved: false,
            ftp: FtpOptions::default(),
            ssh: SshAuth {
                key_file: self.identity_files.first().cloned(),
                // Keep agent enabled so keys already unlocked in ssh-agent work even when
                // `IdentitiesOnly yes` is set (the SFTP layer restricts agent keys to the
                // configured `IdentityFile`s when `identities_only` is true).
                use_agent: true,
                passphrase_saved: false,
            },
            files_at_once: DEFAULT_FILES_AT_ONCE,
            parts_per_file: DEFAULT_PARTS_PER_FILE,
            alias: self.alias.clone(),
            description: String::new(),
            folder: String::new(),
            verify: SiteVerify::default(),
        }
    }
}

impl SshConfig {
    /// Load the user's `~/.ssh/config`.
    ///
    /// Returns an empty [`SshConfig`] if the home directory cannot be determined or
    /// `~/.ssh/config` does not exist.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] only if `~/.ssh/config` exists but cannot be read
    pub fn load_default() -> io::Result<Self> {
        let Some(home) = home_dir() else {
            return Ok(Self::default());
        };
        let path = home.join(".ssh").join("config");
        Self::load_with_home(&path, Some(&home))
    }

    /// Load an SSH config file from `path`, expanding `Include` directives relative to
    /// `path`'s parent directory.
    ///
    /// Returns an empty [`SshConfig`] if `path` does not exist.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if `path` exists but cannot be read
    pub fn load(path: &Path) -> io::Result<Self> {
        Self::load_with_home(path, home_dir().as_deref())
    }

    /// Load an SSH config file from `path` using `home_dir` for `~` and `%d` expansion.
    ///
    /// # Errors
    ///
    /// Returns an [`io::Error`] if `path` exists but cannot be read
    pub fn load_with_home(path: &Path, home_dir: Option<&Path>) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    sections: Vec::new(),
                    home_dir: home_dir.map(Path::to_path_buf),
                    warnings: Vec::new(),
                });
            }
            Err(error) => return Err(error),
        };

        let include_base = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let mut loader = Loader {
            include_base,
            home_dir: home_dir.map(Path::to_path_buf),
            sections: Vec::new(),
            warnings: Vec::new(),
            active_stack: Vec::new(),
            included_count: 0,
        };
        let canonical = canonical_or_raw(path);
        loader.active_stack.push(canonical);
        loader.parse_text(&text, Some(path), &[], 0);
        loader.active_stack.pop();

        Ok(Self {
            sections: loader.sections,
            home_dir: loader.home_dir,
            warnings: loader.warnings,
        })
    }

    /// Parse SSH config text in memory without processing filesystem `Include` files.
    pub fn parse(text: &str) -> Self {
        Self::parse_with_home(text, home_dir().as_deref())
    }

    /// Parse SSH config text in memory with an explicit `home_dir` for `~` and `%d`
    /// expansion.
    pub fn parse_with_home(text: &str, home_dir: Option<&Path>) -> Self {
        let mut loader = Loader {
            include_base: PathBuf::new(),
            home_dir: home_dir.map(Path::to_path_buf),
            sections: Vec::new(),
            warnings: Vec::new(),
            active_stack: Vec::new(),
            included_count: 0,
        };
        loader.parse_text(text, None, &[], 0);
        Self {
            sections: loader.sections,
            home_dir: loader.home_dir,
            warnings: loader.warnings,
        }
    }

    /// Whether the config defines no concrete selectable host entries.
    pub fn is_empty(&self) -> bool {
        self.list_hosts().is_empty()
    }

    /// Non-fatal warnings encountered while loading or parsing (include cycles, unreadable
    /// include files, invalid port values, unsupported `Match` blocks).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// All concrete (non-wildcard, non-negated) `Host` entries in first-appearance order,
    /// deduplicated and resolved against all matching blocks (`Host *`, multi-pattern blocks,
    /// `Include` files, etc.).
    pub fn list_hosts(&self) -> Vec<SshConfigHost> {
        let mut seen = HashSet::new();
        let mut aliases = Vec::new();
        for section in &self.sections {
            for alias in &section.declared_aliases {
                if section.matches(alias, None) && seen.insert(alias.clone()) {
                    aliases.push(alias.clone());
                }
            }
        }
        aliases
            .into_iter()
            .map(|alias| self.resolve(&alias))
            .collect()
    }

    /// Look up a concrete host entry by its exact alias.
    pub fn find_host(&self, alias: &str) -> Option<SshConfigHost> {
        let declared = self.sections.iter().any(|section| {
            section.declared_aliases.iter().any(|a| a == alias) && section.matches(alias, None)
        });
        declared.then(|| self.resolve(alias))
    }

    /// Resolve effective SSH parameters for `host` (alias, hostname, or IP) using OpenSSH
    /// first-match-wins semantics.
    pub fn resolve(&self, host: &str) -> SshConfigHost {
        self.resolve_with_overrides(host, None, None)
    }

    /// Like [`Self::resolve`], applying explicit `user_override` and `port_override` before
    /// expanding `%r` and `%p` tokens in `HostName` and `IdentityFile`.
    pub fn resolve_with_overrides(
        &self,
        host: &str,
        user_override: Option<&str>,
        port_override: Option<u16>,
    ) -> SshConfigHost {
        let mut hostname_raw: Option<String> = None;
        let mut port_cfg: Option<u16> = None;
        let mut user_cfg: Option<String> = None;
        let mut identity_files_raw: Vec<String> = Vec::new();
        let mut identities_only: Option<bool> = None;
        let mut host_key_alias: Option<String> = None;
        let mut proxy: Option<ProxySetting> = None;
        let mut matched = false;
        let mut source: Option<PathBuf> = None;

        let local_user = current_username();

        for section in &self.sections {
            let current_hostname = hostname_raw.as_deref().map(|raw| {
                let effective_user = user_override
                    .filter(|u| !u.is_empty())
                    .or(user_cfg.as_deref())
                    .or(local_user.as_deref());
                expand_hostname_tokens(raw, host, effective_user, local_user.as_deref())
            });
            if !section.matches(host, current_hostname.as_deref()) {
                continue;
            }
            if section.explicit_block || !section.directives.is_empty() {
                matched = true;
            }
            if source.is_none() && section.declared_aliases.iter().any(|alias| alias == host) {
                source.clone_from(&section.source);
            }
            for directive in &section.directives {
                match directive {
                    Directive::HostName(value) => {
                        hostname_raw.get_or_insert_with(|| value.clone());
                    }
                    Directive::Port(value) => {
                        port_cfg.get_or_insert(*value);
                    }
                    Directive::User(value) => {
                        user_cfg.get_or_insert_with(|| value.clone());
                    }
                    Directive::IdentityFile(value) => {
                        identity_files_raw.push(value.clone());
                    }
                    Directive::IdentitiesOnly(value) => {
                        identities_only.get_or_insert(*value);
                    }
                    Directive::HostKeyAlias(value) => {
                        host_key_alias.get_or_insert_with(|| value.clone());
                    }
                    Directive::ProxyJump(value) => {
                        proxy.get_or_insert_with(|| match value {
                            Some(spec) => ProxySetting::Jump(spec.clone()),
                            None => ProxySetting::None,
                        });
                    }
                    Directive::ProxyCommand(value) => {
                        proxy.get_or_insert_with(|| match value {
                            Some(cmd) => ProxySetting::Command(cmd.clone()),
                            None => ProxySetting::None,
                        });
                    }
                }
            }
        }

        let configured_user = user_override
            .filter(|u| !u.is_empty())
            .map(str::to_owned)
            .or(user_cfg);
        let token_remote_user = configured_user.as_deref().or(local_user.as_deref());
        let port = port_override.or(port_cfg).unwrap_or(DEFAULT_SSH_PORT);
        let hostname = match hostname_raw {
            Some(raw) => {
                expand_hostname_tokens(&raw, host, token_remote_user, local_user.as_deref())
            }
            None => host.to_owned(),
        };

        let mut seen_keys = HashSet::new();
        let mut identity_files = Vec::new();
        for raw in identity_files_raw {
            let path = expand_identity_path(
                &raw,
                self.home_dir.as_deref(),
                &hostname,
                host,
                port,
                token_remote_user,
                local_user.as_deref(),
            );
            if seen_keys.insert(path.clone()) {
                identity_files.push(path);
            }
        }

        let (proxy_jump, proxy_command) = match proxy {
            Some(ProxySetting::Jump(spec)) => (Some(spec), None),
            Some(ProxySetting::Command(cmd)) => (None, Some(cmd)),
            Some(ProxySetting::None) | None => (None, None),
        };

        SshConfigHost {
            alias: host.to_owned(),
            hostname,
            port,
            user: configured_user,
            identity_files,
            identities_only: identities_only.unwrap_or(false),
            host_key_alias,
            proxy_jump,
            proxy_command,
            source,
            matched,
        }
    }
}

/// First-match-wins proxy directive (`ProxyJump` and `ProxyCommand` share precedence in OpenSSH).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProxySetting {
    None,
    Jump(String),
    Command(String),
}

/// A parsed `Host`, `Match`, or top-level configuration section.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Section {
    /// All conditions that must hold (outer `Include` guards followed by this section's own).
    conditions: Vec<Condition>,
    /// `true` for explicit `Host` / `Match` blocks; `false` for top-level lines before any.
    explicit_block: bool,
    /// Concrete (non-wildcard, non-negated) host aliases written on this section's `Host` line.
    declared_aliases: Vec<String>,
    /// File path this section came from, if loaded from disk.
    source: Option<PathBuf>,
    directives: Vec<Directive>,
}

impl Section {
    fn matches(&self, original_host: &str, resolved_hostname: Option<&str>) -> bool {
        self.conditions
            .iter()
            .all(|condition| condition.matches(original_host, resolved_hostname))
    }
}

/// Guard condition for a [`Section`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Condition {
    Always,
    HostPatterns(Vec<String>),
    MatchCriteria(Vec<MatchCriterion>),
    UnsupportedMatch,
}

impl Condition {
    fn matches(&self, original_host: &str, resolved_hostname: Option<&str>) -> bool {
        match self {
            Self::Always => true,
            Self::HostPatterns(patterns) => match_pattern_list(patterns, original_host),
            Self::MatchCriteria(criteria) => criteria
                .iter()
                .all(|criterion| criterion.matches(original_host, resolved_hostname)),
            Self::UnsupportedMatch => false,
        }
    }
}

/// One supported predicate in a `Match` directive (`host` or `originalhost`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct MatchCriterion {
    negated: bool,
    original_only: bool,
    patterns: Vec<String>,
}

impl MatchCriterion {
    fn matches(&self, original_host: &str, resolved_hostname: Option<&str>) -> bool {
        let candidate = if self.original_only {
            original_host
        } else {
            resolved_hostname.unwrap_or(original_host)
        };
        let matched = match_pattern_list(&self.patterns, candidate);
        if self.negated { !matched } else { matched }
    }
}

/// Supported directives kept from an SSH config file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Directive {
    HostName(String),
    Port(u16),
    User(String),
    IdentityFile(String),
    IdentitiesOnly(bool),
    HostKeyAlias(String),
    ProxyJump(Option<String>),
    ProxyCommand(Option<String>),
}

/// Stateful recursive loader for `~/.ssh/config` and its `Include` files.
struct Loader {
    include_base: PathBuf,
    home_dir: Option<PathBuf>,
    sections: Vec<Section>,
    warnings: Vec<String>,
    active_stack: Vec<PathBuf>,
    included_count: usize,
}

impl Loader {
    fn parse_text(
        &mut self,
        text: &str,
        source: Option<&Path>,
        enclosing: &[Condition],
        depth: usize,
    ) {
        let mut current = Section {
            conditions: enclosing.to_vec(),
            explicit_block: false,
            declared_aliases: Vec::new(),
            source: source.map(Path::to_path_buf),
            directives: Vec::new(),
        };

        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        for (index, raw_line) in text.lines().enumerate() {
            let line_no = index + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((keyword, rest)) = split_keyword_and_rest(line) else {
                continue;
            };
            let key_lower = keyword.to_ascii_lowercase();
            match key_lower.as_str() {
                "host" => {
                    self.push_section(current);
                    let patterns = parse_host_patterns(rest);
                    let declared_aliases = patterns
                        .iter()
                        .filter(|pattern| is_concrete_alias(pattern))
                        .cloned()
                        .collect();
                    let mut conditions = enclosing.to_vec();
                    conditions.push(Condition::HostPatterns(patterns));
                    current = Section {
                        conditions,
                        explicit_block: true,
                        declared_aliases,
                        source: source.map(Path::to_path_buf),
                        directives: Vec::new(),
                    };
                }
                "match" => {
                    self.push_section(current);
                    let condition = self.parse_match_condition(rest, source, line_no);
                    let mut conditions = enclosing.to_vec();
                    conditions.push(condition);
                    current = Section {
                        conditions,
                        explicit_block: true,
                        declared_aliases: Vec::new(),
                        source: source.map(Path::to_path_buf),
                        directives: Vec::new(),
                    };
                }
                "include" => {
                    // Flush directives before the Include so ordering (first-match-wins) is
                    // preserved exactly across the included files and the lines after Include.
                    let saved_conditions = current.conditions.clone();
                    let saved_explicit = current.explicit_block;
                    let saved_source = current.source.clone();
                    self.push_section(current);

                    // Skip Include when loading from an in-memory string (no filesystem base)
                    // or when inside an unsupported Match block that can never match.
                    let can_match = !saved_conditions
                        .iter()
                        .any(|c| matches!(c, Condition::UnsupportedMatch));
                    if source.is_some() && can_match {
                        let patterns = tokenize_args(rest);
                        self.process_include(&patterns, &saved_conditions, depth);
                    }

                    current = Section {
                        conditions: saved_conditions,
                        explicit_block: saved_explicit,
                        declared_aliases: Vec::new(),
                        source: saved_source,
                        directives: Vec::new(),
                    };
                }
                "hostname" => {
                    if let Some(value) = first_arg(rest) {
                        current.directives.push(Directive::HostName(value));
                    }
                }
                "port" => {
                    if let Some(value) = first_arg(rest) {
                        match value.parse::<u16>() {
                            Ok(port) if port > 0 => current.directives.push(Directive::Port(port)),
                            _ => self.warn(
                                source,
                                line_no,
                                format!("ignoring invalid Port value '{value}'"),
                            ),
                        }
                    }
                }
                "user" => {
                    if let Some(value) = first_arg(rest) {
                        current.directives.push(Directive::User(value));
                    }
                }
                "identityfile" => {
                    if let Some(value) = first_arg(rest)
                        && !value.eq_ignore_ascii_case("none")
                    {
                        current.directives.push(Directive::IdentityFile(value));
                    }
                }
                "identitiesonly" => {
                    if let Some(value) = first_arg(rest) {
                        match parse_bool(&value) {
                            Some(flag) => current.directives.push(Directive::IdentitiesOnly(flag)),
                            None => self.warn(
                                source,
                                line_no,
                                format!("ignoring invalid IdentitiesOnly value '{value}'"),
                            ),
                        }
                    }
                }
                "hostkeyalias" => {
                    if let Some(value) = first_arg(rest) {
                        current.directives.push(Directive::HostKeyAlias(value));
                    }
                }
                "proxyjump" => {
                    if let Some(value) = first_arg(rest) {
                        let setting = if value.eq_ignore_ascii_case("none") {
                            None
                        } else {
                            Some(value)
                        };
                        current.directives.push(Directive::ProxyJump(setting));
                    }
                }
                "proxycommand" => {
                    let value = unquote_whole(rest.trim());
                    if !value.is_empty() {
                        let setting = if value.eq_ignore_ascii_case("none") {
                            None
                        } else {
                            Some(value)
                        };
                        current.directives.push(Directive::ProxyCommand(setting));
                    }
                }
                _ => {
                    // Other OpenSSH directives are ignored safely.
                }
            }
        }
        self.push_section(current);
    }

    fn push_section(&mut self, section: Section) {
        if !section.directives.is_empty() || !section.declared_aliases.is_empty() {
            self.sections.push(section);
        }
    }

    fn parse_match_condition(
        &mut self,
        rest: &str,
        source: Option<&Path>,
        line_no: usize,
    ) -> Condition {
        let tokens = tokenize_args(rest);
        if tokens.is_empty() {
            self.warn(source, line_no, String::from("ignoring empty Match block"));
            return Condition::UnsupportedMatch;
        }

        let mut criteria = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            let raw = tokens[i].as_str();
            let (raw_kw, inline_val) = match raw.split_once('=') {
                Some((lhs, rhs)) => (lhs, Some(rhs)),
                None => (raw, None),
            };
            let (negated, kw) = match raw_kw.strip_prefix('!') {
                Some(inner) => (true, inner.to_ascii_lowercase()),
                None => (false, raw_kw.to_ascii_lowercase()),
            };
            match kw.as_str() {
                "all" if !negated && inline_val.is_none() => {
                    i += 1;
                }
                "host" | "originalhost" => {
                    let arg = if let Some(rhs) = inline_val {
                        if !rhs.is_empty() {
                            i += 1;
                            rhs
                        } else if let Some(next) = tokens.get(i + 1) {
                            i += 2;
                            next.as_str()
                        } else {
                            self.warn(
                                source,
                                line_no,
                                format!("ignoring Match {raw_kw} without pattern"),
                            );
                            return Condition::UnsupportedMatch;
                        }
                    } else if let Some(next) = tokens.get(i + 1) {
                        if next == "=" {
                            let Some(val) = tokens.get(i + 2) else {
                                self.warn(
                                    source,
                                    line_no,
                                    format!("ignoring Match {raw_kw} without pattern"),
                                );
                                return Condition::UnsupportedMatch;
                            };
                            i += 3;
                            val.as_str()
                        } else if let Some(after_eq) = next.strip_prefix('=') {
                            if after_eq.is_empty() {
                                self.warn(
                                    source,
                                    line_no,
                                    format!("ignoring Match {raw_kw} without pattern"),
                                );
                                return Condition::UnsupportedMatch;
                            }
                            i += 2;
                            after_eq
                        } else {
                            i += 2;
                            next.as_str()
                        }
                    } else {
                        self.warn(
                            source,
                            line_no,
                            format!("ignoring Match {raw_kw} without pattern"),
                        );
                        return Condition::UnsupportedMatch;
                    };
                    let patterns: Vec<String> = arg
                        .split(',')
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned)
                        .collect();
                    if patterns.is_empty() {
                        self.warn(
                            source,
                            line_no,
                            format!("ignoring Match {raw_kw} with empty pattern"),
                        );
                        return Condition::UnsupportedMatch;
                    }
                    criteria.push(MatchCriterion {
                        negated,
                        original_only: kw == "originalhost",
                        patterns,
                    });
                }
                _ => {
                    self.warn(
                        source,
                        line_no,
                        format!("skipping unsupported Match block '{rest}'"),
                    );
                    return Condition::UnsupportedMatch;
                }
            }
        }

        if criteria.is_empty() {
            Condition::Always
        } else {
            Condition::MatchCriteria(criteria)
        }
    }

    fn process_include(&mut self, patterns: &[String], enclosing: &[Condition], depth: usize) {
        if depth >= MAX_INCLUDE_DEPTH {
            self.warnings.push(format!(
                "stopping Include expansion at maximum nesting depth ({MAX_INCLUDE_DEPTH})"
            ));
            return;
        }
        for pattern in patterns {
            let (literal_prefix, glob_pattern) =
                resolve_include_pattern(pattern, &self.include_base, self.home_dir.as_deref());
            let files = expand_glob(&literal_prefix, &glob_pattern);
            for file in files {
                if self.included_count >= MAX_INCLUDED_FILES {
                    self.warnings.push(format!(
                        "stopping Include expansion after {MAX_INCLUDED_FILES} files"
                    ));
                    return;
                }
                let canonical = canonical_or_raw(&file);
                if self.active_stack.contains(&canonical) {
                    let message = format!(
                        "skipping recursive SSH config Include cycle: {}",
                        file.display()
                    );
                    tracing::warn!("{message}");
                    self.warnings.push(message);
                    continue;
                }
                match fs::read_to_string(&file) {
                    Ok(contents) => {
                        self.included_count += 1;
                        self.active_stack.push(canonical);
                        self.parse_text(&contents, Some(&file), enclosing, depth + 1);
                        self.active_stack.pop();
                    }
                    Err(error) => {
                        let message = format!(
                            "cannot read included SSH config {}: {error}",
                            file.display()
                        );
                        tracing::warn!("{message}");
                        self.warnings.push(message);
                    }
                }
            }
        }
    }

    fn warn(&mut self, source: Option<&Path>, line_no: usize, message: String) {
        let formatted = match source {
            Some(path) => format!("{}:{line_no}: {message}", path.display()),
            None => format!("line {line_no}: {message}"),
        };
        tracing::debug!("ssh config: {formatted}");
        self.warnings.push(formatted);
    }
}

/// Canonicalize `path` when possible (following symlinks for cycle detection), otherwise
/// return `path` unchanged.
fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Split a non-empty, non-comment config line into `(keyword, remainder)`.
///
/// Accepts whitespace (`Key Value`) or `=` (`Key=Value`, `Key = Value`).
fn split_keyword_and_rest(line: &str) -> Option<(&str, &str)> {
    let mut split_at = line.len();
    for (idx, ch) in line.char_indices() {
        if ch.is_ascii_whitespace() || ch == '=' {
            split_at = idx;
            break;
        }
    }
    let keyword = &line[..split_at];
    if keyword.is_empty() {
        return None;
    }
    let mut rest = line[split_at..].trim_start();
    if let Some(after_eq) = rest.strip_prefix('=') {
        rest = after_eq.trim_start();
    }
    Some((keyword, rest))
}

/// Parse whitespace-separated arguments respecting double quotes (`"..."`).
fn tokenize_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            c if c.is_ascii_whitespace() && !in_quotes => {
                if has_token {
                    args.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        args.push(current);
    }
    args
}

/// Parse patterns after `Host`, ignoring any trailing unquoted `# comment`.
fn parse_host_patterns(input: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut has_token = false;

    for ch in input.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                has_token = true;
            }
            '#' if !in_quotes && !has_token => {
                // Unquoted `#` starting a token on a `Host` line is treated as a trailing
                // comment rather than a bogus host alias.
                break;
            }
            c if c.is_ascii_whitespace() && !in_quotes => {
                if has_token {
                    patterns.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        patterns.push(current);
    }
    patterns
}

/// First argument token from `rest`, if any.
fn first_arg(rest: &str) -> Option<String> {
    tokenize_args(rest).into_iter().next()
}

/// Strip one matching pair of outer double quotes, if present.
fn unquote_whole(text: &str) -> String {
    text.strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(text)
        .to_owned()
}

/// Parse an OpenSSH boolean (`yes`/`no`/`true`/`false`/`1`/`0`).
fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Whether a `Host` pattern names a single concrete alias (selectable in the UI).
fn is_concrete_alias(pattern: &str) -> bool {
    !pattern.is_empty()
        && !pattern.starts_with('!')
        && !pattern.contains('*')
        && !pattern.contains('?')
}

/// OpenSSH `match_pattern_list` semantics:
///
/// * If any negated pattern (`!pat`) matches `text`, returns `false`.
/// * Otherwise returns `true` iff at least one positive pattern matches `text`.
fn match_pattern_list(patterns: &[String], text: &str) -> bool {
    let mut matched_positive = false;
    for pattern in patterns {
        if let Some(negated) = pattern.strip_prefix('!') {
            if wildcard_match(negated, text) {
                return false;
            }
        } else if wildcard_match(pattern, text) {
            matched_positive = true;
        }
    }
    matched_positive
}

/// Iterative glob wildcard matcher for `*` (zero or more chars) and `?` (one char).
///
/// Guaranteed polynomial time without backtracking blowup.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Expand OpenSSH tokens supported in `HostName`: `%%`, `%h`, `%n`, `%r`, `%u`.
fn expand_hostname_tokens(
    raw: &str,
    original_host: &str,
    remote_user: Option<&str>,
    local_user: Option<&str>,
) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('h' | 'n') => out.push_str(original_host),
            Some('r') => {
                if let Some(user) = remote_user {
                    out.push_str(user);
                } else {
                    out.push_str("%r");
                }
            }
            Some('u') => {
                if let Some(user) = local_user {
                    out.push_str(user);
                } else {
                    out.push_str("%u");
                }
            }
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Expand leading `~` and OpenSSH tokens (`%%`, `%d`, `%h`, `%n`, `%p`, `%r`, `%u`) in an
/// `IdentityFile` path.
fn expand_identity_path(
    raw: &str,
    home_dir: Option<&Path>,
    hostname: &str,
    original_host: &str,
    port: u16,
    remote_user: Option<&str>,
    local_user: Option<&str>,
) -> PathBuf {
    let mut expanded = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            expanded.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') => expanded.push('%'),
            Some('d') => {
                if let Some(home) = home_dir {
                    expanded.push_str(&home.to_string_lossy());
                } else {
                    expanded.push_str("%d");
                }
            }
            Some('h') => expanded.push_str(hostname),
            Some('n') => expanded.push_str(original_host),
            Some('p') => expanded.push_str(&port.to_string()),
            Some('r') => {
                if let Some(user) = remote_user {
                    expanded.push_str(user);
                } else {
                    expanded.push_str("%r");
                }
            }
            Some('u') => {
                if let Some(user) = local_user {
                    expanded.push_str(user);
                } else {
                    expanded.push_str("%u");
                }
            }
            Some(other) => {
                expanded.push('%');
                expanded.push(other);
            }
            None => expanded.push('%'),
        }
    }
    expand_tilde(&expanded, home_dir)
}

/// Expand a leading `~`, `~/...`, or (on Unix) `~user/...`.
fn expand_tilde(path: &str, home_dir: Option<&Path>) -> PathBuf {
    if path == "~" {
        return home_dir.map_or_else(|| PathBuf::from(path), Path::to_path_buf);
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return match home_dir {
            Some(home) => home.join(rest),
            None => PathBuf::from(path),
        };
    }
    #[cfg(unix)]
    if let Some(after_tilde) = path.strip_prefix('~') {
        let (user_name, rest) = match after_tilde.split_once('/') {
            Some((u, r)) => (u, Some(r)),
            None => (after_tilde, None),
        };
        if !user_name.is_empty()
            && let Ok(Some(user)) = nix::unistd::User::from_name(user_name)
        {
            return match rest {
                Some(r) => user.dir.join(r),
                None => user.dir,
            };
        }
    }
    PathBuf::from(path)
}

/// Split an `Include` pattern into `(literal_prefix, glob_pattern)` so metacharacters
/// inside `base_dir` or `home_dir` (such as `[1]`) are never interpreted as globs.
fn resolve_include_pattern(
    pattern: &str,
    base_dir: &Path,
    home_dir: Option<&Path>,
) -> (PathBuf, PathBuf) {
    if pattern == "~" {
        return match home_dir {
            Some(home) => (home.to_path_buf(), PathBuf::new()),
            None => (PathBuf::new(), PathBuf::from(pattern)),
        };
    }
    if let Some(rest) = pattern
        .strip_prefix("~/")
        .or_else(|| pattern.strip_prefix("~\\"))
    {
        return match home_dir {
            Some(home) => (home.to_path_buf(), PathBuf::from(rest)),
            None => (PathBuf::new(), PathBuf::from(pattern)),
        };
    }
    #[cfg(unix)]
    if let Some(after_tilde) = pattern.strip_prefix('~') {
        let (user_name, rest) = match after_tilde.split_once('/') {
            Some((u, r)) => (u, Some(r)),
            None => (after_tilde, None),
        };
        if !user_name.is_empty()
            && let Ok(Some(user)) = nix::unistd::User::from_name(user_name)
        {
            return (user.dir, rest.map_or_else(PathBuf::new, PathBuf::from));
        }
    }
    let path = Path::new(pattern);
    if path.is_absolute() {
        (PathBuf::new(), path.to_path_buf())
    } else {
        (base_dir.to_path_buf(), path.to_path_buf())
    }
}

/// Expand a filesystem glob `pattern` anchored at literal `literal_prefix` into sorted
/// existing files. Characters such as `*`, `?`, or `[` inside `literal_prefix` are treated
/// literally, never as glob metacharacters.
fn expand_glob(literal_prefix: &Path, pattern: &Path) -> Vec<PathBuf> {
    if literal_prefix.as_os_str().is_empty() && pattern.as_os_str().is_empty() {
        return Vec::new();
    }

    let mut current_paths = vec![literal_prefix.to_path_buf()];
    for component in pattern.components() {
        match component {
            Component::Prefix(prefix) => {
                for path in &mut current_paths {
                    path.push(prefix.as_os_str());
                }
            }
            Component::RootDir => {
                for path in &mut current_paths {
                    path.push(Component::RootDir.as_os_str());
                }
            }
            Component::CurDir => {
                for path in &mut current_paths {
                    if path.as_os_str().is_empty() {
                        path.push(".");
                    }
                }
            }
            Component::ParentDir => {
                for path in &mut current_paths {
                    path.push("..");
                }
            }
            Component::Normal(segment) => {
                let seg_str = segment.to_string_lossy();
                let mut next_paths = Vec::new();
                if has_glob_meta(&seg_str) {
                    for dir in &current_paths {
                        let search_dir = if dir.as_os_str().is_empty() {
                            Path::new(".")
                        } else {
                            dir.as_path()
                        };
                        let Ok(entries) = fs::read_dir(search_dir) else {
                            continue;
                        };
                        let mut matched_entries = Vec::new();
                        for entry in entries.flatten() {
                            let name = entry.file_name();
                            let name_str = name.to_string_lossy();
                            // Match POSIX glob(3): wildcards do not match leading '.' unless
                            // the pattern explicitly begins with '.'.
                            if name_str.starts_with('.') && !seg_str.starts_with('.') {
                                continue;
                            }
                            if glob_segment_match(&seg_str, &name_str) {
                                matched_entries.push(dir.join(name));
                            }
                        }
                        matched_entries.sort();
                        next_paths.extend(matched_entries);
                    }
                } else {
                    for dir in current_paths {
                        next_paths.push(dir.join(segment));
                    }
                }
                current_paths = next_paths;
                if current_paths.is_empty() {
                    break;
                }
            }
        }
    }

    current_paths.retain(|path| path.is_file());
    current_paths.sort();
    current_paths.dedup();
    current_paths
}

fn has_glob_meta(segment: &str) -> bool {
    segment.contains(['*', '?', '['])
}

/// Iterative glob segment matcher supporting `*`, `?`, and `[a-z]`/`[!a-z]`.
///
/// Guaranteed polynomial time without recursive backtracking blowup.
fn glob_segment_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            while pi < p.len() && p[pi] == '*' {
                pi += 1;
            }
            star_p = Some(pi);
            star_t = ti;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '[' {
            if let Some((matched, end_idx)) = match_char_class(&p[pi + 1..], t[ti]) {
                if matched {
                    pi += 1 + end_idx + 1;
                    ti += 1;
                    continue;
                }
            } else if t[ti] == '[' {
                // Unclosed '[': treat as literal '['.
                pi += 1;
                ti += 1;
                continue;
            }
            if let Some(sp) = star_p {
                pi = sp;
                star_t += 1;
                ti = star_t;
            } else {
                return false;
            }
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_p {
            pi = sp;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Match a glob character class `[abc]` / `[a-z]` / `[!a-z]` (called after `[`).
/// Returns `(matched, index_of_closing_bracket)` or `None` if unclosed.
fn match_char_class(class: &[char], target: char) -> Option<(bool, usize)> {
    let (negated, start) = match class.first() {
        Some('!' | '^') => (true, 1),
        _ => (false, 0),
    };
    let mut i = start;
    let mut found = false;
    while i < class.len() {
        if class[i] == ']' && i > start {
            return Some((if negated { !found } else { found }, i));
        }
        if i + 2 < class.len() && class[i + 1] == '-' && class[i + 2] != ']' {
            let (lo, hi) = (class[i], class[i + 2]);
            if (lo..=hi).contains(&target) {
                found = true;
            }
            i += 3;
        } else {
            if class[i] == target {
                found = true;
            }
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_hosts_and_first_match_wins() {
        let cfg = SshConfig::parse_with_home(
            r#"
            # Comment line
            Host prod-web
                HostName 10.20.30.40
                Port 2222
                User alice
                IdentityFile ~/.ssh/id_prod
                IdentitiesOnly yes
                HostKeyAlias prod-web-kh
                ProxyJump bastion

            Host prod-web
                HostName 99.99.99.99
                Port 9999
                User bob
                IdentityFile ~/.ssh/id_second
                IdentitiesOnly no
                ProxyJump ignored-jump

            Host *
                User fallback
                Port 2200
                IdentityFile ~/.ssh/id_default
            "#,
            Some(Path::new("/home/tester")),
        );

        let hosts = cfg.list_hosts();
        assert_eq!(hosts.len(), 1);
        let host = &hosts[0];
        assert_eq!(host.alias, "prod-web");
        assert_eq!(host.hostname, "10.20.30.40");
        assert_eq!(host.port, 2222);
        assert_eq!(host.user.as_deref(), Some("alice"));
        assert_eq!(
            host.identity_files,
            vec![
                PathBuf::from("/home/tester/.ssh/id_prod"),
                PathBuf::from("/home/tester/.ssh/id_second"),
                PathBuf::from("/home/tester/.ssh/id_default"),
            ]
        );
        assert!(host.identities_only);
        assert_eq!(host.host_key_alias.as_deref(), Some("prod-web-kh"));
        assert_eq!(host.proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(host.proxy_command, None);
        assert_eq!(host.known_hosts_target(), ("prod-web-kh", 22));
        assert!(host.matched);

        // Unlisted host falls back to Host *.
        let other = cfg.resolve("other.example.com");
        assert_eq!(other.hostname, "other.example.com");
        assert_eq!(other.port, 2200);
        assert_eq!(other.user.as_deref(), Some("fallback"));
        assert_eq!(other.known_hosts_target(), ("other.example.com", 2200));
        assert!(other.matched);
    }

    #[test]
    fn wildcards_negation_and_multi_pattern_host_lines() {
        let cfg = SshConfig::parse(
            r#"
            Host web1 web2
                User deploy

            Host *.corp.internal !bastion.corp.internal
                ProxyJump bastion
                Port 2222

            Host !only-negated
                User nobody

            Host app-?
                User appuser

            Host bastion.corp.internal
                HostName 203.0.113.10
                User ops
            "#,
        );

        let listed: Vec<String> = cfg.list_hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(listed, vec!["web1", "web2", "bastion.corp.internal"]);

        let db = cfg.resolve("db.corp.internal");
        assert_eq!(db.proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(db.port, 2222);

        let bastion = cfg.resolve("bastion.corp.internal");
        assert_eq!(bastion.proxy_jump, None, "negated pattern excludes bastion");
        assert_eq!(bastion.hostname, "203.0.113.10");
        assert_eq!(bastion.user.as_deref(), Some("ops"));

        let app1 = cfg.resolve("app-1");
        assert_eq!(app1.user.as_deref(), Some("appuser"));
        let app10 = cfg.resolve("app-10");
        assert_eq!(app10.user, None);

        // Negation alone matches nothing.
        assert_eq!(cfg.resolve("anything").user, None);
        assert_eq!(cfg.resolve("only-negated").user, None);
    }

    #[test]
    fn equals_syntax_quotes_crlf_bom_and_case_insensitivity() {
        let cfg = SshConfig::parse_with_home(
            "\u{feff}HOST mybox # trailing comment\r\n\
             hostname=192.0.2.5\r\n\
             PORT = 2022\r\n\
             user=\"alice\"\r\n\
             identityfile = \"~/My Keys/id ed25519\"\r\n\
             IDENTITIESONLY=YES\r\n",
            Some(Path::new("/home/me")),
        );

        let hosts = cfg.list_hosts();
        assert_eq!(hosts.len(), 1);
        let box1 = &hosts[0];
        assert_eq!(box1.alias, "mybox");
        assert_eq!(box1.hostname, "192.0.2.5");
        assert_eq!(box1.port, 2022);
        assert_eq!(box1.user.as_deref(), Some("alice"));
        assert_eq!(
            box1.identity_files,
            vec![PathBuf::from("/home/me/My Keys/id ed25519")]
        );
        assert!(box1.identities_only);
    }

    #[test]
    fn token_expansion_for_hostname_and_identity_file() {
        let cfg = SshConfig::parse_with_home(
            r#"
            Host gpu-lab
                HostName %h.internal.example
                Port 2222
                User alice
                IdentityFile %d/.ssh/%r_%n_%h_%p_%%.key
            "#,
            Some(Path::new("/home/dev")),
        );

        let resolved = cfg.resolve("gpu-lab");
        assert_eq!(resolved.hostname, "gpu-lab.internal.example");
        assert_eq!(
            resolved.identity_files,
            vec![PathBuf::from(
                "/home/dev/.ssh/alice_gpu-lab_gpu-lab.internal.example_2222_%.key"
            )]
        );

        // Explicit user/port overrides affect %r and %p.
        let overridden = cfg.resolve_with_overrides("gpu-lab", Some("bob"), Some(2200));
        assert_eq!(overridden.user.as_deref(), Some("bob"));
        assert_eq!(overridden.port, 2200);
        assert_eq!(
            overridden.identity_files,
            vec![PathBuf::from(
                "/home/dev/.ssh/bob_gpu-lab_gpu-lab.internal.example_2200_%.key"
            )]
        );
    }

    #[test]
    fn proxy_jump_and_proxy_command_first_match_and_none() {
        let cfg = SshConfig::parse(
            r#"
            Host via-jump
                ProxyJump jump1
                ProxyCommand ssh jump2 -W %h:%p

            Host via-cmd
                ProxyCommand ssh jump2 -W %h:%p
                ProxyJump jump1

            Host direct
                ProxyJump none

            Host *
                ProxyJump fallback-bastion
            "#,
        );

        let via_jump = cfg.resolve("via-jump");
        assert_eq!(via_jump.proxy_jump.as_deref(), Some("jump1"));
        assert_eq!(via_jump.proxy_command, None);

        let via_cmd = cfg.resolve("via-cmd");
        assert_eq!(via_cmd.proxy_jump, None);
        assert_eq!(via_cmd.proxy_command.as_deref(), Some("ssh jump2 -W %h:%p"));

        let direct = cfg.resolve("direct");
        assert_eq!(direct.proxy_jump, None);
        assert_eq!(direct.proxy_command, None);
    }

    #[test]
    fn match_blocks_supported_and_unsupported_do_not_leak() {
        let cfg = SshConfig::parse(
            r#"
            Host prod
                HostName 10.1.2.3

            Match exec "test -f /nonexistent"
                User leaked-user
                Port 9999

            Match host 10.1.*
                User matched-by-ip

            Match all
                Port 2222

            Host staging
                HostName 192.168.1.10
            "#,
        );

        let prod = cfg.resolve("prod");
        assert_eq!(prod.user.as_deref(), Some("matched-by-ip"));
        assert_eq!(prod.port, 2222);

        let staging = cfg.resolve("staging");
        assert_eq!(staging.user, None, "exec Match block must not leak");
        assert_eq!(staging.port, 2222, "Match all applies");
        assert!(
            !cfg.warnings().is_empty(),
            "unsupported Match records a warning"
        );
    }

    #[test]
    fn include_globs_relative_paths_conditional_scope_and_cycle_protection() {
        let temp = tempfile::tempdir().expect("temp dir");
        let ssh_dir = temp.path().join(".ssh");
        let conf_d = ssh_dir.join("config.d");
        fs::create_dir_all(&conf_d).expect("mkdir");

        // Dotfile should not be matched by `config.d/*`.
        fs::write(conf_d.join(".hidden"), "Host hidden\n  HostName 1.1.1.1\n").expect("write");
        fs::write(
            conf_d.join("01-work.conf"),
            "Host work-db\n  HostName db.work.internal\n  User dbadmin\n",
        )
        .expect("write");
        fs::write(
            conf_d.join("02-cycle.conf"),
            // Relative Include resolves against ~/.ssh (root config dir), not config.d/.
            "Include config\nHost work-api\n  HostName api.work.internal\n",
        )
        .expect("write");
        fs::write(
            ssh_dir.join("conditional.conf"),
            "User scoped-user\nHost only-under-scoped\n  HostName 10.9.9.9\n",
        )
        .expect("write");

        let main_cfg = ssh_dir.join("config");
        fs::write(
            &main_cfg,
            r#"
            Include config.d/*
            Include nonexistent/*.conf

            Host scoped
                HostName 10.0.0.5
                Include conditional.conf

            Host *
                Port 2222
            "#,
        )
        .expect("write");

        let cfg = SshConfig::load_with_home(&main_cfg, Some(temp.path())).expect("load");
        let aliases: Vec<String> = cfg.list_hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(aliases, vec!["work-db", "work-api", "scoped"]);

        let work_db = cfg.find_host("work-db").expect("work-db");
        assert_eq!(work_db.hostname, "db.work.internal");
        assert_eq!(work_db.port, 2222);
        assert_eq!(work_db.source, Some(conf_d.join("01-work.conf")));

        let scoped = cfg.find_host("scoped").expect("scoped");
        assert_eq!(scoped.user.as_deref(), Some("scoped-user"));

        // Conditional Include inside `Host scoped` must not apply to other hosts.
        assert_eq!(
            cfg.resolve("only-under-scoped").hostname,
            "only-under-scoped"
        );

        // Cycle was detected and recorded as a warning without looping.
        assert!(
            cfg.warnings().iter().any(|w| w.contains("cycle")),
            "expected cycle warning, got {:?}",
            cfg.warnings()
        );
    }

    #[test]
    fn missing_file_returns_empty_config_and_malformed_lines_do_not_panic() {
        let temp = tempfile::tempdir().expect("temp dir");
        let missing = temp.path().join("no-such-config");
        let cfg = SshConfig::load(&missing).expect("missing file is Ok");
        assert!(cfg.is_empty());
        assert!(cfg.list_hosts().is_empty());

        let broken = SshConfig::parse(
            r#"
            Host "unclosed-quote
                Port not-a-number
                Port 0
                IdentitiesOnly maybe
                UnknownDirective foo bar
                HostName 10.0.0.1
            "#,
        );
        let h = broken.resolve("unclosed-quote");
        assert_eq!(h.hostname, "10.0.0.1");
        assert_eq!(h.port, 22);
        assert!(!broken.warnings().is_empty());
    }

    #[test]
    fn to_site_produces_ready_sftp_site_with_deterministic_id() {
        let cfg = SshConfig::parse_with_home(
            r#"
            Host prod-web
                HostName 10.20.30.40
                Port 2222
                User alice
                IdentityFile ~/.ssh/id_prod
                IdentitiesOnly yes
            "#,
            Some(Path::new("/home/alice")),
        );
        let host = cfg.find_host("prod-web").expect("host");
        let site = host.to_site();
        assert!(is_ssh_config_site_id(&site.id));
        assert_eq!(site.id, "ssh-config:prod-web");
        assert_eq!(site.protocol, Protocol::Sftp);
        assert_eq!(site.host, "prod-web");
        assert_eq!(site.alias, "prod-web");
        assert_eq!(site.port, 2222);
        assert_eq!(site.user, "alice");
        assert_eq!(
            site.ssh.key_file,
            Some(PathBuf::from("/home/alice/.ssh/id_prod"))
        );
        assert!(site.ssh.use_agent);
        assert!(!site.password_saved);
    }

    #[test]
    fn jump_spec_parses_single_chain_and_ipv6() {
        assert_eq!(
            JumpSpec::parse_chain("bastion").expect("single"),
            vec![JumpSpec {
                user: None,
                host: String::from("bastion"),
                port: None,
            }]
        );
        assert_eq!(
            JumpSpec::parse_chain("ops@bastion:2222, [2001:db8::1]:2200, [::1], 2001:db8::2")
                .expect("chain"),
            vec![
                JumpSpec {
                    user: Some(String::from("ops")),
                    host: String::from("bastion"),
                    port: Some(2222),
                },
                JumpSpec {
                    user: None,
                    host: String::from("2001:db8::1"),
                    port: Some(2200),
                },
                JumpSpec {
                    user: None,
                    host: String::from("::1"),
                    port: None,
                },
                JumpSpec {
                    user: None,
                    host: String::from("2001:db8::2"),
                    port: None,
                },
            ]
        );
        assert!(JumpSpec::parse_chain("").is_err());
        assert!(JumpSpec::parse_chain("host:0").is_err());
        assert!(JumpSpec::parse_chain("host:abc").is_err());
        assert!(JumpSpec::parse_chain("@host").is_err());
        assert!(JumpSpec::parse_chain("[::1").is_err());
    }

    #[test]
    fn top_level_directives_win_over_later_host_blocks() {
        let cfg = SshConfig::parse(
            r#"
            Port 2201
            User globaluser

            Host app
                HostName 10.0.0.10
                Port 2222
                User appuser
            "#,
        );
        let app = cfg.find_host("app").expect("app");
        assert_eq!(app.hostname, "10.0.0.10");
        assert_eq!(
            app.port, 2201,
            "first-match-wins: top-level Port takes precedence"
        );
        assert_eq!(app.user.as_deref(), Some("globaluser"));
    }

    #[test]
    fn negated_same_alias_is_excluded_and_host_matching_is_case_sensitive() {
        let cfg = SshConfig::parse(
            r#"
            Host ghost !ghost
                HostName 10.0.0.99

            Host MyBox
                HostName 10.0.0.2
                Port 2222
            "#,
        );
        let aliases: Vec<String> = cfg.list_hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(aliases, vec!["MyBox"]);
        assert!(cfg.find_host("ghost").is_none());
        assert!(!cfg.resolve("ghost").matched);
        assert_eq!(cfg.resolve("MyBox").hostname, "10.0.0.2");
        assert_eq!(cfg.resolve("mybox").hostname, "mybox");
        assert!(!cfg.resolve("mybox").matched);
    }

    #[test]
    fn include_globs_support_char_classes_tilde_skip_dirs_and_resume_host_scope() {
        let temp = tempfile::tempdir().expect("temp dir");
        let ssh_dir = temp.path().join(".ssh");
        let conf_d = ssh_dir.join("conf.d");
        fs::create_dir_all(conf_d.join("subdir")).expect("mkdir");

        fs::write(
            conf_d.join("01-first.conf"),
            "Host web\n  User first-user\n  HostName 10.0.1.1\n",
        )
        .expect("write");
        fs::write(
            conf_d.join("02-second.conf"),
            "Host web\n  User second-user\n  Port 2202\n",
        )
        .expect("write");
        fs::write(
            conf_d.join("notes.txt"),
            "Host should-not-match\n  HostName 9.9.9.9\n",
        )
        .expect("write");
        fs::write(ssh_dir.join("scoped.conf"), "User from-include\n").expect("write");
        fs::write(
            ssh_dir.join("never.conf"),
            "Host leaked\n  HostName 8.8.8.8\nUser leaked\n",
        )
        .expect("write");

        let main_cfg = ssh_dir.join("config");
        fs::write(
            &main_cfg,
            r#"
            Include ~/.ssh/conf.d/[0-9]*.conf

            Host app
                Include scoped.conf
                Port 2299

            Match exec "false"
                Include never.conf
            "#,
        )
        .expect("write");

        let cfg = SshConfig::load_with_home(&main_cfg, Some(temp.path())).expect("load");
        let aliases: Vec<String> = cfg.list_hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(aliases, vec!["web", "app"]);

        let web = cfg.find_host("web").expect("web");
        assert_eq!(web.user.as_deref(), Some("first-user"));
        assert_eq!(web.hostname, "10.0.1.1");
        assert_eq!(web.port, 2202);

        // Directives both inside and after the conditional Include apply to `app`.
        let app = cfg.find_host("app").expect("app");
        assert_eq!(app.user.as_deref(), Some("from-include"));
        assert_eq!(app.port, 2299);

        // Include inside unsupported Match must not leak hosts or options.
        assert!(cfg.find_host("leaked").is_none());
        assert_eq!(cfg.resolve("leaked").user, None);
    }

    #[test]
    fn match_originalhost_negation_and_identity_deduplication() {
        let cfg = SshConfig::parse_with_home(
            r#"
            Host app-node
                HostName 10.5.5.5
                IdentityFile none
                IdentityFile ~/.ssh/id_a
                IdentityFile ~/.ssh/id_b

            Match originalhost app-node !host 192.168.*
                User matched-user

            Host *
                IdentityFile ~/.ssh/id_a
                IdentityFile ~/.ssh/id_c
            "#,
            Some(Path::new("/home/u")),
        );

        let node = cfg.resolve("app-node");
        assert_eq!(node.user.as_deref(), Some("matched-user"));
        assert_eq!(
            node.identity_files,
            vec![
                PathBuf::from("/home/u/.ssh/id_a"),
                PathBuf::from("/home/u/.ssh/id_b"),
                PathBuf::from("/home/u/.ssh/id_c"),
            ]
        );
    }

    #[test]
    fn wildcard_matching_handles_pathological_patterns_quickly() {
        let text = "a".repeat(64);
        assert!(!wildcard_match("*a*a*a*a*a*a*a*a*a*a*b", &text));
        assert!(wildcard_match("*a*a*a*a*", &text));
    }

    #[test]
    fn empty_config_resolve_has_matched_false_and_defaults() {
        let cfg = SshConfig::default();
        assert!(cfg.is_empty());
        let host = cfg.resolve("example.org");
        assert!(!host.matched);
        assert_eq!(host.alias, "example.org");
        assert_eq!(host.hostname, "example.org");
        assert_eq!(host.port, 22);
        assert_eq!(host.user, None);
        assert!(host.identity_files.is_empty());
        assert_eq!(host.known_hosts_target(), ("example.org", 22));
    }

    #[test]
    fn match_blocks_support_equals_syntax() {
        let cfg = SshConfig::parse(
            r#"
            Host app-node
                HostName 10.0.0.5

            Host bastion
                HostName 10.0.0.1

            Match host=10.0.0.* !host=10.0.0.1
                User equals-user

            Match originalhost=app-node
                Port 2211

            Match host = 10.0.0.*
                HostKeyAlias shared-net

            Match !originalhost = app-node host= 10.0.0.*
                User bastion-user
            "#,
        );

        assert!(
            cfg.warnings().is_empty(),
            "valid Match = syntax should produce no warnings: {:?}",
            cfg.warnings()
        );

        let node = cfg.resolve("app-node");
        assert_eq!(node.user.as_deref(), Some("equals-user"));
        assert_eq!(node.port, 2211);
        assert_eq!(node.host_key_alias.as_deref(), Some("shared-net"));

        let bastion = cfg.resolve("bastion");
        assert_eq!(bastion.user.as_deref(), Some("bastion-user"));
        assert_eq!(bastion.port, 22);
        assert_eq!(bastion.host_key_alias.as_deref(), Some("shared-net"));
    }

    #[test]
    fn include_treats_glob_metacharacters_in_base_and_home_dir_literally() {
        let temp = tempfile::tempdir().expect("temp dir");
        // Directory name deliberately contains glob brackets `[1]`.
        let weird_home = temp.path().join("home[1]");
        let ssh_dir = weird_home.join(".ssh");
        let conf_d = ssh_dir.join("conf.d");
        fs::create_dir_all(&conf_d).expect("mkdir");

        fs::write(
            conf_d.join("rel.conf"),
            "Host rel-host\n  HostName 10.1.0.1\n",
        )
        .expect("write");
        fs::write(
            conf_d.join("tilde.conf"),
            "Host tilde-host\n  HostName 10.1.0.2\n",
        )
        .expect("write");

        let main_cfg = ssh_dir.join("config");
        fs::write(
            &main_cfg,
            "Include conf.d/rel*.conf\nInclude ~/.ssh/conf.d/tilde*.conf\n",
        )
        .expect("write");

        let cfg = SshConfig::load_with_home(&main_cfg, Some(&weird_home)).expect("load");
        let aliases: Vec<String> = cfg.list_hosts().into_iter().map(|h| h.alias).collect();
        assert_eq!(aliases, vec!["rel-host", "tilde-host"]);
        assert_eq!(cfg.resolve("rel-host").hostname, "10.1.0.1");
        assert_eq!(cfg.resolve("tilde-host").hostname, "10.1.0.2");
    }

    #[test]
    fn glob_segment_match_is_iterative_and_handles_char_classes() {
        let text = "a".repeat(64);
        assert!(!glob_segment_match("*a*a*a*a*a*a*a*a*a*a*b", &text));
        assert!(glob_segment_match("[0-9]*.conf", "01-work.conf"));
        assert!(!glob_segment_match("[0-9]*.conf", "ab-work.conf"));
        assert!(glob_segment_match("[!0-9]?.conf", "a1.conf"));
        assert!(!glob_segment_match("[!0-9]?.conf", "01.conf"));
        assert!(glob_segment_match("a[b", "a[b"));
    }
}
