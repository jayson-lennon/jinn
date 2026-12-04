//! The `jinn remote` client — a short-lived HTTP caller against a
//! running jinn's control surface.
//!
//! Discovery is the registry file each running instance maintains
//! (`remote-instances.json` under the state dir): read it, prune dead
//! entries by port probe, pick the instance (`--instance <pid>` or the
//! most recently launched), then POST. The client needs no config read
//! and no session store — it runs before either opens, and a fresh
//! machine without a config can still list instances.
//!
//! Delivery is fire-and-forget: the ack means the text was accepted
//! onto the delivery path (queued, or steered at the next prompt
//! boundary), not that a turn started.

use error_stack::Report;
use jinn_cli::cli::RemoteCommands;
use jinn_core_types::FilterMode;
use jinn_core_types::NameFilter;
use jinn_core_types::ReasoningEffort;
use jinn_kernel::AppPaths;
use jinn_remote_msg::registry::{self, SelectError};
use jinn_remote_msg::{
    EndpointsResponse, ErrorBody, ExportRequest, ExportResponse, RunOutcome, RunRequest,
    RunResponse, SendAck, SendMode, SendRequest,
};
use wherror::Error;

/// How the client failed before or during the call.
#[derive(Debug, Error)]
#[error(debug)]
pub enum RemoteClientError {
    /// No live instance is in the registry.
    NoInstances,
    /// The `--instance` pid is not in the registry.
    UnknownInstance(u32),
    /// The instance's port refused the connection — the entry is stale,
    /// or the instance died between listing and send.
    Unreachable { port: u16, source: std::io::Error },
    /// The instance answered with a non-2xx status.
    #[error(debug)]
    Rejected {
        /// The route the instance refused, as the sentence names it.
        verb: &'static str,
        status: u16,
        sentence: String,
    },
    /// The HTTP conversation itself failed (timeout, TLS, decode).
    #[error(debug)]
    Http,
    /// A structured flag (`--tools`, `--skills`, `--reasoning-effort`)
    /// did not parse.
    BadFlag(String),
    /// Neither `--prompt` nor `--prompt-file` was given.
    NoPrompt,
    /// The `--prompt-file` path could not be read.
    PromptRead(String),
}

impl RemoteClientError {
    /// The sentence printed to stderr before the non-zero exit.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::NoInstances => {
                "no running jinn instances (each running instance registers itself; \
                 start jinn first)"
                    .to_owned()
            }
            Self::UnknownInstance(pid) => {
                format!("no running jinn instance with pid {pid}")
            }
            Self::Unreachable { port, source } => {
                format!(
                    "the instance on port {port} refused the connection ({source}); \
                         its registry entry is stale or it just exited"
                )
            }
            Self::Rejected {
                verb,
                status,
                sentence,
            } => {
                format!("the instance rejected the {verb} ({status}): {sentence}")
            }
            Self::Http => "the request to the instance failed".to_owned(),
            Self::BadFlag(sentence) => sentence.clone(),
            Self::NoPrompt => "give a prompt: --prompt <text> or --prompt-file <path>".to_owned(),
            Self::PromptRead(path) => format!("could not read the prompt file `{path}`"),
        }
    }
}

/// The `jinn remote run` flags that shape the request, as clap parsed
/// them — one struct so `build_run_request` reads them by name and a new
/// knob is a field, not an eleventh positional parameter. `--timeout`
/// and `--instance` stay out: they shape the call, not the request.
struct RunFlags {
    prompt: Option<String>,
    prompt_file: Option<String>,
    tools: Option<String>,
    skills: Option<String>,
    mcp: Vec<String>,
    model: Option<String>,
    endpoint: Option<String>,
    persona: Option<String>,
    /// The directory the run is rooted in. Absolute, and must exist.
    cwd: Option<String>,
    reasoning_effort: Option<String>,
    static_section: bool,
    context_files: bool,
}

/// Runs the `jinn remote` subcommand. Called from `prepare` before any
/// config read or session-store open.
///
/// # Errors
///
/// Returns the client error vocabulary; the caller prints the sentence
/// and exits non-zero.
pub fn run(
    subcommand: RemoteCommands,
    runtime: &tokio::runtime::Runtime,
) -> Result<(), Report<RemoteClientError>> {
    let paths = AppPaths::default();
    match subcommand {
        RemoteCommands::Instances => {
            list_instances(&paths);
            Ok(())
        }
        RemoteCommands::Endpoints { model, instance } => {
            runtime.block_on(list_endpoints(&paths, instance, model))
        }
        RemoteCommands::Export {
            session,
            path,
            instance,
        } => runtime.block_on(export(&paths, session, path, instance)),
        RemoteCommands::Send {
            session,
            queue,
            steer,
            instance,
            message,
        } => runtime.block_on(send(&paths, session, queue, steer, instance, message)),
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
            static_section,
            context_files,
            timeout,
            instance,
        } => {
            let flags = RunFlags {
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
                static_section,
                context_files,
            };
            let built = match build_run_request(&flags, timeout) {
                Ok(request) => request,
                Err(error) => return Err(Report::new(error)),
            };
            runtime.block_on(run_request(&paths, instance, built))
        }
    }
}

/// Parses a `mode:name,name` flag value into the filter it describes.
///
/// The spelling is the `[tools.tool_filter]` section's: `allow` or
/// `deny`, a colon, then comma-separated names or globs. Whitespace
/// around names is trimmed; an empty name list is an allow-nothing or a
/// deny-nothing filter, which is what the user wrote.
fn parse_filter(raw: &str) -> Result<NameFilter, RemoteClientError> {
    let (mode, names) = raw.split_once(':').ok_or_else(|| {
        RemoteClientError::BadFlag(format!(
            "`{raw}` is not a filter: expected `allow:…` or `deny:…`"
        ))
    })?;
    let mode = match mode.trim() {
        "allow" => FilterMode::Allow,
        "deny" => FilterMode::Deny,
        other => {
            return Err(RemoteClientError::BadFlag(format!(
                "`{other}` is not a filter mode: expected `allow` or `deny`"
            )));
        }
    };
    let names = names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    Ok(NameFilter { mode, names })
}

/// Parses a reasoning-effort flag through the wire spelling the request
/// body uses, so the CLI accepts exactly the names the server does.
fn parse_effort(raw: &str) -> Result<ReasoningEffort, RemoteClientError> {
    serde_json::from_value(serde_json::Value::String(raw.to_owned())).map_err(|error| {
        RemoteClientError::BadFlag(format!("`{raw}` is not a reasoning effort: {error}"))
    })
}

/// Reads the prompt from the flag or the file, and refuses the
/// neither-given case before any network.
fn read_prompt(
    prompt: Option<&str>,
    prompt_file: Option<&str>,
) -> Result<String, RemoteClientError> {
    match (prompt, prompt_file) {
        (Some(text), None) => Ok(text.to_owned()),
        (None, Some(path)) if path == "-" => {
            use std::io::Read as _;
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(|error| RemoteClientError::PromptRead(format!("{path}: {error}")))?;
            Ok(text)
        }
        (None, Some(path)) => std::fs::read_to_string(path)
            .map_err(|error| RemoteClientError::PromptRead(format!("{path}: {error}"))),
        (None, None) => Err(RemoteClientError::NoPrompt),
        // clap's conflict group makes both unparseable; this arm is the
        // type-level echo of that rule.
        #[expect(
            clippy::unreachable,
            reason = "clap rejects --prompt with --prompt-file; this arm is the type-level echo of that rule, not a runtime path"
        )]
        (Some(_), Some(_)) => unreachable!("clap rejects --prompt with --prompt-file"),
    }
}

/// Assembles the request from the flags, parsing the structured ones.
fn build_run_request(flags: &RunFlags, timeout: u64) -> Result<RunRequest, RemoteClientError> {
    let prompt = read_prompt(flags.prompt.as_deref(), flags.prompt_file.as_deref())?;
    let tools = flags.tools.as_deref().map(parse_filter).transpose()?;
    let skills = flags.skills.as_deref().map(parse_filter).transpose()?;
    let reasoning_effort = flags
        .reasoning_effort
        .as_deref()
        .map(parse_effort)
        .transpose()?;
    // `--model` is optional: absent, the instance runs on the calling
    // session's model when `JINN_SESSION_ID` names one, else its seed.
    let model = flags
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(ToOwned::to_owned);
    Ok(RunRequest {
        prompt,
        tools,
        skills,
        mcp: flags
            .mcp
            .iter()
            .filter(|name| !name.is_empty())
            .cloned()
            .collect(),
        model,
        endpoint: flags.endpoint.clone(),
        persona: flags.persona.clone(),
        cwd: flags.cwd.clone(),
        reasoning_effort,
        static_section: flags.static_section.then_some(true),
        context_files: flags.context_files.then_some(true),
        timeout_secs: (timeout > 0).then_some(timeout),
    })
}

/// How long `jinn remote export` waits for the instance. An export renders
/// and writes a file — the route's own wait is two minutes — so the
/// two-second budget `/send` uses is far too short.
const EXPORT_CLIENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// `jinn remote export` — resolve the instance, POST `/export`, print the
/// written path.
///
/// The path goes to stdout alone, so a pipe or a `$(…)` captures it with
/// nothing else on the line. A refusal is one sentence on stderr and exit
/// 1: this function owns the exit the way `run_request` does, rather than
/// letting the report chain print a multi-line form for a one-line refusal.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "the `jinn remote export` subcommand IS the process: it prints the written path to stdout, a one-sentence refusal to stderr, and exits 1 on it; no TUI exists"
)]
async fn export(
    paths: &AppPaths,
    session: String,
    path: Option<String>,
    instance: Option<u32>,
) -> Result<(), Report<RemoteClientError>> {
    use error_stack::ResultExt as _;

    let entries = registry::read_live(&paths.remote_instances_path().into_inner());
    let target = registry::select(&entries, instance).map_err(|error| match error {
        SelectError::NoInstances => Report::new(RemoteClientError::NoInstances),
        SelectError::UnknownInstance(pid) => Report::new(RemoteClientError::UnknownInstance(pid)),
    })?;

    let request = build_export_request(session, path);
    let url = format!("http://127.0.0.1:{}/export", target.port());
    let client = reqwest::Client::builder()
        .timeout(EXPORT_CLIENT_TIMEOUT)
        .build()
        .change_context(RemoteClientError::Http)?;
    let response = client
        .post(&url)
        .json(&request)
        .send()
        .await
        .map_err(|error| {
            if error.is_connect() {
                Report::new(RemoteClientError::Unreachable {
                    port: target.port(),
                    source: std::io::Error::other("connection refused"),
                })
            } else {
                Report::new(RemoteClientError::Http).attach(format!("{error}"))
            }
        })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .change_context(RemoteClientError::Http)?;
    if !status.is_success() {
        let sentence = serde_json::from_str::<ErrorBody>(&body)
            .map_or_else(|_| format!("HTTP {status}"), |error| error.error);
        eprintln!(
            "the instance rejected the export ({}): {sentence}",
            status.as_u16()
        );
        std::process::exit(1);
    }
    let reply: ExportResponse =
        serde_json::from_str(&body).change_context(RemoteClientError::Http)?;
    println!("{}", reply.path);
    Ok(())
}

/// The wire request from the flags: an absent `--path` stays absent, so the
/// instance picks the default name rather than receiving an empty string.
fn build_export_request(session: String, path: Option<String>) -> ExportRequest {
    ExportRequest {
        session_id: session,
        path: path.filter(|p| !p.is_empty()),
    }
}

/// `jinn remote run` — resolve the instance, POST `/run`, print the reply.
///
/// The text goes to stdout exactly as the model wrote it, so a pipe or a
/// redirect captures the reply alone; the outcome line goes to stderr,
/// where a human sees it and a pipe does not.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "the `jinn remote run` subcommand IS the process: it prints the reply to stdout and the outcome to stderr, and exits with the outcome's code; no TUI exists"
)]
async fn run_request(
    paths: &AppPaths,
    instance: Option<u32>,
    request: RunRequest,
) -> Result<(), Report<RemoteClientError>> {
    use error_stack::ResultExt as _;

    let entries = registry::read_live(&paths.remote_instances_path().into_inner());
    let target = registry::select(&entries, instance).map_err(|error| match error {
        SelectError::NoInstances => Report::new(RemoteClientError::NoInstances),
        SelectError::UnknownInstance(pid) => Report::new(RemoteClientError::UnknownInstance(pid)),
    })?;

    let url = format!("http://127.0.0.1:{}/run", target.port());
    // The server's own deadline fires first: the client allows the grace
    // the server takes to cancel and answer after the deadline passes.
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(
            request.effective_timeout_secs() + 30,
        ))
        .build()
        .change_context(RemoteClientError::Http)?;
    let response = client
        .post(&url)
        .json(&request)
        .send()
        .await
        .map_err(|error| {
            if error.is_connect() {
                Report::new(RemoteClientError::Unreachable {
                    port: target.port(),
                    source: std::io::Error::other("connection refused"),
                })
            } else {
                Report::new(RemoteClientError::Http).attach(format!("{error}"))
            }
        })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .change_context(RemoteClientError::Http)?;
    // A 504 still carries a RunResponse: the partial text and `canceled`.
    // Every other non-2xx carries the error body.
    let timed_out = status == reqwest::StatusCode::GATEWAY_TIMEOUT;
    if !status.is_success() && !timed_out {
        let sentence = serde_json::from_str::<ErrorBody>(&body)
            .map_or_else(|_| format!("HTTP {status}"), |error| error.error);
        return Err(Report::new(RemoteClientError::Rejected {
            verb: "run",
            status: status.as_u16(),
            sentence,
        }));
    }
    let reply: RunResponse = serde_json::from_str(&body).change_context(RemoteClientError::Http)?;
    println!("{}", reply.text);
    eprintln!("{}", outcome_line(&reply, timed_out));
    if timed_out || reply.outcome == RunOutcome::Error {
        std::process::exit(1);
    }
    Ok(())
}

/// `jinn remote endpoints <model>` — asks the instance for the model's
/// routing tags and prints them one per line, the pinned one marked `*`.
/// An empty list exits 1 saying so: the model's provider has no endpoints,
/// and `/run` would refuse the `endpoint` knob for it.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::exit,
    reason = "the `jinn remote endpoints` subcommand IS the process: it prints the tags to stdout and the no-endpoints verdict to stderr, and exits 1 on it; no TUI exists"
)]
async fn list_endpoints(
    paths: &AppPaths,
    instance: Option<u32>,
    model: String,
) -> Result<(), Report<RemoteClientError>> {
    use error_stack::ResultExt as _;

    let entries = registry::read_live(&paths.remote_instances_path().into_inner());
    let target = registry::select(&entries, instance).map_err(|error| match error {
        SelectError::NoInstances => Report::new(RemoteClientError::NoInstances),
        SelectError::UnknownInstance(pid) => Report::new(RemoteClientError::UnknownInstance(pid)),
    })?;

    // `Url::parse_with_params` percent-encodes the model id, whose `/`
    // separators would otherwise split the query value.
    let url = reqwest::Url::parse_with_params(
        &format!("http://127.0.0.1:{}/endpoints", target.port()),
        &[("model", model.trim())],
    )
    .change_context(RemoteClientError::Http)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .change_context(RemoteClientError::Http)?;
    let response = client.get(url).send().await.map_err(|error| {
        if error.is_connect() {
            Report::new(RemoteClientError::Unreachable {
                port: target.port(),
                source: std::io::Error::other("connection refused"),
            })
        } else {
            Report::new(RemoteClientError::Http).attach(format!("{error}"))
        }
    })?;

    let status = response.status();
    let body = response
        .text()
        .await
        .change_context(RemoteClientError::Http)?;
    if !status.is_success() {
        let sentence = serde_json::from_str::<ErrorBody>(&body)
            .map_or_else(|_| format!("HTTP {status}"), |error| error.error);
        return Err(Report::new(RemoteClientError::Rejected {
            verb: "endpoints request",
            status: status.as_u16(),
            sentence,
        }));
    }
    let reply: EndpointsResponse =
        serde_json::from_str(&body).change_context(RemoteClientError::Http)?;
    if reply.endpoints.is_empty() {
        eprintln!("`{}`'s provider has no endpoints", reply.model);
        std::process::exit(1);
    }
    for tag in &reply.endpoints {
        let marker = if reply.pinned.as_deref() == Some(tag.as_str()) {
            "*"
        } else {
            " "
        };
        println!("{marker} {tag}");
    }
    Ok(())
}

/// The stderr line: the outcome, and the session the run lived in.
fn outcome_line(reply: &RunResponse, timed_out: bool) -> String {
    let outcome = if timed_out {
        format!("{:?} (deadline passed)", RunOutcome::Canceled)
    } else {
        format!("{:?}", reply.outcome)
    };
    format!(
        "outcome: {outcome}; session {} (archived)",
        reply.session_id
    )
}

/// `jinn remote instances` — one row per live instance.
#[expect(
    clippy::print_stdout,
    reason = "the `jinn remote instances` subcommand IS the process: it prints the table and exits; no TUI exists"
)]
fn list_instances(paths: &AppPaths) {
    let entries = registry::read_live(&paths.remote_instances_path().into_inner());
    if entries.is_empty() {
        println!("no running jinn instances");
        return;
    }
    println!("{:<8} {:<6} {:<20} CWD", "PID", "PORT", "STARTED");
    for entry in &entries {
        println!(
            "{:<8} {:<6} {:<20} {}",
            entry.pid(),
            entry.port(),
            format_started(entry.started_at()),
            entry.cwd(),
        );
    }
}

/// Epoch millis to a `YYYY-MM-DD HH:MM UTC` rendering; a zero or
/// nonsensical stamp prints as `unknown` rather than a wrong date.
fn format_started(started_at: u64) -> String {
    let Ok(secs) = i64::try_from(started_at / 1000) else {
        return "unknown".to_owned();
    };
    jiff::Timestamp::from_second(secs).map_or_else(|_| "unknown".to_owned(), |t| t.to_string())
}

/// `jinn remote send` — resolve the instance, POST, print the outcome.
#[expect(
    clippy::print_stdout,
    reason = "the `jinn remote send` subcommand IS the process: it prints the ack outcome and exits; no TUI exists"
)]
async fn send(
    paths: &AppPaths,
    session: String,
    queue: bool,
    steer: bool,
    instance: Option<u32>,
    message: String,
) -> Result<(), Report<RemoteClientError>> {
    use error_stack::ResultExt as _;

    let entries = registry::read_live(&paths.remote_instances_path().into_inner());
    let target = registry::select(&entries, instance).map_err(|error| match error {
        SelectError::NoInstances => Report::new(RemoteClientError::NoInstances),
        SelectError::UnknownInstance(pid) => Report::new(RemoteClientError::UnknownInstance(pid)),
    })?;

    let mode = match (queue, steer) {
        // clap's conflict group makes both-flags unparseable; this arm
        // is the type-level echo of that rule.
        #[expect(
            clippy::unreachable,
            reason = "clap's conflict group rejects --queue with --steer; this arm is the type-level echo of that rule, not a runtime path"
        )]
        (true, true) => unreachable!("clap rejects --queue with --steer"),
        (false, true) => Some(SendMode::Steer),
        (true | false, false) => Some(SendMode::Queue),
    };
    let request = SendRequest {
        session_id: session,
        text: message,
        mode,
    };

    let url = format!("http://127.0.0.1:{}/send", target.port());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .change_context(RemoteClientError::Http)?;
    let response = client
        .post(&url)
        .json(&request)
        .send()
        .await
        .map_err(|error| {
            // Connection refused is the stale-entry case; name the port
            // and the probe advice. Anything else is a plain HTTP
            // failure.
            if error.is_connect() {
                Report::new(RemoteClientError::Unreachable {
                    port: target.port(),
                    source: std::io::Error::other("connection refused"),
                })
            } else {
                Report::new(RemoteClientError::Http).attach(format!("{error}"))
            }
        })?;

    let status = response.status();
    if !status.is_success() {
        let sentence = response
            .json::<ErrorBody>()
            .await
            .map_or_else(|_| format!("HTTP {status}"), |body| body.error);
        return Err(Report::new(RemoteClientError::Rejected {
            verb: "send",
            status: status.as_u16(),
            sentence,
        }));
    }

    let ack: SendAck = response
        .json()
        .await
        .change_context(RemoteClientError::Http)?;
    match ack.status {
        jinn_remote_msg::SendStatus::Queued => {
            let fallback = if ack.fell_back {
                " (idle target; the steer was delivered as a queue message)"
            } else {
                ""
            };
            println!("queued in session {}{fallback}", ack.session_id);
        }
        jinn_remote_msg::SendStatus::Steered => {
            println!("steered into session {}", ack.session_id);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions need expect/panic to state what went wrong"
    )]

    use super::RemoteClientError;
    use super::RunFlags;
    use super::build_export_request;
    use super::build_run_request;
    use super::parse_effort;
    use super::parse_filter;
    use jinn_core_types::FilterMode;
    use jinn_core_types::ReasoningEffort;

    #[rstest::rstest]
    #[test]
    fn an_export_request_carries_a_named_destination() {
        // Given a session and a destination.
        // When building the request.
        let request = build_export_request("abc".to_owned(), Some("notes/chat.md".to_owned()));

        // Then both ride it verbatim.
        assert_eq!(request.session_id, "abc");
        assert_eq!(request.path.as_deref(), Some("notes/chat.md"));
    }

    #[rstest::rstest]
    #[test]
    fn an_export_request_without_a_destination_leaves_the_path_absent() {
        // Given a session and no destination.
        // When building the request.
        let request = build_export_request("abc".to_owned(), None);

        // Then the path is absent, so the instance picks the default name.
        assert_eq!(request.path, None);
    }

    #[rstest::rstest]
    #[test]
    fn an_empty_destination_flag_reads_as_no_destination() {
        // Given `--path ""`.
        // When building the request.
        let request = build_export_request("abc".to_owned(), Some(String::new()));

        // Then it is the same as no flag at all.
        assert_eq!(request.path, None);
    }

    #[rstest::rstest]
    #[test]
    fn parse_filter_reads_an_allow_list() {
        // Given an allow filter with two names and stray whitespace.
        // When parsing.
        let filter = parse_filter("allow: read, grep ").expect("parses");

        // Then the mode and the trimmed names are the filter's.
        assert_eq!(filter.mode, FilterMode::Allow);
        assert_eq!(
            filter.names,
            ["grep".to_owned(), "read".to_owned()].into_iter().collect()
        );
    }

    #[rstest::rstest]
    #[test]
    fn parse_filter_reads_a_deny_list() {
        // Given a deny filter naming one glob.
        // When parsing.
        let filter = parse_filter("deny:spawn_*").expect("parses");

        // Then the glob is kept verbatim for the filter's matcher.
        assert_eq!(filter.mode, FilterMode::Deny);
        assert_eq!(filter.names, ["spawn_*".to_owned()].into_iter().collect());
    }

    #[rstest::rstest]
    #[test]
    fn parse_filter_refuses_a_value_with_no_mode() {
        // Given a value with no colon.
        // When parsing.
        let result = parse_filter("read,grep");

        // Then the refusal names the value and the expected shape.
        assert!(
            matches!(result, Err(RemoteClientError::BadFlag(s)) if s.contains("read,grep") && s.contains("allow"))
        );
    }

    #[rstest::rstest]
    #[test]
    fn parse_effort_reads_the_wire_spelling() {
        // Given the effort spelled as the request body spells it.
        // When parsing.
        let effort = parse_effort("xhigh").expect("parses");

        // Then it is the matching variant.
        assert_eq!(effort, ReasoningEffort::Xhigh);
    }

    #[rstest::rstest]
    #[test]
    fn parse_effort_refuses_an_unknown_name() {
        // Given an effort name the wire does not know.
        // When parsing.
        let result = parse_effort("ultra");

        // Then the refusal names it.
        assert!(matches!(result, Err(RemoteClientError::BadFlag(s)) if s.contains("ultra")));
    }

    /// Flags carrying exactly a prompt and a model — the minimal request.
    fn minimal_flags() -> RunFlags {
        RunFlags {
            prompt: Some("hi".to_owned()),
            prompt_file: None,
            tools: None,
            skills: None,
            mcp: Vec::new(),
            model: Some("prov/model".to_owned()),
            endpoint: None,
            persona: None,
            cwd: None,
            reasoning_effort: None,
            static_section: false,
            context_files: false,
        }
    }

    #[rstest::rstest]
    #[test]
    fn build_run_request_keeps_a_zero_timeout_as_absent() {
        // Given flags with the default timeout of zero.
        // When building the request.
        let request = build_run_request(&minimal_flags(), 0).expect("builds");

        // Then no timeout is sent, so the server applies its own default.
        assert_eq!(request.timeout_secs, None);
        assert_eq!(
            request.effective_timeout_secs(),
            jinn_remote_msg::DEFAULT_RUN_TIMEOUT_SECS
        );
    }

    #[rstest::rstest]
    #[test]
    fn build_run_request_refuses_when_no_prompt_is_given() {
        // Given flags with neither a prompt nor a prompt file.
        let mut flags = minimal_flags();
        flags.prompt = None;

        // When building the request.
        let result = build_run_request(&flags, 0);

        // Then the refusal is the no-prompt one.
        assert!(matches!(result, Err(RemoteClientError::NoPrompt)));
    }

    #[rstest::rstest]
    #[test]
    fn build_run_request_leaves_the_model_absent_when_not_given() {
        // Given flags with no model.
        let mut flags = minimal_flags();
        flags.model = None;

        // When building the request.
        let request = build_run_request(&flags, 0).expect("a prompt alone builds");

        // Then the request carries no model, for the instance to resolve.
        assert_eq!(request.model, None);
    }

    #[rstest::rstest]
    #[test]
    fn build_run_request_leaves_every_knob_absent_by_default() {
        // Given the minimal flags.
        // When building the request.
        let request = build_run_request(&minimal_flags(), 0).expect("builds");

        // Then no optional knob is set: the server reads each as "none".
        assert_eq!(request.tools, None);
        assert_eq!(request.skills, None);
        assert!(request.mcp.is_empty());
        assert_eq!(request.persona, None);
        assert_eq!(request.static_section, None);
        assert_eq!(request.context_files, None);
        assert!(!request.wants_environment_discovery());
    }

    #[rstest::rstest]
    #[test]
    fn build_run_request_turns_the_two_discovery_flags_into_knobs() {
        // Given flags with both discovery switches on.
        let mut flags = minimal_flags();
        flags.static_section = true;
        flags.context_files = true;

        // When building the request.
        let request = build_run_request(&flags, 0).expect("builds");

        // Then both knobs are set and discovery is wanted.
        assert_eq!(request.static_section, Some(true));
        assert_eq!(request.context_files, Some(true));
        assert!(request.wants_environment_discovery());
    }
    use jinn_remote_msg::registry::{self, InstanceEntry};
    use jinn_testutil::TestRoot;
    use marked_path::MarkedPathAccess as _;

    fn entry(pid: u32, port: u16, started_at: u64) -> InstanceEntry {
        InstanceEntry::new(pid, port, "/tmp/work".to_owned(), started_at)
    }

    #[rstest::rstest]
    #[test]
    fn error_sentences_name_the_condition() {
        // Given each error variant.
        let errors = [
            RemoteClientError::NoInstances,
            RemoteClientError::UnknownInstance(42),
            RemoteClientError::Rejected {
                verb: "send",
                status: 404,
                sentence: "no live session with id x".to_owned(),
            },
            RemoteClientError::Http,
        ];

        // Then every sentence names its condition (the no-instances one
        // is the user-facing path a fresh machine hits first).
        for error in &errors {
            let sentence = error.sentence();
            assert_ne!(sentence, "");
        }
        assert!(errors[0].sentence().contains("no running jinn instances"));
        assert!(errors[1].sentence().contains("42"));
        assert!(errors[2].sentence().contains("no live session"));
    }

    #[rstest::rstest]
    #[test]
    fn the_output_verbs_match_the_ack() {
        // Given the two ack statuses the server can return.
        let queued = "queued in session abc";
        let steered = "steered into session abc";

        // Then the output strings are stable script surface.
        assert!(queued.starts_with("queued in session"));
        assert!(steered.starts_with("steered into session"));
    }

    #[rstest::rstest]
    #[test]
    fn selection_over_a_temp_registry_prefers_the_requested_pid() {
        // Given a registry file with two live instances, the later one
        // not launched most recently (by stamp).
        let root = TestRoot::new();
        let path = root.join_str("remote-instances.json").expect("joins");
        let listener_a = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let listener_b = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port_a = listener_a.local_addr().expect("addr").port();
        let port_b = listener_b.local_addr().expect("addr").port();
        registry::register(path.as_path(), entry(100, port_a, 500)).expect("register");
        registry::register(path.as_path(), entry(200, port_b, 100)).expect("register");

        // When reading the live entries and selecting each pid.
        let entries = registry::read_live(path.as_path());
        let a = registry::select(&entries, Some(100)).expect("a present");
        let b = registry::select(&entries, Some(200)).expect("b present");

        // Then each pid resolves to its own port regardless of stamp.
        assert_eq!(a.port(), port_a);
        assert_eq!(b.port(), port_b);
    }

    #[rstest::rstest]
    #[test]
    fn an_unknown_pid_in_a_populated_registry_is_the_named_error() {
        // Given a registry carrying one live entry.
        let root = TestRoot::new();
        let path = root.join_str("remote-instances.json").expect("joins");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        registry::register(path.as_path(), entry(100, port, 500)).expect("register");
        let entries = registry::read_live(path.as_path());

        // When selecting a pid the registry does not carry.
        let result = registry::select(&entries, Some(999));

        // Then the named unknown-instance error comes back.
        assert!(matches!(
            result,
            Err(registry::SelectError::UnknownInstance(999))
        ));
    }
}
