//! Command-line interface argument definitions.
//
// Every path flag in this module is the argv boundary: clap hands over raw,
// unvalidated values that `resolve_cli_path`/`ConfigPath` re-type into
// `MarkedPathBuf<Absolute>` during startup. No jinn logic consumes them raw.
#![allow(
    clippy::disallowed_types,
    reason = "this module is the argv/OsString boundary; every path flag is re-typed by resolve_cli_path at startup"
)]

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use clap_verbosity_flag::{Verbosity, WarnLevel};
use wherror::Error;

/// jinn - a TUI agent harness with a component/actor system.
#[derive(Debug, Parser)]
#[command(name = "jinn", version, about)]
pub struct Cli {
    /// Verbosity level for logging.
    #[command(flatten)]
    pub verbosity: Verbosity<WarnLevel>,

    /// Colorize trace output written to the log file.
    ///
    /// Traces only ever go to the log file (the terminal never shows traces in
    /// TUI mode), so this only affects file rendering. Default is plain text.
    #[arg(long, global = true)]
    pub trace_color: bool,

    /// Path to the log file. Defaults to the platform's state directory
    /// (e.g. `~/.local/state/jinn/jinn.log` on Linux).
    ///
    /// A relative path resolves against the process cwd; a leading `~`
    /// expands against the home directory.
    #[arg(long, value_hint = clap::ValueHint::FilePath)]
    pub log_file: Option<PathBuf>,

    /// Trim the log file to its last N complete lines at startup.
    ///
    /// `0` keeps everything: the file is never trimmed and grows unbounded
    /// across restarts. When the flag is omitted, the historical default
    /// (10,000 lines) applies.
    #[arg(long, value_name = "N")]
    pub log_tail_lines: Option<usize>,

    /// Path to the `jinn.toml` configuration file.
    ///
    /// The override applies to both reads and writes for the whole run, so the
    /// run's config stays a single coherent source of truth. A run that reads
    /// the config requires the file to already exist; `jinn config init` is
    /// the exception, since creating the file is what it is for.
    #[arg(long, global = true, value_hint = clap::ValueHint::FilePath)]
    pub config: Option<PathBuf>,

    /// Session database file. Defaults to the platform data directory.
    /// A relative path resolves against the process cwd; a leading `~`
    /// expands against the home directory.
    ///
    /// In debug builds this flag is **required** to prevent accidental use
    /// of the production database during development — except when the
    /// command is a bundled MCP server ([`Commands::Mcp`]): those children
    /// never open the session store, and the shipped config spawns them
    /// without a `--db-path`.
    #[arg(long, value_hint = clap::ValueHint::FilePath)]
    pub db_path: Option<PathBuf>,

    /// Dump every provider generation request to <dir> as a separate JSON file.
    /// Each file contains the complete request payload verbatim. A relative
    /// path resolves against the process cwd; a leading `~` expands against
    /// the home directory.
    #[arg(long, value_hint = clap::ValueHint::DirPath)]
    pub dump_requests: Option<PathBuf>,

    /// The subcommand to run. If omitted, launches the TUI.
    #[command(subcommand)]
    pub command: Option<Commands>,
}

impl Cli {
    /// Returns the database path if provided.
    ///
    /// In debug builds a missing `--db-path` on a non-MCP command is an
    /// error; see [`Self::debug_db_path_required`], which enforces the rule
    /// post-parse so the bundled MCP subcommands stay spawnable without the
    /// flag.
    pub fn db_path_opt(&self) -> Option<&PathBuf> {
        self.db_path.as_ref()
    }

    /// Debug-build guard: `--db-path` is required unless the command is a
    /// bundled MCP server (`jinn mcp …`, which never opens the session
    /// store), the external-remote client (`jinn remote …`, an HTTP
    /// client that needs no session store), a dictation utility
    /// (`jinn dictation …`, which reads the audio host, not the store),
    /// or the Lua runner (`jinn lua …`, a scripting runtime that needs
    /// no session store). Release builds always pass.
    ///
    /// # Errors
    ///
    /// Returns an error naming the missing flag when the rule is violated.
    pub fn debug_db_path_required(&self) -> Result<(), DebugDbPathError> {
        if cfg!(debug_assertions)
            && self.db_path.is_none()
            && !matches!(
                self.command,
                Some(
                    Commands::Mcp { .. }
                        | Commands::Remote { .. }
                        | Commands::Dictation { .. }
                        | Commands::Lua { .. }
                        | Commands::Browser { .. }
                        | Commands::Auth { .. }
                )
            )
        {
            return Err(DebugDbPathError);
        }
        Ok(())
    }
}

/// A debug build ran a session-store command without the required `--db-path`.
#[derive(Debug, Error)]
#[error(
    "--db-path is required in debug builds (development must not touch the \
     production database); bundled MCP servers (`jinn mcp …`) are exempt"
)]
pub struct DebugDbPathError;

/// Available subcommands.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Launch the TUI (default when no subcommand is given).
    Tui,

    /// Run without a terminal interface.
    #[cfg(debug_assertions)]
    Headless {
        /// Headless subcommand.
        #[command(subcommand)]
        command: Option<HeadlessCommands>,
    },

    /// Generate shell completions.
    Completions {
        /// The shell to generate completions for.
        shell: clap_complete::Shell,
    },

    /// Seed the default config files (jinn.toml, providers.toml,
    /// stream_rules.toml), each only when missing.
    ///
    /// Bundled resources (themes, personas, prompts, workflows, skills) are
    /// reconciled into place on every launch; use `--builtins` to
    /// force-restore them over local edits.
    Install {
        /// Overwrite every bundled resource with the shipped copy,
        /// reclaiming files you have edited. Config files are untouched.
        #[arg(long)]
        builtins: bool,
    },

    /// Fetch reference data from external sources.
    Fetch {
        /// The fetch subcommand to run.
        #[command(subcommand)]
        subcommand: FetchCommands,
    },

    /// Dictation utilities.
    Dictation {
        /// The dictation subcommand to run.
        #[command(subcommand)]
        subcommand: DictationCommands,
    },

    /// Manage user configuration files.
    Config {
        /// The config subcommand to run.
        #[command(subcommand)]
        subcommand: ConfigCommands,
    },

    /// Serve a bundled MCP server.
    ///
    /// Each subcommand runs one bundled server as a child process over
    /// stdio, driven by jinn's MCP subsystem
    Mcp {
        /// The mcp subcommand to run.
        #[command(subcommand)]
        subcommand: McpCommands,
    },

    /// Talk to a running jinn instance from outside.
    ///
    /// Discovers instances through the registry file each running jinn
    /// maintains (pid, port, working directory) and delivers a message
    /// into a live session.
    Remote {
        /// The remote subcommand to run.
        #[command(subcommand)]
        subcommand: RemoteCommands,
    },

    /// Manage the browser daemon — the single owner of the headed
    /// Chrome the browser tools drive.
    ///
    /// The daemon starts on its own the first time a browser tool needs
    /// it and keeps running after jinn exits; these subcommands are the
    /// explicit control surface. Client subcommands touch only the
    /// registry file under the state dir — never the config or the
    /// session store.
    Browser {
        /// The browser subcommand to run.
        #[command(subcommand)]
        subcommand: BrowserCommands,
    },

    /// Sign a provider's account in to this jinn, or out of it.
    ///
    /// `jinn auth login openai` opens the browser at OpenAI's "Sign in
    /// with ChatGPT" page, waits for the callback, and saves the account
    /// under `--label`. Every `openai-sub` block in `providers.toml` names
    /// the account it uses by that label. Not a TUI command.
    Auth {
        /// The auth subcommand to run.
        #[command(subcommand)]
        subcommand: AuthCommands,
    },

    /// Run an embedded Lua script.
    ///
    /// jinn carries its own Lua interpreter (the vendored Lua VM), so a
    /// script can run on a host with no python, node, or jq — and with no
    /// jinn config, session store, or running instance. Scripts reach
    /// capabilities through the injected `jinn` table (`jinn.fs`,
    /// `jinn.env`, `jinn.http`, `jinn.proc`, `jinn.stdio`, `jinn.json`,
    /// `jinn.toml`, `jinn.sleep`, `jinn.exit`, `jinn.args`) plus
    /// file-based `require` rooted at the script's directory. Not a TUI
    /// command.
    ///
    /// Trailing arguments after `--` become the script's `jinn.args`.
    Lua {
        /// Evaluate a code string instead of running a script file.
        ///
        /// A subcommand given alongside wins (files-win ordering is decided
        /// in the runner, not the parser — clap cannot name a subcommand
        /// field in `conflicts_with`).
        #[arg(long)]
        eval: Option<String>,

        /// Wall-clock budget for the script, in seconds. 0 disables the
        /// timeout entirely; the default is 30.
        #[arg(long)]
        timeout: Option<u64>,

        /// The lua subcommand to run (run/check/version). When given,
        /// `--eval` is ignored (they are mutually exclusive by the
        /// conflict group; the group exists so the help says so).
        #[command(subcommand)]
        subcommand: Option<LuaCommands>,
    },
}

/// Browser-daemon subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum BrowserCommands {
    /// Run the daemon itself: resolve the browser, launch headed Chrome,
    /// bind the loopback API, register, and serve until stopped.
    ///
    /// Refuses when the registry already shows a live daemon. Reads the
    /// `[browser]` section of jinn.toml (honoring `--config`), nothing
    /// else from it. Not a client command: this is the child the
    /// auto-start path spawns.
    Daemon {
        /// Path to an alternative jinn.toml for the `[browser]` section.
        #[arg(long)]
        config: Option<PathBuf>,
    },

    /// Start the daemon if none is live (the auto-start path, explicit).
    Start,

    /// Ask the running daemon to exit (graceful HTTP shutdown).
    Stop,

    /// Print the daemon's status and resolved binary, or "not running".
    Status,

    /// Stop, then start: the apply path for a `[browser]` config edit.
    Restart,
}

/// `jinn auth` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum AuthCommands {
    /// Sign in to a provider: opens the browser and waits for the callback.
    Login {
        /// The provider to sign in to (`openai`).
        provider: String,

        /// The label this account is saved under, and the name an
        /// `openai-sub` block's `account` line uses. Defaults to the
        /// account's email address.
        #[arg(long)]
        label: Option<String>,

        /// Do not open a browser; print the URL to visit instead.
        #[arg(long)]
        no_browser: bool,
    },

    /// Sign out of one saved account, revoking it at the provider.
    Logout {
        /// The provider to sign out of (`openai`).
        provider: String,

        /// The label the account was saved under. Required when more than
        /// one account is saved for the provider.
        #[arg(long)]
        label: Option<String>,
    },

    /// List the saved accounts.
    List,
}

/// Embedded-Lua subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum LuaCommands {
    /// Run a Lua script file; everything after `--` becomes `jinn.args`.
    Run {
        /// The script to run.
        script: PathBuf,

        /// Trailing arguments handed to the script through `jinn.args`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Serve a script's `jinn.tool` registrations as an MCP server on
    /// stdio; trailing args become `jinn.args`.
    ///
    /// The script runs once at startup to collect registrations, then the
    /// process serves `tools/list` and `tools/call` until the client
    /// disconnects. Configuration rides the ordinary `[mcp.x]` machinery:
    /// `command = "<jinn>"`, `args = ["lua", "serve", "<script>"]`. The
    /// parent `--timeout` flag is the per-call budget (default 60s, `0`
    /// disables).
    Serve {
        /// The script whose `jinn.tool` registrations to serve.
        script: PathBuf,

        /// Trailing arguments handed to the script through `jinn.args`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },

    /// Syntax-check script files without executing them.
    ///
    /// Prints `path:line: message` per failure and exits non-zero when
    /// any file fails to compile. Syntax only — the Lua type checker is
    /// not part of this gate.
    Check {
        /// The scripts to check.
        scripts: Vec<PathBuf>,
    },

    /// Print the jinn and vendored Lua versions.
    Version,
}

/// External-remote client subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum RemoteCommands {
    /// Deliver a message into a live session of a running jinn.
    Send {
        /// The target session's id (`jinn remote sessions` lists them).
        #[arg(long)]
        session: String,

        /// Queue the message behind any in-flight turn (the default).
        #[arg(long, group = "remote_mode")]
        queue: bool,

        /// Steer the running turn at its next prompt-assembly boundary.
        /// A steer aimed at an idle session is delivered as a queue
        /// message instead.
        #[arg(long, group = "remote_mode")]
        steer: bool,

        /// The target instance's pid (`jinn remote instances` lists
        /// them). Omit to target the most recently launched instance.
        #[arg(long)]
        instance: Option<u32>,

        /// The message text.
        message: String,
    },

    /// List the running jinn instances a client can reach.
    Instances,
    /// List the routing tags a model can be sent through.
    ///
    /// Those marked with `*` are configured to be used whenever the model is selected. This can be
    /// changed in the TUI or by editing `providers.toml`
    Endpoints {
        /// The model, as `/run` names it.
        model: String,
        /// The instance pid to ask; the newest when absent.
        #[arg(long)]
        instance: Option<u32>,
    },

    /// Write one session to a self-contained file and print its path.
    ///
    /// Any session the instance knows exports by id — loaded, unloaded, or
    /// archived — and an archived one is not activated. The file lands on
    /// the instance's disk, never the caller's. The written path goes to
    /// stdout; the instance's one-sentence refusal goes to stderr.
    Export {
        /// The session to export (`GET /sessions` on the instance lists the
        /// live ones; the TUI and web UI show every session's id).
        #[arg(long)]
        session: String,

        /// The destination. Absent writes `chat-export.html` in the
        /// session's working directory. An absolute path is used verbatim
        /// and anything else is relative to the session's working
        /// directory — never the caller's. The format follows the
        /// extension: `.html`/`.htm` or `.md`/`.markdown`.
        #[arg(long)]
        path: Option<String>,

        /// The instance pid to ask; the newest when absent.
        #[arg(long)]
        instance: Option<u32>,
    },

    /// Run one provider request in a fresh session and print the reply.
    ///
    /// The session is built from the flags (tools, skills, MCP servers,
    /// model, persona), never becomes the active one, and is archived
    /// once the reply is printed. The reply text goes to stdout; the
    /// outcome line goes to stderr.
    Run {
        /// The prompt text. Conflicts with `--prompt-file`.
        #[arg(long, conflicts_with = "prompt_file", group = "remote_prompt")]
        prompt: Option<String>,

        /// Read the prompt from this file (`-` for stdin).
        #[arg(long, group = "remote_prompt")]
        prompt_file: Option<String>,

        /// The tools the run may use, as `mode:name,name` — `allow:bash,save_plan`
        /// or `deny:bash`. Absent permits no tools. `conclude`,
        /// `notify_parent`, `spawn_subagent`, and `load_bot` are withheld
        /// whatever the list says.
        #[arg(long)]
        tools: Option<String>,

        /// The skills the run may load, as `mode:name,name`. Absent loads none.
        #[arg(long)]
        skills: Option<String>,

        /// The configured `[mcp.<name>]` servers to enable, comma-separated.
        /// Absent enables none.
        #[arg(long, value_delimiter = ',')]
        mcp: Vec<String>,

        /// The model, as an expanded `provider/model` id or a configured
        /// alias. Required: a run inherits nothing.
        #[arg(long)]
        model: Option<String>,

        /// The routing endpoint tag the model must already seed.
        #[arg(long)]
        endpoint: Option<String>,

        /// The persona name. Absent is `empty`, the shipped persona with
        /// no body.
        #[arg(long)]
        persona: Option<String>,
        /// The directory the run is rooted in: absolute, and an existing
        /// directory. Absent is the directory jinn was launched in.
        #[arg(long)]
        cwd: Option<String>,

        /// The reasoning effort: minimal, low, medium, high, xhigh, max.
        #[arg(long)]
        reasoning_effort: Option<String>,

        /// Discover environment files into the run's system prompt: the
        /// user's `_static.md` and `AGENTS.md`/`CLAUDE.md` from the run's
        /// cwd. Off by default: a run starts with nothing.
        #[arg(long)]
        context_files: bool,

        /// How long the instance holds the turn, in seconds. `0` (the
        /// default) is the instance's ten-minute default.
        #[arg(long, default_value_t = 0)]
        timeout: u64,

        /// The target instance's pid. Omit for the most recently launched.
        #[arg(long)]
        instance: Option<u32>,
    },
}

/// MCP server subcommands.
///
/// One variant per bundled server; variants are added here alongside
/// the server they spawn.
#[derive(Debug, Subcommand)]
pub enum McpCommands {
    /// Does nothing; starts jinn normally.
    Noop,
    /// Serve the builtin overgraph graph database over stdio MCP.
    Overgraph {
        /// Path to the graph database directory (default: jinn-managed
        /// location under the app data dir).
        #[arg(long)]
        db: Option<std::path::PathBuf>,
        /// Embedding model for the vector tools (default:
        /// bge-small-en-v1.5).
        ///
        /// The model's dimension is locked into the database permanently at
        /// the first open, so switching models later fails at startup unless
        /// pointed at a fresh `--db`.
        #[arg(long)]
        embed_model: Option<String>,
        /// Download the embedding model to the local cache and exit,
        /// without serving.
        #[arg(long)]
        fetch_model: bool,
    },
    /// Serve the builtin browser MCP server over stdio MCP.
    ///
    /// A thin client of the standalone browser daemon (`jinn browser
    /// daemon`): every tool call rides the daemon's loopback HTTP API,
    /// and the server process itself holds no Chrome connection, so a
    /// config-edit restart never recycles the browser.
    Browser,
    /// Serve the builtin smolvm microVM server over stdio MCP.
    ///
    /// Boots one ephemeral machine per invocation, mounts `--cwd`
    /// read-write at `/workspace` in the guest, and serves until the
    /// client disconnects.
    Smolvm {
        /// The host directory mounted at `/workspace` in the guest (the
        /// shipped MCP entry expands `<session_cwd>` into this).
        #[arg(long)]
        cwd: Option<std::path::PathBuf>,
        /// Machine manifest to boot; defaults to the jinn-managed seed
        /// (`~/.config/jinn/smolvm/alpine.toml`).
        #[arg(long)]
        smolfile: Option<std::path::PathBuf>,
    },
}

/// Headless subcommands.
#[derive(Debug, Subcommand)]
pub enum HeadlessCommands {
    /// Send a chat message.
    SendChat {
        /// The message text to send.
        message: String,
    },
    /// Run a keystroke script.
    Script {
        /// Path to a script file with one key sequence per line.
        path: String,
    },
}

/// Fetch subcommands.
#[derive(Debug, Subcommand)]
pub enum FetchCommands {
    /// Fetch model metadata from models.dev and save locally.
    Models,

    /// Download the dictation model into jinn's own cache directory.
    ///
    /// Fetches regardless of `[dictation] enabled` — fetching is a
    /// network operation, enabling is a config decision. Exits
    /// non-zero on platforms without a real backend.
    DictationModel,
}

/// Dictation subcommands.
#[derive(Debug, Subcommand)]
pub enum DictationCommands {
    /// List the capture input devices, marking the system default.
    ///
    /// The printed names are exactly what a `[dictation] device`
    /// value must equal — matching is strict, not fuzzy. Runs
    /// regardless of `[dictation] enabled`. Exits non-zero on
    /// platforms without a real backend.
    ListDevices,
}

/// Config subcommands.
#[derive(Debug, Subcommand)]
pub enum ConfigCommands {
    /// Write the default jinn.toml to disk.
    ///
    /// Refuses to overwrite an existing file unless --force is given.
    Init {
        /// Overwrite the file if it already exists.
        #[arg(long)]
        force: bool,
    },
    /// Write the default commented providers.toml template to disk.
    ///
    /// Refuses to overwrite an existing file unless --force is given.
    Providers {
        /// Overwrite the file if it already exists.
        #[arg(long)]
        force: bool,
    },
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test code: assertions use expect/panic to state what went wrong"
    )]
    use super::*;
    use clap::Parser;
    use marked_path::MarkedPathAccess;

    #[rstest::rstest]
    #[test]
    fn log_file_flag_defaults_to_none() {
        // Given a temp-rooted --db-path and no --log-file argument.
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from(["jinn", "--db-path", db_path.as_str()]);

        // Then Cli.log_file is None (default).
        assert!(cli.log_file.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn log_file_flag_global_overrides() {
        // Given a global --log-file argument before a subcommand.
        let dir = jinn_testutil::tempdir();
        let expected = dir.path.join("x.log").expect("temp root joins a bare name");
        let log_file = expected.to_string_lossy().to_string();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "--log-file",
            log_file.as_str(),
            "tui",
        ]);

        // Then Cli.log_file captures the override.
        assert_eq!(cli.log_file.as_deref(), Some(expected.as_path()));
    }

    #[rstest::rstest]
    #[test]
    fn log_tail_lines_defaults_to_none() {
        // Given a temp-rooted --db-path and no --log-tail-lines argument.
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from(["jinn", "--db-path", db_path.as_str()]);

        // Then Cli.log_tail_lines is None (the historical default applies).
        assert!(cli.log_tail_lines.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn log_tail_lines_zero_parses_as_keep_everything() {
        // Given a temp-rooted --db-path and --log-tail-lines 0.
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "--log-tail-lines",
            "0",
        ]);

        // Then the zero survives as Some(0) — absent and 0 are distinct
        // values, and 0 means keep everything.
        assert_eq!(cli.log_tail_lines, Some(0));
    }

    #[rstest::rstest]
    #[test]
    fn log_tail_lines_rejects_non_numeric_values() {
        // Given a temp-rooted --db-path and a non-numeric --log-tail-lines.
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "--log-tail-lines",
            "many",
        ]);

        // Then clap rejects it (usize value parsing).
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn log_dir_flag_removed() {
        // Given the old --log-dir argument (and a dummy --db-path, so a
        // missing --db-path cannot trigger first in debug mode).
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();
        let log_dir = dir
            .path
            .join("logs")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "--log-dir",
            log_dir.as_str(),
        ]);

        // Then clap rejects it (the flag has been removed).
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn headless_scoped_log_file_removed() {
        // Given --log-file scoped to the headless subcommand (old shape).
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();
        let log_file = dir
            .path
            .join("x.log")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "headless",
            "--log-file",
            log_file.as_str(),
            "send-chat",
            "hi",
        ]);

        // Then clap rejects it: the flag is global now, not a subcommand arg.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn log_file_flag_works_with_headless() {
        // Given a global --log-file alongside a headless subcommand.
        let dir = jinn_testutil::tempdir();
        let expected = dir.path.join("x.log").expect("temp root joins a bare name");
        let log_file = expected.to_string_lossy().to_string();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "--log-file",
            log_file.as_str(),
            "headless",
            "send-chat",
            "hi",
        ]);

        // Then Cli.log_file captures the override.
        assert_eq!(cli.log_file.as_deref(), Some(expected.as_path()));
    }

    #[rstest::rstest]
    #[test]
    fn config_flag_defaults_to_none() {
        // Given a temp-rooted --db-path and no --config argument.
        let dir = jinn_testutil::tempdir();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from(["jinn", "--db-path", db_path.as_str()]);

        // Then Cli.config is None (the default location is used).
        assert!(cli.config.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn config_flag_before_subcommand_captures_override() {
        // Given a --config argument before a subcommand.
        let dir = jinn_testutil::tempdir();
        let expected = dir
            .path
            .join("alt.toml")
            .expect("temp root joins a bare name");
        let config = expected.to_string_lossy().to_string();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "--config",
            config.as_str(),
            "tui",
        ]);

        // Then Cli.config captures the override and the subcommand still parses.
        assert_eq!(cli.config.as_deref(), Some(expected.as_path()));
        // And the subcommand was still recognized.
        assert!(matches!(cli.command, Some(Commands::Tui)));
    }

    #[rstest::rstest]
    #[test]
    fn config_flag_after_subcommand_captures_override() {
        // Given a --config argument after a subcommand.
        let dir = jinn_testutil::tempdir();
        let expected = dir
            .path
            .join("alt.toml")
            .expect("temp root joins a bare name");
        let config = expected.to_string_lossy().to_string();
        let db_path = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name")
            .to_string();

        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "--db-path",
            db_path.as_str(),
            "tui",
            "--config",
            config.as_str(),
        ]);

        // Then Cli.config captures the override (the flag is global).
        assert_eq!(cli.config.as_deref(), Some(expected.as_path()));
    }

    #[cfg(debug_assertions)]
    #[rstest::rstest]
    #[test]
    fn debug_guard_rejects_session_commands_without_db_path() {
        // Given no --db-path flag and a session-store command.
        // When parsing and running the debug guard.
        let cli = Cli::parse_from(["jinn", "tui"]);
        let result = cli.debug_db_path_required();

        // Then the guard rejects it (development must not touch production).
        assert!(result.is_err());
    }

    #[cfg(debug_assertions)]
    #[rstest::rstest]
    #[test]
    fn debug_guard_admits_mcp_subcommands_without_db_path() {
        // Given no --db-path flag and the bundled MCP server command.
        // When parsing and running the debug guard.
        let cli = Cli::parse_from(["jinn", "mcp", "overgraph"]);
        let result = cli.debug_db_path_required();

        // Then the guard passes: server children never open the session store.
        assert!(result.is_ok());
    }

    #[cfg(debug_assertions)]
    #[rstest::rstest]
    #[test]
    fn debug_guard_admits_remote_subcommands_without_db_path() {
        // Given no --db-path flag and the external remote client.
        // When parsing and running the debug guard.
        let cli = Cli::parse_from(["jinn", "remote", "instances"]);
        let result = cli.debug_db_path_required();

        // Then the guard passes: the client never opens the session store.
        assert!(result.is_ok());
    }

    #[rstest::rstest]
    #[test]
    fn remote_send_parses_with_an_explicit_mode() {
        // Given a send argv naming the mode and the session.
        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "remote",
            "send",
            "--session",
            "abc",
            "--steer",
            "do the thing",
        ]);

        // Then the variant carries the mode and the message.
        let Some(Commands::Remote {
            subcommand:
                RemoteCommands::Send {
                    session,
                    queue,
                    steer,
                    instance,
                    message,
                },
        }) = cli.command
        else {
            panic!("remote send should parse");
        };
        assert_eq!(session, "abc");
        assert!(!queue);
        assert!(steer);
        assert_eq!(instance, None);
        assert_eq!(message, "do the thing");
    }

    #[rstest::rstest]
    #[test]
    fn remote_send_defaults_to_queue_when_no_mode_flag_is_given() {
        // Given a send argv with neither mode flag.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "remote", "send", "--session", "abc", "hello"]);

        // Then neither flag is set; the client reads that as queue.
        let Some(Commands::Remote {
            subcommand: RemoteCommands::Send { queue, steer, .. },
        }) = cli.command
        else {
            panic!("remote send should parse");
        };
        assert!(!queue);
        assert!(!steer);
    }

    #[rstest::rstest]
    #[test]
    fn remote_send_rejects_both_mode_flags() {
        // Given a send argv carrying both --queue and --steer.
        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "remote",
            "send",
            "--session",
            "abc",
            "--queue",
            "--steer",
            "hello",
        ]);

        // Then parsing fails: the caller must pick one mode.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn remote_send_requires_the_session_flag() {
        // Given a send argv with no --session.
        // When parsing.
        let result = Cli::try_parse_from(["jinn", "remote", "send", "hello"]);

        // Then parsing fails naming the missing flag.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn remote_run_parses_every_flag() {
        // Given a run argv carrying every flag.
        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "remote",
            "run",
            "--prompt",
            "hello",
            "--tools",
            "allow:bash,save_plan",
            "--skills",
            "deny:slow-skill",
            "--mcp",
            "alpha,beta",
            "--model",
            "prov/model",
            "--endpoint",
            "anthropic",
            "--persona",
            "reviewer",
            "--reasoning-effort",
            "high",
            "--context-files",
            "--timeout",
            "120",
            "--instance",
            "42",
        ]);

        // Then each flag lands in its field and the defaults hold where absent.
        let Some(Commands::Remote {
            subcommand:
                RemoteCommands::Run {
                    prompt,
                    prompt_file,
                    tools,
                    skills,
                    mcp,
                    model,
                    endpoint,
                    persona,
                    cwd,
                    reasoning_effort,
                    context_files,
                    timeout,
                    instance,
                },
        }) = cli.command
        else {
            panic!("remote run should parse");
        };
        assert_eq!(prompt.as_deref(), Some("hello"));
        assert_eq!(prompt_file, None);
        assert_eq!(tools.as_deref(), Some("allow:bash,save_plan"));
        assert_eq!(skills.as_deref(), Some("deny:slow-skill"));
        assert_eq!(mcp, vec!["alpha".to_owned(), "beta".to_owned()]);
        assert_eq!(model.as_deref(), Some("prov/model"));
        assert_eq!(endpoint.as_deref(), Some("anthropic"));
        assert_eq!(persona.as_deref(), Some("reviewer"));
        assert_eq!(cwd.as_deref(), None);
        assert_eq!(reasoning_effort.as_deref(), Some("high"));
        assert!(context_files);
        assert_eq!(timeout, 120);
        assert_eq!(instance, Some(42));
    }

    #[rstest::rstest]
    #[test]
    fn remote_run_rejects_a_prompt_with_a_prompt_file() {
        // Given a run argv carrying both --prompt and --prompt-file.
        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "remote",
            "run",
            "--prompt",
            "hello",
            "--prompt-file",
            "p.md",
        ]);

        // Then parsing fails: the caller must pick one source.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn remote_run_accepts_a_prompt_file_dash_for_stdin() {
        // Given a run argv reading the prompt from stdin.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "remote", "run", "--prompt-file", "-"]);

        // Then the file flag carries the dash and the timeout is the default.
        let Some(Commands::Remote {
            subcommand:
                RemoteCommands::Run {
                    prompt_file,
                    timeout,
                    ..
                },
        }) = cli.command
        else {
            panic!("remote run should parse");
        };
        assert_eq!(prompt_file.as_deref(), Some("-"));
        assert_eq!(timeout, 0);
    }

    #[rstest::rstest]
    #[test]
    fn mcp_smolvm_parses_the_cwd_and_leaves_the_manifest_default() {
        // Given an `mcp smolvm` argv carrying --cwd.
        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "mcp",
            "smolvm",
            "--cwd",
            "/home/me/worktrees/feature",
        ]);

        // Then the cwd is carried raw for the server crate to type, and no
        // manifest override was given.
        let cli = result.expect("parse");
        let Some(Commands::Mcp {
            subcommand: McpCommands::Smolvm { cwd, smolfile },
        }) = cli.command
        else {
            panic!("expected the smolvm subcommand");
        };
        assert_eq!(
            cwd.as_deref().map(std::path::Path::new),
            Some(std::path::Path::new("/home/me/worktrees/feature"))
        );
        assert!(smolfile.is_none());
    }

    #[rstest::rstest]
    #[test]
    fn mcp_smolvm_parses_an_optional_smolfile_override() {
        // Given an `mcp smolvm` argv carrying both flags.
        // When parsing.
        let result = Cli::try_parse_from([
            "jinn",
            "mcp",
            "smolvm",
            "--cwd",
            "/worktree",
            "--smolfile",
            "/home/me/.config/jinn/smolvm/custom.toml",
        ]);

        // Then both values ride through untouched.
        let cli = result.expect("parse");
        let Some(Commands::Mcp {
            subcommand: McpCommands::Smolvm { cwd, smolfile },
        }) = cli.command
        else {
            panic!("expected the smolvm subcommand");
        };
        assert_eq!(
            cwd.as_deref().map(std::path::Path::new),
            Some(std::path::Path::new("/worktree"))
        );
        assert_eq!(
            smolfile.as_deref().map(std::path::Path::new),
            Some(std::path::Path::new(
                "/home/me/.config/jinn/smolvm/custom.toml"
            ))
        );
    }

    #[rstest::rstest]
    #[test]
    fn remote_send_parses_an_instance_pid() {
        // Given a send argv targeting an explicit instance.
        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "remote",
            "send",
            "--session",
            "abc",
            "--instance",
            "4242",
            "hello",
        ]);

        // Then the pid rides the variant.
        let Some(Commands::Remote {
            subcommand: RemoteCommands::Send { instance, .. },
        }) = cli.command
        else {
            panic!("remote send should parse");
        };
        assert_eq!(instance, Some(4242));
    }

    #[rstest::rstest]
    #[test]
    fn remote_export_parses_bare() {
        // Given an export argv naming only the session.
        let cli = Cli::parse_from(["jinn", "remote", "export", "--session", "abc"]);

        // Then the session rides the variant with no path and no instance.
        let Some(Commands::Remote {
            subcommand:
                RemoteCommands::Export {
                    session,
                    path,
                    instance,
                },
        }) = cli.command
        else {
            panic!("remote export should parse");
        };
        assert_eq!(session, "abc");
        assert_eq!(path, None);
        assert_eq!(instance, None);
    }

    #[rstest::rstest]
    #[test]
    fn remote_export_parses_a_path() {
        // Given an export argv naming a destination.
        let cli = Cli::parse_from([
            "jinn",
            "remote",
            "export",
            "--session",
            "abc",
            "--path",
            "notes/chat.md",
        ]);

        // Then the destination rides the variant verbatim.
        let Some(Commands::Remote {
            subcommand: RemoteCommands::Export { path, .. },
        }) = cli.command
        else {
            panic!("remote export should parse");
        };
        assert_eq!(path.as_deref(), Some("notes/chat.md"));
    }

    #[rstest::rstest]
    #[test]
    fn remote_export_parses_an_instance_pid() {
        // Given an export argv targeting an explicit instance.
        let cli = Cli::parse_from([
            "jinn",
            "remote",
            "export",
            "--session",
            "abc",
            "--instance",
            "4242",
        ]);

        // Then the pid rides the variant.
        let Some(Commands::Remote {
            subcommand: RemoteCommands::Export { instance, .. },
        }) = cli.command
        else {
            panic!("remote export should parse");
        };
        assert_eq!(instance, Some(4242));
    }

    #[rstest::rstest]
    #[test]
    fn remote_export_requires_the_session_flag() {
        // Given an export argv with no --session.
        let result = Cli::try_parse_from(["jinn", "remote", "export"]);

        // Then clap refuses it.
        assert!(result.is_err());
    }

    #[rstest::rstest]
    #[test]
    fn remote_endpoints_parses_a_model() {
        // Given an endpoints argv naming a model.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "remote", "endpoints", "openrouter/foo/bar"]);

        // Then the model lands in the variant with no instance selected.
        let Some(Commands::Remote {
            subcommand: RemoteCommands::Endpoints { model, instance },
        }) = cli.command
        else {
            panic!("remote endpoints should parse");
        };
        assert_eq!(model, "openrouter/foo/bar");
        assert_eq!(instance, None);
    }

    #[rstest::rstest]
    #[test]
    fn remote_endpoints_parses_an_instance_pid() {
        // Given an endpoints argv targeting an explicit instance.
        // When parsing.
        let cli = Cli::parse_from([
            "jinn",
            "remote",
            "endpoints",
            "--instance",
            "4242",
            "prov/model",
        ]);

        // Then the pid rides the variant.
        let Some(Commands::Remote {
            subcommand: RemoteCommands::Endpoints { instance, .. },
        }) = cli.command
        else {
            panic!("remote endpoints should parse");
        };
        assert_eq!(instance, Some(4242));
    }

    #[rstest::rstest]
    #[test]
    fn remote_instances_parses_bare() {
        // Given the listing argv.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "remote", "instances"]);

        // Then the variant matches.
        assert!(matches!(
            cli.command,
            Some(Commands::Remote {
                subcommand: RemoteCommands::Instances
            })
        ));
    }

    #[cfg(debug_assertions)]
    #[rstest::rstest]
    #[test]
    fn debug_guard_passes_with_db_path_provided() {
        // Given --db-path and a session-store command. The value is never
        // read, only presence — a relative name keeps the test portable.
        let cli = Cli::parse_from(["jinn", "--db-path", "test-session-store.db", "tui"]);

        // When the debug guard is run.
        let result = cli.debug_db_path_required();

        // Then the guard passes.
        assert!(result.is_ok());
    }

    #[rstest::rstest]
    #[test]
    fn db_path_opt_returns_some_when_provided() {
        // Given a temp-rooted --db-path.
        let dir = jinn_testutil::tempdir();
        let expected = dir
            .path
            .join("test.db")
            .expect("temp root joins a bare name");
        let expected_str = expected.to_string_lossy().to_string();

        // When parsing.
        let cli = Cli::parse_from(["jinn", "--db-path", expected_str.as_str()]);

        // Then db_path_opt returns the path.
        assert_eq!(
            cli.db_path_opt().map(std::path::PathBuf::as_path),
            Some(expected.as_path())
        );
    }

    #[rstest::rstest]
    #[test]
    fn mcp_subcommand_is_named_overgraph() {
        // Given the builtin MCP server's argv shape.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "mcp", "overgraph"]);

        // Then the variant matches.
        assert!(matches!(
            cli.command,
            Some(Commands::Mcp {
                subcommand: McpCommands::Overgraph { .. }
            })
        ));
    }

    #[rstest::rstest]
    #[test]
    fn dictation_list_devices_parses() {
        // Given the dictation list-devices argv shape.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "dictation", "list-devices"]);

        // Then the variant matches.
        assert!(matches!(
            cli.command,
            Some(Commands::Dictation {
                subcommand: DictationCommands::ListDevices
            })
        ));
    }

    #[rstest::rstest]
    #[test]
    fn dictation_command_needs_no_db_path() {
        // Given a dictation command with no --db-path (it reads the
        // audio host, never the session store).
        let cli = Cli::parse_from(["jinn", "dictation", "list-devices"]);

        // When the debug-build guard runs.
        // Then it passes: dictation joins the MCP/remote exemption.
        cli.debug_db_path_required().expect("dictation is exempt");
    }

    #[rstest::rstest]
    #[test]
    fn lua_version_parses() {
        // Given the lua version argv shape.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "lua", "version"]);

        // Then the variant matches with no subcommand fields set.
        assert!(matches!(
            cli.command,
            Some(Commands::Lua {
                eval: None,
                timeout: None,
                subcommand: Some(LuaCommands::Version)
            })
        ));
    }

    #[rstest::rstest]
    #[test]
    fn lua_run_parses_with_trailing_args() {
        // Given a lua run argv with script args after the separator.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "lua", "run", "s.lua", "--", "--flag", "value"]);

        // Then the script and the post-`--` argv both land.
        assert!(matches!(
            cli.command,
            Some(Commands::Lua {
                subcommand: Some(LuaCommands::Run { args, .. }),
                ..
            }) if args == vec!["--flag".to_owned(), "value".to_owned()]
        ));
    }

    #[rstest::rstest]
    #[test]
    fn lua_eval_parses_with_a_timeout() {
        // Given a lua --eval argv carrying a timeout.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "lua", "--timeout", "5", "--eval", "return 1"]);

        // Then the eval string and the explicit timeout both land.
        assert!(matches!(
            cli.command,
            Some(Commands::Lua {
                eval: Some(source),
                timeout: Some(5),
                subcommand: None,
            }) if source == "return 1"
        ));
    }

    #[rstest::rstest]
    #[test]
    fn lua_check_parses_multiple_scripts() {
        // Given a lua check argv naming two scripts.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "lua", "check", "a.lua", "b.lua"]);

        // Then both scripts land in the check subcommand.
        assert!(matches!(
            cli.command,
            Some(Commands::Lua {
                subcommand: Some(LuaCommands::Check { scripts }),
                ..
            }) if scripts.len() == 2
        ));
    }

    #[rstest::rstest]
    #[test]
    fn lua_bare_parses_with_no_subcommand_and_no_eval() {
        // Given a bare `jinn lua` (an error exit is the runner's choice,
        // not the parser's).
        // When parsing.
        let cli = Cli::parse_from(["jinn", "lua"]);

        // Then the variant matches with everything unset.
        assert!(matches!(
            cli.command,
            Some(Commands::Lua {
                eval: None,
                timeout: None,
                subcommand: None,
            })
        ));
    }

    #[rstest::rstest]
    #[test]
    fn lua_command_needs_no_db_path() {
        // Given a lua command with no --db-path (a scripting runtime
        // that never opens the session store).
        let cli = Cli::parse_from(["jinn", "lua", "version"]);

        // When the debug-build guard runs.
        // Then it passes: lua joins the MCP/remote/dictation exemption.
        cli.debug_db_path_required().expect("lua is exempt");
    }

    #[rstest::rstest]
    #[test]
    fn lua_eval_with_a_subcommand_parses_and_the_subcommand_wins_at_the_runner() {
        // Given both --eval and a subcommand on one argv.
        // When parsing.
        let cli = Cli::parse_from(["jinn", "lua", "--eval", "return 1", "version"]);

        // Then the parse succeeds; files-win ordering is the runner's call.
        let Some(Commands::Lua {
            eval, subcommand, ..
        }) = cli.command
        else {
            panic!("lua variant expected");
        };
        assert_eq!(eval.as_deref(), Some("return 1"));
        assert!(matches!(subcommand, Some(LuaCommands::Version)));
    }
}
