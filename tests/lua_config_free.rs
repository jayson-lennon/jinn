//! Integration tests for `jinn lua` — the config-free contract.
//!
//! Runs the real binary against an isolated path root (every jinn base
//! directory rebound under one temp directory via `JINN_PATHS_ROOT`) with
//! **no config, no session store, and no running instance**, and asserts
//! the subcommand family works:
//!
//! - `jinn lua version` prints the jinn and vendored Lua versions.
//! - `jinn lua run` executes a script, passes post-`--` argv through
//!   `jinn.args`, and lands the script's exit code on the process.
//! - `jinn lua check` accepts a valid script (exit 0) and rejects a
//!   broken one with a line-positioned diagnostic (exit non-zero).
//! - `jinn lua --eval` evaluates one expression and prints its result.
//! - The shipped `load-jinn-usage` hook script makes no decision call once
//!   the session already holds the skill.
//!
//! The `XDG_*` variables stay set for Linux parity, mirroring
//! `tests/install_cli.rs`: `dirs` reads them there and `JINN_PATHS_ROOT`
//! wins over both, so one code path covers every platform.
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "integration test: fixture failures are the test's failure channel; CARGO_BIN_EXE and std::fs plumbing are the test harness itself"
)]

use marked_path::MarkedPathAccess as _;

/// Joins a relative script name onto the typed work path.
fn join_work(
    work: &marked_path::MarkedPathBuf<marked_path::Absolute>,
    name: &str,
) -> marked_path::MarkedPathBuf<marked_path::Absolute> {
    work.join_relative(
        &marked_path::MarkedPathBuf::<marked_path::Relative>::new(name)
            .expect("relative script name")
            .as_marked_path(),
    )
}

/// Resolves the built `jinn` binary for integration tests.
fn jinn_bin() -> std::path::PathBuf {
    std::env::var_os("CARGO_BIN_EXE_jinn")
        .map(std::path::PathBuf::from)
        .expect("CARGO_BIN_EXE_jinn not set — integration test must run via cargo test")
}

/// Runs `jinn lua …` with every path base rebound under a temp root and
/// the process cwd pinned to `work` (where the test writes its scripts).
fn run_lua(bin: &std::path::Path, work: &std::path::Path, args: &[&str]) -> std::process::Output {
    use marked_path::MarkedPathAccess as _;

    let dir = jinn_testutil::tempdir();
    let root = dir.path.as_path();
    let config = root.join("config");
    let data = root.join("data");
    std::fs::create_dir_all(&config).expect("create config dir");
    std::fs::create_dir_all(&data).expect("create data dir");

    let mut command = std::process::Command::new(bin);
    command
        .env("JINN_PATHS_ROOT", root)
        .env("XDG_CONFIG_HOME", config.as_path())
        .env("XDG_DATA_HOME", data.as_path())
        .current_dir(work)
        .args(args);
    command.output().expect("run jinn lua")
}

/// A temp directory standing in for the caller's project cwd.
///
/// Returns the owned temp root (kept alive for the test's duration) and the
/// typed absolute work path.
fn work_dir() -> (
    jinn_testutil::JinnTempDir,
    marked_path::MarkedPathBuf<marked_path::Absolute>,
) {
    use marked_path::MarkedPathAccess as _;
    let dir = jinn_testutil::tempdir();
    let work = dir.path.join_relative(
        &marked_path::MarkedPathBuf::<marked_path::Relative>::new("work")
            .expect("relative name")
            .as_marked_path(),
    );
    std::fs::create_dir_all(work.as_path()).expect("create work dir");
    (dir, work)
}

#[rstest::rstest]
#[test]
fn version_prints_jinn_and_lua_with_no_config_present() {
    // Given the real binary and a path root carrying no jinn.toml.
    let (_guard, work) = work_dir();
    let bin = jinn_bin();

    // When running `jinn lua version`.
    let output = run_lua(bin.as_path(), work.as_path(), &["lua", "version"]);

    // Then it succeeds and names both jinn and Lua.
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("jinn "), "got {stdout}");
    assert!(stdout.contains("Lua"), "got {stdout}");
}

#[rstest::rstest]
#[test]
fn run_executes_a_script_and_lands_its_exit_code() {
    // Given a script that exits 3 via an integer chunk return.
    let (guard, work) = work_dir();
    std::fs::write(join_work(&work, "code3.lua"), "return 3").expect("write script");
    let bin = jinn_bin();

    // When running it.
    let output = run_lua(bin.as_path(), work.as_path(), &["lua", "run", "code3.lua"]);

    // Then the process exits with the script's code.
    let code = output.status.code().expect("exited with a code");
    assert_eq!(
        code,
        3,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
}

/// A listener that serves the same bytes for any request and answers 200.
/// Returns the port it bound. mockito cannot serve a body it cannot
/// compare as text, and the point here is bytes that are not text.
fn png_server(body: &'static [u8]) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("png server binds");
    let port = listener.local_addr().expect("png server addr").port();
    std::thread::spawn(move || {
        use std::io::{Read as _, Write as _};

        for stream in listener.incoming() {
            let Ok(mut stream) = stream else {
                return;
            };
            // Drain the request head so the client is not reset mid-send.
            let mut chunk = [0u8; 4096];
            let _ = stream.read(&mut chunk);
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: image/png\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let mut reply = head.into_bytes();
            reply.extend_from_slice(body);
            let _ = stream.write_all(&reply);
        }
    });
    port
}

#[rstest::rstest]
#[test]
fn a_downloaded_image_reaches_the_disk_byte_for_byte() {
    // Given a server answering every request with a PNG signature — the
    // `89` is the byte a lossy conversion used to turn into `EF BF BD`.
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    let port = png_server(PNG);
    let (_guard, work) = work_dir();
    std::fs::write(
        join_work(&work, "download.lua"),
        r#"
local res = jinn.http.request{ url = "http://127.0.0.1:PORT/image.png" }
if res.status ~= 200 then jinn.stdio.eprint("status " .. res.status) return 1 end
local f = assert(io.open(jinn.args[1], "wb"))
f:write(res.body)
f:close()
return 0
"#
        .replace("PORT", &port.to_string()),
    )
    .expect("write script");
    let bin = jinn_bin();

    // When the script fetches the image and writes the body to disk.
    let output = run_lua(
        bin.as_path(),
        work.as_path(),
        &["lua", "run", "download.lua", "--", "out.png"],
    );

    // Then the file on disk is the bytes the server sent, nothing else.
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let on_disk = std::fs::read(join_work(&work, "out.png")).expect("the script wrote the file");
    assert_eq!(on_disk, PNG);
}

#[rstest::rstest]
#[test]
fn eval_writes_a_non_utf8_string_result_as_its_bytes() {
    // Given an eval that returns a string holding a byte that is not UTF-8.
    let (_guard, work) = work_dir();
    let bin = jinn_bin();

    // When evaluating it.
    let output = run_lua(
        bin.as_path(),
        work.as_path(),
        &["lua", "--eval", "return \"\\255\""],
    );

    // Then stdout is that byte followed by the newline, not a replacement character.
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"\xff\n");
}

#[rstest::rstest]
#[test]
fn run_passes_post_separator_argv_through_jinn_args() {
    // Given a script that succeeds only if jinn.args carries the probe.
    let (guard, work) = work_dir();
    std::fs::write(
        join_work(&work, "args.lua"),
        "assert(jinn.args[1] == 'probe-arg', 'args missing') return 0",
    )
    .expect("write script");
    let bin = jinn_bin();

    // When running it with an argv entry after `--`.
    let output = run_lua(
        bin.as_path(),
        work.as_path(),
        &["lua", "run", "args.lua", "--", "probe-arg"],
    );

    // Then it exits zero.
    let code = output.status.code().expect("exited with a code");
    assert_eq!(
        code,
        0,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
}

#[rstest::rstest]
#[test]
fn run_of_a_runtime_error_exits_one_with_a_sentence() {
    // Given a script that raises at runtime.
    let (guard, work) = work_dir();
    std::fs::write(join_work(&work, "boom.lua"), "error('integration failure')")
        .expect("write script");
    let bin = jinn_bin();

    // When running it.
    let output = run_lua(bin.as_path(), work.as_path(), &["lua", "run", "boom.lua"]);

    // Then the process exits 1 and stderr names the failure.
    let code = output.status.code().expect("exited with a code");
    assert_eq!(code, 1);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("integration failure"), "got {stderr}");
    drop(guard);
}

#[rstest::rstest]
#[test]
fn check_accepts_a_valid_script_and_rejects_a_broken_one() {
    // Given one valid script and one with a syntax error.
    let (guard, work) = work_dir();
    std::fs::write(join_work(&work, "good.lua"), "return 1").expect("write good");
    std::fs::write(join_work(&work, "bad.lua"), "local x = = 1").expect("write bad");
    let bin = jinn_bin();

    // When checking the valid one.
    let good = run_lua(bin.as_path(), work.as_path(), &["lua", "check", "good.lua"]);

    // Then it exits zero.
    assert!(
        good.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&good.stderr)
    );

    // When checking the broken one.
    let bad = run_lua(bin.as_path(), work.as_path(), &["lua", "check", "bad.lua"]);

    // Then it exits non-zero with a positioned diagnostic.
    assert!(!bad.status.success());
    let stdout = String::from_utf8_lossy(&bad.stdout);
    assert!(stdout.contains("bad.lua"), "got {stdout}");
    assert!(stdout.contains(":1:"), "got {stdout}");
    drop(guard);
}

#[rstest::rstest]
#[test]
fn eval_prints_the_expression_result() {
    // Given the real binary and no config.
    let (_guard, work) = work_dir();
    let bin = jinn_bin();

    // When evaluating an expression (tostring so the chunk returns a
    // string — an integer return would map to that exit code instead).
    let output = run_lua(
        bin.as_path(),
        work.as_path(),
        &["lua", "--eval", "return tostring(41 + 1)"],
    );

    // Then the result prints and the process succeeds.
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("42"), "got {stdout}");
}

#[rstest::rstest]
#[test]
fn run_refuses_a_script_path_without_the_lua_extension() {
    // Given a valid script stored under a `.luau` name.
    let (_guard, work) = work_dir();
    std::fs::write(join_work(&work, "old.luau"), "return 0").expect("write script");
    let bin = jinn_bin();

    // When running it.
    let output = run_lua(bin.as_path(), work.as_path(), &["lua", "run", "old.luau"]);

    // Then the harness refuses it with exit 2, naming the expected extension.
    assert_eq!(
        output.status.code().expect("exited with a code"),
        2,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("`.lua`"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[rstest::rstest]
#[test]
fn check_refuses_a_script_path_without_the_lua_extension() {
    // Given a valid script stored under a `.txt` name.
    let (_guard, work) = work_dir();
    std::fs::write(join_work(&work, "notes.txt"), "return 0").expect("write script");
    let bin = jinn_bin();

    // When syntax-checking it.
    let output = run_lua(
        bin.as_path(),
        work.as_path(),
        &["lua", "check", "notes.txt"],
    );

    // Then the harness refuses it with exit 2.
    assert_eq!(
        output.status.code().expect("exited with a code"),
        2,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[rstest::rstest]
#[test]
fn the_luau_subcommand_is_not_recognized() {
    // Given the real binary and no config.
    let (_guard, work) = work_dir();
    let bin = jinn_bin();

    // When invoking `jinn luau`.
    let output = run_lua(bin.as_path(), work.as_path(), &["luau", "version"]);

    // Then clap rejects it as an unrecognized subcommand.
    assert!(
        !output.status.success(),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unrecognized subcommand"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[rstest::rstest]
#[test]
fn a_script_runs_the_standard_io_and_os_libraries() {
    // Given a script that flushes stdout, appends to a file through `io`,
    // renames it through `os`, and reads an environment variable.
    let (guard, work) = work_dir();
    std::fs::write(
        join_work(&work, "stdlib.lua"),
        r#"io.stdout:flush()
local f = assert(io.open("log.txt", "a"))
f:write("line\n")
f:close()
assert(os.rename("log.txt", "moved.txt"))
assert(jinn.fs.read("moved.txt") == "line\n")
assert(os.getenv("JINN_LUA_PROBE") == "set")
return 0
"#,
    )
    .expect("write script");
    let bin = jinn_bin();

    // When running it with the probe variable set.
    let mut command = std::process::Command::new(bin.as_path());
    let output = command
        .env("JINN_LUA_PROBE", "set")
        .current_dir(work.as_path())
        .args(["lua", "run", "stdlib.lua"])
        .output()
        .expect("run jinn lua");

    // Then it exits zero: every standard call exists and works.
    assert_eq!(
        output.status.code().expect("exited with a code"),
        0,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
}

#[rstest::rstest]
#[test]
fn a_runaway_loop_dies_at_the_timeout_with_the_gnu_code() {
    // Given an infinite-loop script and a one-second budget.
    let (guard, work) = work_dir();
    std::fs::write(join_work(&work, "spin.lua"), "while true do end").expect("write script");
    let bin = jinn_bin();

    // When running it under --timeout 1.
    let output = run_lua(
        bin.as_path(),
        work.as_path(),
        &["lua", "--timeout", "1", "run", "spin.lua"],
    );

    // Then the process exits 124 (the GNU timeout convention).
    let code = output.status.code().expect("exited with a code");
    assert_eq!(
        code,
        124,
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(guard);
}

// ---------------------------------------------------------------------------
// The shipped hook script
// ---------------------------------------------------------------------------

/// The shipped `load-jinn-usage.lua`, as a path the real binary can run.
/// The script is compiled into the binary too, but `jinn lua run` takes a
/// file, and the source tree's copy is the one under test.
fn shipped_hook_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("res/hooks/load-jinn-usage.lua")
}

/// One JSON array of strings.
fn json_strings(names: &[&str]) -> String {
    let items: Vec<String> = names
        .iter()
        .map(|name| serde_json::to_string(name).expect("a string serializes"))
        .collect();
    format!("[{}]", items.join(","))
}

/// The input jinn writes to a `user_prompt_submit` child's stdin: every
/// field present, `jinn-usage` enabled, and `loaded` already in the session.
fn hook_input(prompt: &str, loaded: &[&str]) -> String {
    format!(
        concat!(
            "{{\"hook_event_name\":\"UserPromptSubmit\",\"prompt\":{prompt},",
            "\"session_id\":\"\",\"cwd\":\"/nowhere\",",
            "\"skills\":[{{\"name\":\"jinn-usage\",\"description\":\"The manual.\"}}],",
            "\"enabled_skills\":[\"jinn-usage\"],\"loaded_skills\":{loaded},",
            "\"tools\":[],\"enabled_tools\":[],\"mcp_servers\":[],\"enabled_mcp_servers\":[]}}"
        ),
        prompt = serde_json::to_string(prompt).expect("a string serializes"),
        loaded = json_strings(loaded),
    )
}

/// Runs the shipped hook through the real binary with `input` on its stdin
/// and `JINN_PORT` pointed at the mock, so a decision call lands there.
fn run_shipped_hook(work: &std::path::Path, input: &str, port: u16) -> std::process::Output {
    use std::io::Write as _;

    let mut command = std::process::Command::new(jinn_bin());
    command
        .env("JINN_PATHS_ROOT", work)
        .env("XDG_CONFIG_HOME", work)
        .env("XDG_DATA_HOME", work)
        .env("JINN_PORT", port.to_string())
        .current_dir(work)
        .args(["lua", "run"])
        .arg(shipped_hook_path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn().expect("spawn jinn");
    child
        .stdin
        .take()
        .expect("a piped stdin")
        .write_all(input.as_bytes())
        .expect("write the hook's input");
    child.wait_with_output().expect("the hook exits")
}

/// A project copy of the `jinn-usage` skill under `work`, where the hook's
/// walk finds it first: without a skill file the hook exits before it would
/// ask anything, and reading the real home directory would tie the test to
/// the machine it runs on.
fn seed_skill_file(work: &std::path::Path) {
    let dir = work.join(".agents/skills/jinn-usage");
    std::fs::create_dir_all(&dir).expect("create the skill dir");
    std::fs::write(dir.join("SKILL.md"), "---\nname: jinn-usage\n---\nbody\n")
        .expect("write the skill file");
}

/// A `/decide` endpoint answering `noul` with high confidence, expected
/// `hits` times: a session that already holds the skill must never reach
/// it, so the first test passes `0`.
async fn confident_decide(server: &mut mockito::Server, hits: usize) -> mockito::Mock {
    server
        .mock("POST", "/decide")
        .with_status(200)
        .with_body(r#"{"answers":{"needs_skill":{"type":"noul","noul":0.99}}}"#)
        .expect(hits)
        .create_async()
        .await
}

#[rstest::rstest]
#[tokio::test]
async fn the_shipped_hook_makes_no_decision_call_once_the_skill_is_loaded() {
    // Given a session that already holds `jinn-usage`, a prompt that
    // matches the term list, and a `/decide` that must never be asked.
    let mut server = mockito::Server::new_async().await;
    let decide = confident_decide(&mut server, 0).await;
    let (_guard, work) = work_dir();
    seed_skill_file(work.as_path());
    let input = hook_input("what is the jinn keybind for the picker", &["jinn-usage"]);

    // When the shipped hook runs over that input.
    let output = run_shipped_hook(work.as_path(), &input, server.socket_address().port());

    // Then it exits 0, prints nothing, and `/decide` was not called.
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty(), "stdout: {:?}", output.stdout);
    decide.assert_async().await;
}

#[rstest::rstest]
#[tokio::test]
async fn the_shipped_hook_still_asks_and_loads_when_the_skill_is_not_loaded() {
    // Given a session that does not hold the skill, a matching prompt, and
    // a `/decide` expected exactly once.
    let mut server = mockito::Server::new_async().await;
    let decide = confident_decide(&mut server, 1).await;
    let (_guard, work) = work_dir();
    seed_skill_file(work.as_path());
    let input = hook_input("what is the jinn keybind for the picker", &[]);

    // When the shipped hook runs over that input.
    let output = run_shipped_hook(work.as_path(), &input, server.socket_address().port());

    // Then it asks once, and replies with the skill to load.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("load_skills"),
        "stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    decide.assert_async().await;
}
