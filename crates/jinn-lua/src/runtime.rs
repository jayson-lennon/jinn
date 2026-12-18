//! VM construction for the `jinn lua` runtime.
//!
//! One function, [`build`], assembles the Lua state a script runs in: the
//! vendored Lua 5.4 with its full standard library (no sandbox — the
//! runtime is deliberately maximal), the fixed memory cap, the
//! wall-clock deadline hook, script-relative `require`, and the `jinn`
//! capability table. The chunk is then loaded under the caller's chunk
//! name — a script's absolute path, so file-based `require` resolves
//! siblings from the script's directory.
//!
//! The deadline hook is the compute budget: it fires before every line
//! and on return from every call, and an error from the callback unwinds
//! the script. A C function that blocks (`jinn.sleep`, `jinn.proc.run`,
//! `os.execute`) cannot be interrupted, so each `jinn` capability that
//! blocks also checks the deadline itself on return; the others are
//! caught by the hook the moment they hand control back. mlua's safe
//! standard library ships no `debug` table, so a script has no
//! `debug.sethook` to remove the hook with.

use std::rc::Rc;
use std::time::Instant;

use mlua::HookTriggers;
use mlua::Lua;
use mlua::VmState;

use crate::LuaError;
use crate::caps::Caps;

/// The fixed memory cap: 512 MiB of Lua heap.
///
/// Generous by design — it kills runaway allocation, not legitimate work.
/// Not configurable: the guardrail exists so an agent-written script cannot
/// take the host down, and a knob would only invite tuning what nothing
/// should tune.
const MEMORY_CAP_BYTES: usize = 512 * 1024 * 1024;

/// The hook trigger the deadline rides on.
///
/// `every_line` fires before each new line **and on return from every
/// function call** — so a script that blocked inside a C function
/// (`jinn.sleep`, `jinn.proc.run`, `os.execute`) is checked the instant
/// that call hands control back, not some hundreds of instructions later.
/// An instruction-count trigger would let a script block past its
/// deadline and `return` before the next check.
fn deadline_triggers() -> HookTriggers {
    HookTriggers::new().every_line()
}

/// The interrupt sentinel. The deadline hook raises this message on
/// budget expiry and the exit mapper matches it — never string-match a user
/// error against it.
pub(crate) const TIMEOUT_SENTINEL: &str = "jinn-lua-timeout";

/// Builds the VM with every capability injected.
///
/// # Errors
///
/// Returns [`LuaError::Harness`] when the memory cap, the deadline hook,
/// `require`, or any capability registration fails — all setup, never the
/// script.
pub fn build(caps: &Rc<Caps>) -> Result<Lua, LuaError> {
    build_with_tool_registration(
        caps,
        &Rc::new(std::cell::RefCell::new(
            crate::caps::tool::Registration::plain_run(),
        )),
    )
}

/// [`build`] with the caller's `jinn.tool` registration, so serve mode
/// can collect the tools a script registers.
///
/// # Errors
///
/// Identical failure surface to [`build`].
pub fn build_with_tool_registration(
    caps: &Rc<Caps>,
    tool_registration: &Rc<std::cell::RefCell<crate::caps::tool::Registration>>,
) -> Result<Lua, LuaError> {
    let lua = Lua::new();

    lua.set_memory_limit(MEMORY_CAP_BYTES)
        .map_err(|error| harness(format!("cannot set the memory cap: {error}")))?;

    install_deadline_hook(&lua, Rc::clone(caps));
    install_script_relative_require(&lua)
        .map_err(|error| harness(format!("cannot install script-relative require: {error}")))?;

    crate::caps::inject_all_with_tool_registration(&lua, caps, tool_registration)
        .map_err(|error| harness(format!("cannot register the script capabilities: {error}")))?;

    Ok(lua)
}

/// Loads a chunk under its name and executes it, returning the chunk's
/// return value.
///
/// The chunk name decides both where error messages point and where
/// file-based `require` resolves, so it must be the absolute script path
/// (with mlua's `@` file prefix) or the `=(eval)` sentinel. Loading uses
/// the eval-style path (`Chunk::eval`), so an expression chunk (`return
/// 3`) yields its value and a statement chunk yields its returns.
///
/// # Errors
///
/// Propagates [`mlua::Error`] variants; the caller maps them through
/// [`crate::commands::script_error`].
pub fn execute(lua: &Lua, chunk: &crate::Chunk) -> Result<mlua::Value, mlua::Error> {
    lua.load(chunk.source.as_str())
        .set_name(chunk.name.as_str())
        .eval::<mlua::Value>()
}

/// The harness error constructor: every `build` failure is the harness's,
/// and one constructor keeps the variant's `sentence` the only wording path.
fn harness(sentence: String) -> LuaError {
    LuaError::Harness { sentence }
}

/// Installs the wall-clock deadline hook.
///
/// The callback runs on the VM's instruction-count tick; past the deadline
/// it returns a runtime error carrying [`TIMEOUT_SENTINEL`], which unwinds
/// the script and surfaces as [`mlua::Error::RuntimeError`]. Before the
/// deadline it lets the VM continue.
///
/// The deadline is read from the [`Cell`] on every tick rather than
/// captured, because the tick never fires inside a blocking capability
/// call — `http` extends the deadline by the wait once the call returns,
/// and the very next tick must see the extended value or the script would
/// die on the instruction after a reply it waited for. The closure owns an
/// `Rc` to the same `Caps` the capabilities hold, so they share the cell.
fn install_deadline_hook(lua: &Lua, caps: Rc<Caps>) {
    // The hook is installed unconditionally (not only when a deadline is
    // set): serve mode re-arms it per call with a fresh deadline, and a
    // hook that is absent cannot be re-armed. With no deadline set the
    // callback always continues, so it costs one `Cell` read per line.
    let _ = lua.set_hook(deadline_triggers(), move |_lua, _debug| {
        match caps.deadline.get() {
            Some(deadline) if Instant::now() >= deadline => {
                Err(mlua::Error::runtime(TIMEOUT_SENTINEL))
            }
            _ => Ok(VmState::Continue),
        }
    });
}

/// Re-arms the deadline hook for one serve-mode tool call, or disarms it
/// when per-call budgeting is disabled.
///
/// Serve mode swaps the hook per call because each call carries its own
/// absolute deadline; a shared `Caps` deadline would leak one call's
/// budget into the next.
pub(crate) fn set_call_deadline(lua: &Lua, deadline: Option<Instant>) {
    let triggers = deadline_triggers();
    let armed = match deadline {
        Some(deadline) => lua.set_hook(triggers, move |_lua, _debug| {
            if Instant::now() >= deadline {
                Err(mlua::Error::runtime(TIMEOUT_SENTINEL))
            } else {
                Ok(VmState::Continue)
            }
        }),
        None => lua.set_hook(triggers, |_lua, _debug| Ok(VmState::Continue)),
    };
    // Registration cannot fail here: the hook was installed successfully
    // once at build, and re-arming takes the same path.
    let _ = armed;
}

/// Makes `require("./name")` resolve a sibling file of the running script.
///
/// Plain Lua's `require` searches `package.path`. This prepends one
/// searcher that handles the `./` form only: it resolves the name against
/// the directory of the file that is calling `require` (read from the
/// caller's `debug.getinfo` source, an `@`-prefixed path), loads it, and
/// caches it in `package.loaded` under the script-relative name. A name
/// without `./` falls through to the standard searchers, so the standard
/// `package.path` behaviour is unchanged.
///
/// # Errors
///
/// Propagates any registration failure; the caller turns it into a
/// [`LuaError::Harness`].
fn install_script_relative_require(lua: &Lua) -> mlua::Result<()> {
    let searcher = lua.create_function(
        |lua, module_name: String| -> mlua::Result<mlua::MultiValue> {
            // Lua 5.4's searcher contract (`findloader` in loadlib.c):
            // return the loader function, or a string (first!) that
            // `require` folds into its not-found message. A module that
            // this searcher does not handle is the second case.
            let Some(relative) = module_name.strip_prefix("./") else {
                return Ok(mlua::MultiValue::from_vec(vec![
                    mlua::Value::String(lua.create_string("\n\tnot a './' module")?),
                    mlua::Value::Nil,
                ]));
            };
            let source = caller_source(lua)?;
            let dir = std::path::Path::new(&source).parent().ok_or_else(|| {
                mlua::Error::runtime(format!("`{source}` has no parent directory"))
            })?;
            // `./helper` names `helper.lua` beside the caller; a name that
            // already carries the extension is taken as-is.
            // `./helper` names `helper.lua` beside the caller; a name that
            // already carries the extension is taken as-is. The comparison
            // is case-sensitive like the CLI's `.lua` door: `./x.LUA` is
            // not a script jinn would run, so it is not a module either.
            #[expect(
                clippy::case_sensitive_file_extension_comparisons,
                reason = "must agree with the CLI's case-sensitive `.lua` extension check"
            )]
            let has_extension = relative.ends_with(".lua");
            let path = dir.join(if has_extension {
                relative.to_owned()
            } else {
                format!("{relative}.lua")
            });
            let loader = lua
                .load(std::fs::read_to_string(&path).map_err(|error| {
                    mlua::Error::runtime(format!(
                        "cannot read module `{module_name}` at `{}`: {error}",
                        path.display()
                    ))
                })?)
                .set_name(format!("@{}", path.display()))
                .into_function()?;
            Ok(mlua::MultiValue::from_vec(vec![mlua::Value::Function(
                loader,
            )]))
        },
    )?;
    let searchers: mlua::Table = lua
        .globals()
        .get::<mlua::Table>("package")?
        .get("searchers")?;
    // Prepend: index 1 is this searcher, the standard ones shift down.
    let len = searchers.raw_len();
    for index in (1..=len).rev() {
        let value: mlua::Value = searchers.get(index)?;
        searchers.raw_set(index + 1, value)?;
    }
    searchers.raw_set(1, searcher)?;
    Ok(())
}

/// The `source` of the Lua chunk that called `require`, without its `@`.
///
/// Read from the Rust side of the stack. From inside this searcher the
/// levels are: 0 this callback, 1 `require`, 2 the calling chunk — so
/// the walk starts at 1 and takes the first frame that is not a C
/// function. A `require` made from C code has no Lua frame to find and
/// is refused.
fn caller_source(lua: &Lua) -> mlua::Result<String> {
    /// `require` itself sits at level 1; the caller is the next non-C frame.
    const FIRST_CANDIDATE_LEVEL: usize = 1;
    /// Nothing legitimate sits between `require` and its caller.
    const DEEPEST_LEVEL: usize = 4;

    let lua_source = |frame: &mlua::debug::Debug| -> Option<String> {
        let source = frame.source();
        (source.what != "C")
            .then(|| source.source.map(std::borrow::Cow::into_owned))
            .flatten()
    };
    let source = (FIRST_CANDIDATE_LEVEL..=DEEPEST_LEVEL)
        .find_map(|level| lua.inspect_stack(level, lua_source).flatten())
        .ok_or_else(|| {
            mlua::Error::runtime(
                "cannot resolve `./` modules: the calling function is not a Lua file",
            )
        })?;
    let source = source.strip_prefix('@').ok_or_else(|| {
        mlua::Error::runtime("cannot resolve `./` modules from a chunk that is not a file")
    })?;
    Ok(source.to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "test assertions need expect/panic to state what went wrong"
    )]

    use std::time::Duration;

    use super::*;
    use crate::Timeout;

    /// A `Caps` with no deadline, built against a temp root cwd.
    fn caps_no_deadline() -> Rc<Caps> {
        crate::install_crypto_provider();
        Rc::new(Caps::with_http(
            Vec::new(),
            jinn_testutil::tempdir().path.clone(),
            None,
            reqwest::blocking::Client::new(),
        ))
    }

    #[rstest::rstest]
    #[test]
    fn build_produces_a_vm_with_the_jinn_table_and_the_standard_library() {
        // Given a fresh Caps.
        let caps = caps_no_deadline();

        // When building the VM.
        let lua = build(&caps).expect("builds");

        // Then `io` is the real standard library and the `jinn` table is present.
        assert!(
            lua.globals()
                .get::<Option<mlua::Table>>("io")
                .expect("get")
                .is_some()
        );
        assert!(
            lua.globals()
                .get::<Option<mlua::Value>>("jinn")
                .expect("get")
                .is_some()
        );
    }

    #[rstest::rstest]
    #[test]
    fn the_standard_library_is_not_read_only() {
        // Given a built VM.
        let caps = caps_no_deadline();
        let lua = build(&caps).expect("builds");

        // When a script writes into a standard library table.
        let result: mlua::Result<()> = lua
            .load("string.custom = function() return 'mine' end")
            .set_name("=(eval)")
            .eval();

        // Then it succeeds — there is no sandbox.
        assert_eq!(result.expect("writes"), ());
    }

    #[rstest::rstest]
    #[test]
    fn a_runaway_loop_dies_at_the_deadline() {
        // Given a VM built with a one-second deadline.
        crate::install_crypto_provider();
        let dir = jinn_testutil::tempdir();
        let caps = Rc::new(Caps::with_http(
            Vec::new(),
            dir.path.clone(),
            Timeout::Secs(1)
                .seconds()
                .map(|s| Instant::now() + Duration::from_secs(s)),
            reqwest::blocking::Client::new(),
        ));
        let lua = build(&caps).expect("builds");
        let chunk = crate::Chunk {
            source: "while true do end".to_owned(),
            name: "=(eval)".to_owned(),
        };

        // When executing an infinite loop.
        let result = execute(&lua, &chunk);

        // Then it unwinds with the timeout sentinel, not a hang.
        let error = result.expect_err("loop must die");
        let mlua::Error::RuntimeError(message) = error else {
            panic!("expected RuntimeError, got {error:?}");
        };
        assert!(message.contains(TIMEOUT_SENTINEL), "got {message:?}");
    }

    #[rstest::rstest]
    #[test]
    fn an_allocation_hog_dies_at_the_memory_cap() {
        // Given a VM at the fixed cap.
        let caps = caps_no_deadline();
        let lua = build(&caps).expect("builds");
        let chunk = crate::Chunk {
            // Integer pushes grow the table fast without multi-megabyte
            // memcpy churn, so the cap fires in about a second.
            source: "local t = {} while true do t[#t+1] = 1 end".to_owned(),
            name: "=(eval)".to_owned(),
        };

        // When executing an unbounded allocation loop.
        let result = execute(&lua, &chunk);

        // Then it dies with the memory error.
        assert!(matches!(result, Err(mlua::Error::MemoryError(_))));
    }

    #[rstest::rstest]
    #[test]
    fn execute_returns_the_chunk_value() {
        // Given a built VM and a chunk returning an integer.
        let caps = caps_no_deadline();
        let lua = build(&caps).expect("builds");
        let chunk = crate::Chunk {
            source: "return 7".to_owned(),
            name: "=(eval)".to_owned(),
        };

        // When executing it.
        let value = execute(&lua, &chunk).expect("executes");

        // Then the integer comes back.
        assert_eq!(integer_from_lossy(&value), Some(7));
    }

    /// Reads an integer out of a returned value, or nothing.
    fn integer_from_lossy(value: &mlua::Value) -> Option<i64> {
        match value {
            mlua::Value::Integer(n) => Some(*n),
            mlua::Value::Number(f) if f.fract() == 0.0 => Some(*f as i64),
            _ => None,
        }
    }
}
