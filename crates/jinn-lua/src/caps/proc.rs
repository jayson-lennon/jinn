//! The `jinn.proc` capability: run a child process, no shell involved.
//!
//! `jinn.proc.run{program=…, args={…}, stdin=…, current_dir=…}` spawns the
//! program directly via `std::process::Command` — no shell expansion, no
//! `cmd /c`, nothing but the named binary — and returns
//! `{status, stdout, stderr}`. The child's `stdout` and `stderr` are its
//! raw bytes as Lua strings (Lua strings are 8-bit clean, so a child that
//! emits an image or any other binary output reaches the script byte for
//! byte); a child killed by a signal (no exit code exists) reports
//! `status = -1`.
//!
//! `stdin` is optional raw bytes, written to the child before it exits;
//! absent, the child's stdin is closed, as before.
//!
//! `current_dir` optionally runs the child in another directory.

use std::io::Write as _;

use marked_path::MarkedPathAccess as _;
use std::rc::Rc;

use mlua::Lua;
use mlua::Table;

use crate::caps::Caps;

/// Registers `jinn.proc.run`.
///
/// # Errors
///
/// Propagates any registration failure (harness-side, not script-side).
pub fn inject(lua: &Lua, jinn: &Table, caps: &Rc<Caps>) -> mlua::Result<()> {
    let run_caps = Rc::clone(caps);
    let family = lua.create_table()?;
    family.raw_set(
        "run",
        lua.create_function(move |lua, request: Table| run_process(lua, &run_caps, &request))?,
    )?;
    jinn.raw_set("proc", family)?;
    Ok(())
}

/// Runs one process request table.
fn run_process(lua: &Lua, caps: &Rc<Caps>, request: &Table) -> mlua::Result<Table> {
    let program: String = request.get("program")?;
    let args: Vec<String> = match request.get::<Option<Table>>("args")? {
        Some(args) => args
            .sequence_values::<String>()
            .collect::<mlua::Result<_>>()
            .map_err(|error| {
                mlua::Error::runtime(format!("`args` must be an array of strings: {error}"))
            })?,
        None => Vec::new(),
    };
    let cwd: Option<String> = request.get("current_dir").ok();
    let stdin: Option<mlua::LuaString> = request.get("stdin")?;

    let mut command = std::process::Command::new(&program);
    command.args(args);
    if let Some(cwd) = cwd {
        let resolved = caps.resolve_path(&cwd);
        command.current_dir(resolved.as_path());
    }

    // `output()` pipes stdout and stderr and closes stdin; `spawn()` alone
    // inherits them, so both streams are piped explicitly here, whichever
    // way stdin goes.
    let spawned = match stdin {
        None => command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn(),
        Some(stdin) => {
            command
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map(|mut child| {
                    // `wait_with_output` reads stdout and stderr on their own
                    // threads but never touches stdin, so a child that reads
                    // more than the pipe buffer holds before it writes blocks
                    // forever against a write that never finishes. The input
                    // therefore goes in on a thread of its own; dropping the
                    // handle at the end of it closes the pipe, the EOF the
                    // child waits on.
                    let mut handle = {
                        // `Stdio::piped()` was just set, so a successful
                        // spawn hands back the write end; there is no `None`
                        // to handle.
                        #[expect(
                            clippy::expect_used,
                            reason = "the piped stdin is Some after a successful spawn"
                        )]
                        child.stdin.take().expect("a piped stdin is Some on spawn")
                    };
                    let bytes = stdin.as_bytes().to_vec();
                    let _ = std::thread::spawn(move || {
                        let _ = handle.write_all(&bytes);
                    });
                    child
                })
        }
    };
    let output = spawned
        .and_then(std::process::Child::wait_with_output)
        .map_err(|error| mlua::Error::runtime(format!("cannot run `{program}`: {error}")))?;

    // The child's run time is compute: a child that outlived the deadline
    // ends the script here, not on some later instruction.
    caps.check_deadline()?;

    let result = lua.create_table()?;
    result.raw_set(
        "status",
        mlua::Integer::from(output.status.code().unwrap_or(-1)),
    )?;
    result.raw_set("stdout", lua.create_string(output.stdout)?)?;
    result.raw_set("stderr", lua.create_string(output.stderr)?)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_used,
        reason = "test assertions need expect/panic to state what went wrong"
    )]

    use std::rc::Rc;

    use super::*;
    use crate::caps::Caps;

    /// A VM with the proc family injected, against a fresh temp cwd. The
    /// family lands on `globals().proc` here (the test passes `globals()`
    /// as the registration table) so `run_fn` can fetch `proc.run`.
    fn proc_vm() -> (Lua, Rc<Caps>, jinn_testutil::temp::JinnTempDir) {
        // The Caps constructor builds a reqwest blocking client, which
        // panics without the process-default TLS provider.
        crate::install_crypto_provider();
        let dir = jinn_testutil::tempdir();
        let caps = Rc::new(Caps::with_http(
            Vec::new(),
            dir.path.clone(),
            None,
            reqwest::blocking::Client::new(),
        ));
        let lua = Lua::new();
        inject(&lua, &lua.globals(), &caps).expect("injects");
        (lua, caps, dir)
    }

    /// A request table for one program.
    fn request_table(lua: &Lua, program: &str, args: &[&str]) -> Table {
        let table = lua.create_table().expect("table");
        table.raw_set("program", program).expect("program");
        let args_table = lua.create_table().expect("args");
        for (index, arg) in args.iter().enumerate() {
            args_table
                .raw_set(index as mlua::Integer + 1, *arg)
                .expect("arg");
        }
        table.raw_set("args", args_table).expect("args");
        table
    }

    /// The `jinn.proc.run` function out of a proc VM. (The `proc_vm` table
    /// registered the family under globals `proc` in this test world — see
    /// `proc_vm`, which injects into `globals()`.)
    fn run_fn(lua: &Lua) -> mlua::Function {
        lua.globals()
            .get::<mlua::Table>("proc")
            .expect("proc family")
            .get("run")
            .expect("run")
    }

    /// The platform shell invocation for one command line, portably:
    /// `sh -c` on Unix, `cmd /C` on Windows.
    fn shell_invocation(command: &str) -> (&'static str, Vec<String>) {
        #[cfg(windows)]
        {
            ("cmd", vec!["/C".to_owned(), command.to_owned()])
        }
        #[cfg(not(windows))]
        {
            ("sh", vec!["-c".to_owned(), command.to_owned()])
        }
    }

    #[rstest::rstest]
    #[test]
    fn run_captures_stdout_and_exit_code() {
        // Given a VM with the proc family.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);

        // When echoing a fixed word through the platform shell.
        let (program, args) = shell_invocation("echo jinn-proc-probe");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);
        let result: Table = run.call(table).expect("runs");

        // Then stdout carries the word and the exit code is zero.
        let status: mlua::Integer = result.get("status").expect("status");
        let stdout: String = result.get("stdout").expect("stdout");
        assert_eq!(status, 0);
        assert!(stdout.contains("jinn-proc-probe"), "got {stdout:?}");
    }

    #[rstest::rstest]
    #[test]
    fn run_reports_a_nonzero_exit_code() {
        // Given a VM with the proc family.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);

        // When running the shell with a deliberately failing command.
        let (program, args) = shell_invocation("exit 7");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);
        let result: Table = run.call(table).expect("runs");

        // Then the child's code comes back.
        let status: mlua::Integer = result.get("status").expect("status");
        assert_eq!(status, 7);
    }

    #[rstest::rstest]
    #[test]
    fn run_captures_stderr() {
        // Given a VM with the proc family.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);

        // When running a command that writes to stderr.
        let (program, args) = shell_invocation("echo jinn-proc-err 1>&2");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);
        let result: Table = run.call(table).expect("runs");

        // Then stderr carries the word.
        let stderr: String = result.get("stderr").expect("stderr");
        assert!(stderr.contains("jinn-proc-err"), "got {stderr:?}");
    }

    /// The eight bytes every PNG starts with: `89` is invalid UTF-8, so a
    /// lossy conversion turns it into `EF BF BD` and the output is no
    /// longer what the child wrote.
    const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

    #[rstest::rstest]
    #[test]
    fn run_returns_a_non_utf8_stdout_byte_for_byte() {
        // Given a child that prints the PNG signature to stdout.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);
        // Octal escapes: every POSIX `printf` reads them, where `\x` is a
        // bashism and `sh` may not be bash.
        let (program, args) = shell_invocation("printf '\\211PNG\\r\\n\\032\\n'");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);

        // When running it.
        let result: Table = run.call(table).expect("runs");

        // Then stdout is the exact bytes, not a lossy conversion of them.
        let stdout: mlua::LuaString = result.get("stdout").expect("stdout");
        assert_eq!(&*stdout.as_bytes(), PNG_SIGNATURE);
    }

    #[rstest::rstest]
    #[test]
    fn run_hands_stdin_bytes_to_the_child_unchanged() {
        // Given a child that copies its stdin to stdout and the bytes to send.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);
        let (program, args) = shell_invocation("cat");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);
        table
            .raw_set("stdin", lua.create_string(PNG_SIGNATURE).expect("stdin"))
            .expect("stdin set");

        // When running it.
        let result: Table = run.call(table).expect("runs");

        // Then the child's output is the bytes it was given.
        let stdout: mlua::LuaString = result.get("stdout").expect("stdout");
        assert_eq!(&*stdout.as_bytes(), PNG_SIGNATURE);
    }

    /// More than a pipe holds, so a writer that blocked on the pipe while
    /// the child waited to be read would deadlock; `cat` reads all of it
    /// before it writes any of it, so the bytes come back only if input
    /// and output moved at once.
    #[rstest::rstest]
    #[test]
    fn run_does_not_deadlock_on_a_stdin_larger_than_the_pipe_buffer() {
        // Given a child that echoes its stdin and an input past the pipe's capacity.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);
        let (program, args) = shell_invocation("cat");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);
        let payload: Vec<u8> = (0..1_000_000u32).map(|n| n as u8).collect();
        table
            .raw_set(
                "stdin",
                lua.create_string(payload.as_slice()).expect("stdin"),
            )
            .expect("stdin set");

        // When running it.
        let result: Table = run.call(table).expect("runs");

        // Then the whole payload comes back, byte for byte.
        let stdout: mlua::LuaString = result.get("stdout").expect("stdout");
        assert_eq!(&*stdout.as_bytes(), payload.as_slice());
    }

    #[cfg(unix)]
    #[rstest::rstest]
    #[test]
    fn run_without_stdin_leaves_the_childs_stdin_closed() {
        // Given a child that reports an unreadable stdin by exiting 1.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);
        let (program, args) = shell_invocation("read -t 1 _ && exit 1 || exit 0");
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let table = request_table(&lua, program, &arg_refs);

        // When running it with no `stdin`.
        let result: Table = run.call(table).expect("runs");

        // Then the child saw EOF, not an open pipe it could have read.
        let status: mlua::Integer = result.get("status").expect("status");
        assert_eq!(status, 0);
    }

    #[rstest::rstest]
    #[test]
    fn an_unspawnable_program_is_a_script_error() {
        // Given a VM with the proc family.
        let (lua, _caps, _dir) = proc_vm();
        let run = run_fn(&lua);

        // When running a program name that cannot exist.
        let table = request_table(&lua, "jinn-no-such-binary-xyz", &[]);
        let result: mlua::Result<Table> = run.call(table);

        // Then the error names the program, without a panic.
        let error = result.expect_err("unspawnable");
        assert!(
            error.to_string().contains("jinn-no-such-binary-xyz"),
            "got {error}"
        );
    }
}
