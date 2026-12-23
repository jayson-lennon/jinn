//! The lossy-conversion guard: no production code in this crate replaces
//! a byte that crosses the Lua boundary.
//!
//! Every capability hands a Lua string across as bytes or raises when a
//! value must be text, so a script never gets back a byte it did not put
//! in. The one way that can rot is a `from_utf8_lossy` or
//! `to_string_lossy` landing in a host function again, which corrupts
//! silently — nothing fails, the bytes are simply different. This walk
//! over the crate's own sources is the notice.
//!
//! Two kinds of site are permitted. A file's test module
//! (`#[cfg(test)]` onward) may convert freely; tests assert on text. And
//! one helper quotes a body inside an error message, where the bytes
//! never reach the script and the sentence has to be readable.

#![cfg(test)]
// A source scanner, all of it: it reads this crate's own files and
// slices them by byte, and a failed read is a broken checkout, not a
// case to handle.
// A failed read is a broken checkout, not a case to handle, and the
// slices below cut at ASCII markers, never inside a code point.
#![allow(
    clippy::expect_used,
    clippy::string_slice,
    reason = "a test-only source scanner over the crate's own files"
)]

use std::path::Path;

/// The one production site allowed to convert lossily: `body_as_text`
/// puts a response body into an error sentence for the families that
/// ride `run_request`. The bytes are not returned to the script.
const PERMITTED: &[(&str, &str)] = &[("caps/http.rs", "from_utf8_lossy")];

/// The conversion calls the walk looks for.
const CALLS: &[&str] = &["from_utf8_lossy", "to_string_lossy"];

/// Every `.rs` file under `src/`, as (path relative to `src/`, contents).
fn sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    walk(&root, &root)
}

fn walk(root: &Path, dir: &Path) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("the crate's src directory lists") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            found.extend(walk(root, &path));
            continue;
        }
        if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path
                .strip_prefix(root)
                .expect("walked paths sit under the root")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("a source file reads");
            found.push((relative, text));
        }
    }
    found
}

/// The production part of a file: everything before its first
/// `#[cfg(test)]`, with the test-only `use` lines that precede a module
/// still counted as production (they are attributes and `use`, not
/// calls).
fn production(text: &str) -> &str {
    let end = text
        .match_indices("#[cfg(test)]")
        .next()
        .map_or(text.len(), |(at, _)| at);
    &text[..end]
}

/// Whether `call` at byte offset `at` is a call and not a comment or a
/// doc line: the line it starts on has no `//` before it.
fn is_code(line_prefix: &str) -> bool {
    !line_prefix.contains("//")
}

#[rstest::rstest]
#[test]
fn no_production_code_converts_bytes_lossily() {
    // Given every source file's production part.
    let mut offenders = Vec::new();
    for (relative, text) in sources() {
        for (number, line) in production(&text).lines().enumerate() {
            for call in CALLS {
                let Some(at) = line.find(call) else {
                    continue;
                };
                if !is_code(&line[..at]) {
                    continue;
                }
                let permitted = PERMITTED
                    .iter()
                    .any(|(file, allowed)| *file == relative && allowed == call);
                if !permitted {
                    offenders.push(format!("{relative}:{}: {call}", number + 1));
                }
            }
        }
    }

    // Then nothing but the permitted site converts lossily.
    assert!(
        offenders.is_empty(),
        "a lossy conversion landed in production code: {offenders:?}"
    );
}

#[rstest::rstest]
#[test]
fn the_guard_spots_a_lossy_call_in_production_code() {
    // Given a production part holding one lossy call.
    let text = "fn f(b: &[u8]) -> String { String::from_utf8_lossy(b).into_owned() }";

    // When scanning its production part.
    let found = production(text).lines().any(|line| {
        CALLS
            .iter()
            .any(|call| line.find(call).is_some_and(|at| is_code(&line[..at])))
    });

    // Then the call is seen.
    assert!(found);
}

#[rstest::rstest]
#[test]
fn the_guard_ignores_a_lossy_call_inside_a_test_module() {
    // Given a file whose only lossy call sits after `#[cfg(test)]`.
    let text = "fn f() {}\n#[cfg(test)]\nmod tests {\n    let s = x.to_string_lossy();\n}";

    // When taking the production part.
    let body = production(text);

    // Then the call is not in it.
    assert!(!body.contains("to_string_lossy"));
}
