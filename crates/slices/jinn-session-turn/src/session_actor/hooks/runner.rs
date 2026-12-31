//! Running one hook entry as a child process.
//!
//! The wire contract is the cross-tool one, so a script written for another
//! agent runs unchanged: one JSON object on stdin, the reply as a JSON
//! object on stdout, exit 2 to abort with stderr as the reason, exit 0 with
//! empty or non-JSON stdout to proceed. Any other exit, a signal, a spawn
//! failure, or the entry's timeout aborts the message, naming the cause.
//!
//! Behind [`HookRunner`], so the session actor's tests inject a spawner
//! whose reply they hold back — the hold is the behaviour under test.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::AsyncWriteExt as _;

#[cfg(test)]
use parking_lot::Mutex;

use jinn_common::process_isolation;
use jinn_core_types::SessionId;
use tokio_util::sync::CancellationToken;

use super::reply::{
    HookInput, HookInputSkill, HookLandRequest, HookReply, USER_PROMPT_SUBMIT_HOOK_EVENT,
};
use crate::session_actor::hooks::HooksConfigEntry;

/// How one hook entry ended.
#[derive(Debug, Clone, PartialEq)]
pub enum HookRun {
    /// The entry exited 0; its stdout is the reply.
    Replied(HookReply),
    /// The entry asked to stop the send (exit 2), for the reason carried.
    Abort(String),
    /// The entry could not run to a reply: any other exit, a signal, a
    /// spawn failure, a timeout, or a cancel. Carries the cause, for the
    /// error entry.
    Failed(String),
}

/// What a session has and may use, as its hooks read it: each capability
/// family as the catalog the session sees, and the part of it the session
/// permits.
///
/// One value for every session field of a hook's input: the snapshot a hold
/// takes when it opens fills this, the request carries it unchanged through
/// the run, and the wire fields are written from it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookSessionCapabilities {
    /// Every skill the session discovered.
    pub skills: Vec<HookInputSkill>,
    /// The names in `skills` the session's skill filter permits, in
    /// discovery order.
    pub enabled_skills: Vec<String>,
    /// The names in `enabled_skills` whose body is already pinned in the
    /// session, in the same order: naming one in `load_skills` loads nothing.
    pub loaded_skills: Vec<String>,
    /// Every tool the session's provider offers it, by name — the list its
    /// prompt offers — sorted case-insensitively.
    pub tools: Vec<String>,
    /// The names in `tools` the session's tool filter permits, in the same
    /// order.
    pub enabled_tools: Vec<String>,
    /// Every MCP server configured in `jinn.toml`, by name, sorted
    /// case-insensitively.
    pub mcp_servers: Vec<String>,
    /// The names in `mcp_servers` this session has enabled, in the same
    /// order.
    pub enabled_mcp_servers: Vec<String>,
}

/// The session-side facts one hook entry needs to run.
#[derive(Debug, Clone)]
pub struct HookRunRequest {
    /// The `[[hooks]]` entry to run.
    pub entry: HooksConfigEntry,
    /// The message's text as the earlier entries left it.
    pub prompt: String,
    /// The session the message is for.
    pub session_id: SessionId,
    /// The session's working directory — the child's cwd and an input field.
    pub cwd: String,
    /// What the session has and may use, as it stood when the hold opened.
    pub capabilities: HookSessionCapabilities,
    /// This instance's remote port, exported as `JINN_PORT` once bound.
    pub remote_port: Option<u16>,
}

impl HookRunRequest {
    /// The JSON object the child receives on stdin.
    #[must_use]
    pub fn stdin_json(&self) -> String {
        let HookSessionCapabilities {
            skills,
            enabled_skills,
            loaded_skills,
            tools,
            enabled_tools,
            mcp_servers,
            enabled_mcp_servers,
        } = &self.capabilities;
        let input = HookInput {
            hook_event_name: USER_PROMPT_SUBMIT_HOOK_EVENT,
            prompt: &self.prompt,
            session_id: &self.session_id.to_string(),
            cwd: &self.cwd,
            skills: skills.clone(),
            enabled_skills: enabled_skills.clone(),
            loaded_skills: loaded_skills.clone(),
            tools: tools.clone(),
            enabled_tools: enabled_tools.clone(),
            mcp_servers: mcp_servers.clone(),
            enabled_mcp_servers: enabled_mcp_servers.clone(),
        };
        serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_owned())
    }
}

/// Runs hook entries.
///
/// Production spawns a child process per entry ([`ProcessHookRunner`]);
/// tests substitute a spawner they control. The future resolves when the
/// entry has replied, failed, or been cancelled through the token.
pub trait HookRunner: Send + Sync + 'static {
    /// Runs one entry to its end.
    fn run(
        &self,
        request: HookRunRequest,
        cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = HookRun> + Send + '_>>;
}

/// The production runner: each entry is a child process, the way the `bash`
/// tool runs a command.
pub struct ProcessHookRunner {
    shell: String,
}

impl ProcessHookRunner {
    /// A runner that runs every entry through `shell` with `-c`.
    #[must_use]
    pub fn new(shell: String) -> Self {
        Self { shell }
    }
}

impl HookRunner for ProcessHookRunner {
    fn run(
        &self,
        request: HookRunRequest,
        cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = HookRun> + Send + '_>> {
        Box::pin(run_child(
            self.shell.clone(),
            request,
            cancel,
            DEFAULT_STDERR_LIMIT,
        ))
    }
}

/// The most stderr kept for an abort reason, so a chatty failure does not
/// fill the error entry.
const DEFAULT_STDERR_LIMIT: usize = 8 * 1024;

/// The exit code that means "abort, with stderr as the reason".
pub const ABORT_EXIT_CODE: i32 = 2;

/// Spawns the child, feeds it stdin, and reads its end.
async fn run_child(
    shell: String,
    request: HookRunRequest,
    cancel: CancellationToken,
    stderr_limit: usize,
) -> HookRun {
    let entry = request.entry.clone();
    let mut command = std::process::Command::new(&shell);
    command
        .arg("-c")
        .arg(&entry.command)
        .current_dir(Path::new(&request.cwd))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("JINN_SESSION_ID", request.session_id.to_string());
    match request.remote_port {
        Some(port) => {
            command.env("JINN_PORT", port.to_string());
        }
        None => {
            command.env_remove("JINN_PORT");
        }
    }
    // Same isolation as the bash tool: the child leads its own session, so
    // a cancel kills it and every descendant it spawned.
    process_isolation::isolate(&mut command);

    let mut child = match tokio::process::Command::from(command).spawn() {
        Ok(child) => KillOnDrop::new(child),
        Err(error) => {
            return HookRun::Failed(format!("failed to spawn hook: {error}"));
        }
    };
    tracing::debug!(
        command = %entry.command,
        session_id = %request.session_id,
        pid = child.id(),
        "message hook: child spawned"
    );

    // From here the guard kills the whole tree on every early return — a
    // timeout or a cancel drops this future, and the guard with it — until
    // the child has been waited on and the guard is disarmed below.
    //
    // Feed stdin and close it, so a hook reading to EOF finishes.
    if let Some(mut stdin) = child.stdin.take() {
        let payload = request.stdin_json();
        if let Err(error) = stdin.write_all(payload.as_bytes()).await {
            tracing::debug!(
                error = %error,
                "message hook: stdin closed before the payload was written"
            );
        }
    }

    let (stdout, stderr, status) = {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let wait = child.wait();
        tokio::join!(
            read_limited(stdout, usize::MAX),
            read_limited(stderr, stderr_limit),
            wait
        )
    };
    // The child has exited and been reaped: nothing is left to kill.
    child.disarm();

    if cancel.is_cancelled() {
        return HookRun::Failed("hook cancelled".to_owned());
    }
    let status = match status {
        Ok(status) => status,
        Err(error) => return HookRun::Failed(format!("hook could not be reaped: {error}")),
    };
    tracing::debug!(
        command = %entry.command,
        session_id = %request.session_id,
        status = ?status,
        "message hook: child exited"
    );
    if let Some(signal) = signal_of(status) {
        return HookRun::Failed(format!("hook killed by signal {signal}"));
    }
    match status.code() {
        Some(ABORT_EXIT_CODE) => HookRun::Abort(reason_from_stderr(&stderr)),
        Some(0) => HookRun::Replied(super::reply::parse_reply(&stdout)),
        Some(code) => HookRun::Failed(format!(
            "hook exited with code {code}: {}",
            reason_from_stderr(&stderr)
        )),
        None => HookRun::Failed("hook exited without a status".to_owned()),
    }
}

/// A child that is killed, with its whole process tree, when dropped
/// while armed — the same guard the `bash` tool wraps its children in.
struct KillOnDrop {
    child: tokio::process::Child,
    armed: bool,
}

impl KillOnDrop {
    fn new(child: tokio::process::Child) -> Self {
        Self { child, armed: true }
    }

    /// Stops the drop from killing: the child has already exited.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.armed {
            jinn_common::process_kill::kill_process_tree(&mut self.child);
        }
    }
}

impl std::ops::Deref for KillOnDrop {
    type Target = tokio::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.child
    }
}

impl std::ops::DerefMut for KillOnDrop {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.child
    }
}

/// Reads a pipe to EOF, keeping at most `limit` bytes.
async fn read_limited<R>(pipe: Option<R>, limit: usize) -> String
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt as _;

    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut kept = Vec::new();
    let mut buf = vec![0u8; 8192];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = limit.saturating_sub(kept.len());
                kept.extend_from_slice(buf.get(..n.min(room)).unwrap_or(&[]));
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// The signal that ended a child, when one did.
fn signal_of(status: std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal()
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

/// The first line of a hook's stderr, or a default sentence.
fn reason_from_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("a hook stopped this message")
        .to_owned()
}

/// What a run's entries asked jinn to do, as every reply left it.
///
/// The accumulate-everything shape of [`run_entries`]' result: the final
/// text, every skill any entry named (repeats included), whether any entry
/// asked to pin the message, and every entry any asked to land, in the
/// order the replies named them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookRunOutcome {
    /// The message's text as the replies left it.
    pub text: String,
    /// Every skill any entry asked to load, in order, repeats included:
    /// whether a name is still worth loading is settled when the settle
    /// applies them, against the session as it is then.
    pub load_skills: Vec<String>,
    /// Whether any entry asked to pin the message.
    pub pin: bool,
    /// Every entry any entry asked to land, in the order named.
    pub land: Vec<HookLandRequest>,
}

/// Runs every entry in array order, stopping at the first abort or failure.
///
/// Later entries see the `prompt` as the earlier replies left it, and every
/// entry sees the same `capabilities` — the snapshot taken when the hold
/// opened. Everything the replies asked for accumulates into one
/// [`HookRunOutcome`]: a `pin` from any entry pins, and the landed entries
/// keep their reply order.
///
/// # Errors
///
/// Returns the reason when an entry aborts (exit 2, or `continue: false`),
/// fails (any other exit, a signal, a spawn failure, the timeout), or the
/// run is cancelled.
pub async fn run_entries(
    runner: &dyn HookRunner,
    entries: &[HooksConfigEntry],
    prompt: &str,
    session_id: &SessionId,
    cwd: &str,
    capabilities: HookSessionCapabilities,
    remote_port: Option<u16>,
    cancel: &CancellationToken,
) -> Result<HookRunOutcome, String> {
    let mut outcome = HookRunOutcome {
        text: prompt.to_owned(),
        ..HookRunOutcome::default()
    };
    for entry in entries {
        if cancel.is_cancelled() {
            return Err("hook cancelled".to_owned());
        }
        let request = HookRunRequest {
            entry: entry.clone(),
            prompt: outcome.text.clone(),
            session_id: session_id.clone(),
            cwd: cwd.to_owned(),
            capabilities: capabilities.clone(),
            remote_port,
        };
        let run = with_timeout(
            runner.run(request, cancel.clone()),
            entry.timeout_secs,
            cancel,
        )
        .await;
        match run {
            HookRun::Replied(reply) => {
                let outcome = &mut outcome;
                match super::reply::apply_reply(&reply, &outcome.text) {
                    super::reply::HookOutcome::Proceed {
                        text: new_text,
                        load_skills: new_skills,
                        pin,
                        land,
                    } => {
                        tracing::debug!(
                            command = %entry.command,
                            replaced = new_text != outcome.text,
                            skills = new_skills.len(),
                            pin,
                            landed = land.len(),
                            "message hook: reply applied"
                        );
                        outcome.text = new_text;
                        outcome.load_skills.extend(new_skills);
                        outcome.pin |= pin;
                        outcome.land.extend(land);
                    }
                    super::reply::HookOutcome::Abort(reason) => return Err(reason),
                }
            }
            HookRun::Abort(reason) => return Err(reason),
            HookRun::Failed(cause) => return Err(cause),
        }
    }
    Ok(outcome)
}

/// Awaits a run under the entry's timeout; `0` disables it.
async fn with_timeout(
    run: std::pin::Pin<Box<dyn std::future::Future<Output = HookRun> + Send + '_>>,
    timeout_secs: u64,
    cancel: &CancellationToken,
) -> HookRun {
    let timed = async {
        if timeout_secs == 0 {
            run.await
        } else {
            match tokio::time::timeout(Duration::from_secs(timeout_secs), run).await {
                Ok(run) => run,
                Err(_) => HookRun::Failed(format!("hook timed out after {timeout_secs}s")),
            }
        }
    };
    tokio::select! {
        run = timed => run,
        () = cancel.cancelled() => HookRun::Failed("hook cancelled".to_owned()),
    }
}

/// A shared handle to the runner, as the actor holds it.
pub type SharedHookRunner = Arc<dyn HookRunner>;

/// A runner for tests: every run is parked on a oneshot the test resolves,
/// so a hold stays open for as long as the test needs and the request the
/// hook saw can be read back.
#[cfg(test)]
pub struct RecordingHookRunner {
    /// Every run, in arrival order, with the sender that resolves it.
    runs: Mutex<
        Vec<(
            HookRunRequest,
            Option<tokio::sync::oneshot::Sender<HookRun>>,
        )>,
    >,
}

#[cfg(test)]
impl Default for RecordingHookRunner {
    fn default() -> Self {
        Self {
            runs: Mutex::new(Vec::new()),
        }
    }
}

#[cfg(test)]
impl RecordingHookRunner {
    /// The requests every run has received, in order.
    pub fn requests(&self) -> Vec<HookRunRequest> {
        self.runs.lock().iter().map(|(r, _)| r.clone()).collect()
    }

    /// Waits for the `n`-th run to arrive, then resolves it with `run`.
    pub async fn answer(&self, n: usize, run: HookRun) {
        loop {
            let sender = {
                let mut runs = self.runs.lock();
                match runs.get_mut(n) {
                    Some((_, sender @ Some(_))) => sender.take(),
                    _ => None,
                }
            };
            if let Some(sender) = sender {
                let _ = sender.send(run);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    /// Waits for the `n`-th run to arrive and returns its request.
    pub async fn request(&self, n: usize) -> HookRunRequest {
        loop {
            let got = self.runs.lock().get(n).map(|(r, _)| r.clone());
            if let Some(got) = got {
                return got;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    }

    /// How many runs have arrived.
    pub fn arrived(&self) -> usize {
        self.runs.lock().len()
    }
}

#[cfg(test)]
impl HookRunner for RecordingHookRunner {
    fn run(
        &self,
        request: HookRunRequest,
        _cancel: CancellationToken,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = HookRun> + Send + '_>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.runs.lock().push((request, Some(tx)));
        Box::pin(async move {
            match rx.await {
                Ok(run) => run,
                Err(_) => HookRun::Failed("hook cancelled".to_owned()),
            }
        })
    }
}

#[cfg(test)]
mod process_tests {
    //! The production runner against real child processes.
    //!
    //! Every test runs `ProcessHookRunner` through the shell, so the exit
    //! codes, the stdin contract, the timeout, and the environment are the
    //! ones a user's script meets.

    #![allow(
        clippy::expect_used,
        clippy::indexing_slicing,
        clippy::panic,
        reason = "test code"
    )]

    use super::*;
    use jinn_core_types::SessionId;

    /// A scratch directory a hook child can run in, as the string a
    /// request takes. The caller keeps the returned `TestRoot` alive
    /// until the child has been spawned: the directory is the child's
    /// cwd, and `Command::current_dir` needs it on disk at spawn.
    fn scratch_cwd() -> (jinn_testutil::TestRoot, String) {
        use jinn_testutil::MarkedPathAccess as _;
        let root = jinn_testutil::TestRoot::new();
        let path = root.path().as_path().to_string_lossy().into_owned();
        (root, path)
    }

    /// A request with no skills, running in `cwd`, bound to no port.
    fn request(command: &str, timeout_secs: u64, cwd: &str) -> HookRunRequest {
        HookRunRequest {
            entry: HooksConfigEntry {
                command: command.to_owned(),
                timeout_secs,
            },
            prompt: "review this".to_owned(),
            session_id: SessionId::new(),
            cwd: cwd.to_owned(),
            capabilities: HookSessionCapabilities::default(),
            remote_port: None,
        }
    }

    async fn run(command: &str, timeout_secs: u64) -> HookRun {
        let (_cwd_root, cwd) = scratch_cwd();
        ProcessHookRunner::new("sh".to_owned())
            .run(
                request(command, timeout_secs, &cwd),
                CancellationToken::new(),
            )
            .await
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_child_that_exits_zero_with_json_stdout_is_the_reply() {
        // When the hook prints a reply and exits 0.
        let outcome = run(r#"printf '{"replace_text":"rewritten"}'"#, 0).await;

        // Then the reply is parsed from its stdout.
        assert!(matches!(
            outcome,
            HookRun::Replied(reply) if reply.replace_text.as_deref() == Some("rewritten")
        ));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_child_that_exits_two_aborts_with_its_stderr() {
        // When the hook exits 2 with a reason on stderr.
        let outcome = run(r#"echo 'not here' >&2; exit 2"#, 0).await;

        // Then the run aborts, carrying that reason.
        assert_eq!(outcome, HookRun::Abort("not here".to_owned()));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_child_that_exits_with_any_other_code_fails_naming_it() {
        // When the hook exits 1.
        let outcome = run("exit 1", 0).await;

        // Then the run fails, and the cause names the code.
        assert!(matches!(outcome, HookRun::Failed(cause) if cause.contains("code 1")));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_child_that_outlives_its_timeout_fails_naming_it() {
        // Given a hook that sleeps past its entry's timeout, in a cwd
        // that exists for as long as the child runs.
        let runner = ProcessHookRunner::new("sh".to_owned());
        let (_cwd_root, cwd) = scratch_cwd();
        let entries = vec![HooksConfigEntry {
            command: "sleep 5".to_owned(),
            timeout_secs: 1,
        }];

        // When the entries run.
        let started = std::time::Instant::now();
        let outcome = run_entries(
            &runner,
            &entries,
            "review this",
            &SessionId::new(),
            &cwd,
            HookSessionCapabilities::default(),
            None,
            &CancellationToken::new(),
        )
        .await;

        // Then the run fails, naming the timeout, well before the sleep
        // would have ended.
        assert!(matches!(outcome, Err(reason) if reason.contains("timed out after 1s")));
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_command_that_cannot_be_spawned_fails_naming_it() {
        // When the hook's shell does not exist.
        let (_cwd_root, cwd) = scratch_cwd();
        let outcome = ProcessHookRunner::new("/no/such/shell".to_owned())
            .run(request("true", 0, &cwd), CancellationToken::new())
            .await;

        // Then the run fails, naming the spawn.
        assert!(
            matches!(outcome, HookRun::Failed(cause) if cause.contains("failed to spawn hook"))
        );
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_child_receives_the_input_on_stdin() {
        // When the hook answers with a reply whose text is the input it
        // read, quoted as a JSON string.
        let outcome = run(
            r#"input="$(cat)"; printf '{\"replace_text\":\"%s\"}' "$(printf '%s' "$input" | tr -d '\"\n')" "#,
            0,
        )
        .await;

        // Then what it read carries the prompt and the event name.
        let HookRun::Replied(reply) = outcome else {
            panic!("expected a reply");
        };
        let text = reply.replace_text.expect("the echoed input");
        assert!(text.contains("review this"), "{text}");
        assert!(text.contains("UserPromptSubmit"), "{text}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn the_child_runs_in_the_session_cwd_with_jinn_session_id_exported() {
        // Given a cwd the hook echoes back, and the session id it reads
        // from its environment. The cwd is a test root, so the directory
        // exists for the child and is removed when the test ends.
        use jinn_testutil::MarkedPathAccess as _;
        let cwd = jinn_testutil::TestRoot::new();
        let session_id = SessionId::new();
        let mut request = request(
            r#"printf '{\"replace_text\":\"%s %s\"}' "$(pwd)" "$JINN_SESSION_ID""#,
            0,
            "",
        );
        request.session_id = session_id.clone();
        request.cwd = cwd.path().as_path().to_string_lossy().into_owned();

        // When the hook runs.
        let outcome = ProcessHookRunner::new("sh".to_owned())
            .run(request, CancellationToken::new())
            .await;

        // Then its reply names the cwd it ran in and the session id it
        // was exported.
        let HookRun::Replied(reply) = outcome else {
            panic!("expected a reply");
        };
        let text = reply.replace_text.expect("the echoed facts");
        let expected_cwd = cwd.path().as_path().to_string_lossy().into_owned();
        assert!(text.contains(&expected_cwd), "{text}");
        assert!(text.ends_with(&session_id.to_string()), "{text}");
    }

    #[rstest::rstest]
    #[tokio::test]
    async fn a_cancelled_run_fails_naming_it() {
        // Given a hook that sleeps, and a token cancelled before it runs.
        let cancel = CancellationToken::new();
        cancel.cancel();

        // When the run starts.
        let (_cwd_root, cwd) = scratch_cwd();
        let outcome = ProcessHookRunner::new("sh".to_owned())
            .run(request("sleep 5", 0, &cwd), cancel)
            .await;

        // Then it fails as cancelled, without waiting for the sleep.
        let started = std::time::Instant::now();
        assert!(matches!(outcome, HookRun::Failed(cause) if cause == "hook cancelled"));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
