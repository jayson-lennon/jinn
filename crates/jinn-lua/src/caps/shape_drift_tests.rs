//! The shape-drift guard: every function the runtime registers on the
//! `jinn` table is declared in the skill's `jinn.d.lua`, and nothing is
//! declared that the runtime does not register.
//!
//! The type file is the authority an agent reads before writing a script.
//! Nothing parses it, so the one way it can rot is a function landing on
//! one side and not the other — `proc.run` gained `current_dir` and the
//! old prose table never noticed. This walk is the notice.

#![cfg(test)]

use std::collections::BTreeSet;

/// The type file, as the agent reads it.
const TYPE_FILE: &str = include_str!("../../../../res/skills/jinn-usage/references/jinn.d.lua");

/// Every registration site the walk reads. Test modules are excluded:
/// they build result tables with the same `raw_set` idiom. The sibling
/// `*_tests.rs` files are simply not listed; `caps.rs` carries its tests
/// inline, so the walk takes only the region before its first
/// `#[cfg(test)]`.
const REGISTRATION_SOURCES: &[&str] = &[
    include_str!("browser.rs"),
    include_str!("env.rs"),
    include_str!("fs.rs"),
    include_str!("http.rs"),
    include_str!("json.rs"),
    include_str!("llm.rs"),
    include_str!("proc.rs"),
    include_str!("session.rs"),
    include_str!("stdio.rs"),
    include_str!("time.rs"),
    include_str!("toml.rs"),
    include_str!("tool.rs"),
];

/// `caps.rs` up to its first test attribute: the `jinn.args` table is
/// registered there, and nothing after the attribute is a registration.
const CAPS_PRODUCTION: &str = include_str!("../caps.rs");

fn caps_before_tests() -> &'static str {
    CAPS_PRODUCTION
        .split("#[cfg(test)]")
        .next()
        .unwrap_or_default()
}

/// The names set on a `jinn` family table or on `jinn` itself: the
/// functions, plus the family names themselves (`jinn.raw_set("fs",
/// family)`). Result-table keys — `result.raw_set("status", …)` — are
/// never set through `family` or `jinn`, so they are excluded by the
/// receiver, not by a deny-list.
fn registered_names() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let sources = REGISTRATION_SOURCES
        .iter()
        .copied()
        .chain(std::iter::once(caps_before_tests()));
    for source in sources {
        for marker in ["family.raw_set(", "jinn.raw_set(", "browser_fn!("] {
            for segment in source.split(marker).skip(1) {
                let Some(name) = leading_literal(segment) else {
                    continue;
                };
                names.insert(name);
            }
        }
    }
    names
}

/// The first `"…"` literal in `segment`, skipping whitespace only —
/// rustfmt puts the name on the line after `raw_set(`.
fn leading_literal(segment: &str) -> Option<String> {
    let (name, _) = segment.trim_start().strip_prefix('"')?.split_once('"')?;
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        .then(|| name.to_owned())
}

/// Every name declared in the type file, families and functions alike —
/// the same flat shape as `registered_names`, so the two compare
/// directly.
///
/// A declaration is a `function jinn.<path>(…) end` line. A two-segment
/// path (`jinn.fs.read`) contributes both its family (`fs`) and the
/// function (`read`), because the runtime registers the family table
/// under `jinn` too. The one family-less member that is not a function,
/// `jinn.args`, is a `---@field args` on the top-level `jinn` class.
fn declared_names() -> BTreeSet<String> {
    let mut names: BTreeSet<String> = TYPE_FILE
        .lines()
        .filter_map(declared_path)
        .flat_map(|path| match path.split_once('.') {
            Some((family, function)) => vec![family.to_owned(), function.to_owned()],
            None => vec![path.to_owned()],
        })
        .collect();
    names.extend(top_level_fields(TYPE_FILE));
    names
}

/// The path after `function jinn.` on a declaration line, without the
/// argument list — `fs.read`, `sleep`, `browser.open_tab`.
fn declared_path(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("function jinn.")?;
    let (path, _) = rest.split_once('(')?;
    is_name_like(path).then_some(path)
}

/// Whether `text` is a dotted path of lowercase identifiers and no
/// whitespace, so prose that happens to follow `function jinn.` is not
/// mistaken for a declaration.
fn is_name_like(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_' || c == '.')
}

/// The field names of the top-level `---@class jinn`, which spans from
/// that line to the next `---@class`. Only that class has family-less
/// members; the family classes name their functions through
/// declarations, not fields.
fn top_level_fields(text: &str) -> impl Iterator<Item = String> + '_ {
    const CLASS: &str = "---@class jinn";
    const FIELD: &str = "---@field ";
    let started = text
        .lines()
        .skip_while(|line| line.trim_start() != CLASS)
        .skip(1);
    started
        .take_while(|line| !line.trim_start().starts_with("---@class"))
        .filter_map(move |line| {
            let rest = line.trim_start().strip_prefix(FIELD)?;
            let (name, _) = rest.split_once(char::is_whitespace)?;
            is_name_like(name).then(|| name.to_owned())
        })
}

/// What is in `left` and not in `right`, sorted for a readable message.
fn missing<'a>(left: &'a BTreeSet<String>, right: &'a BTreeSet<String>) -> Vec<&'a str> {
    left.difference(right).map(String::as_str).collect()
}

#[rstest::rstest]
#[test]
fn every_registered_function_is_declared_in_the_type_file() {
    // Given the runtime's registrations and the type file's declarations.
    let registered = registered_names();
    let declared = declared_names();

    // Then they agree, in both directions.
    assert!(
        missing(&registered, &declared).is_empty(),
        "registered but not in jinn.d.lua: {:?}",
        missing(&registered, &declared)
    );
    assert!(
        missing(&declared, &registered).is_empty(),
        "in jinn.d.lua but not registered: {:?}",
        missing(&declared, &registered)
    );
}

#[rstest::rstest]
#[test]
fn a_function_missing_from_the_type_file_is_caught() {
    // Given the declared set with one function removed, and the registered set.
    let mut declared = registered_names();
    declared.remove("list_dir");
    let registered = registered_names();

    // When comparing against the registered set.
    let gone = missing(&registered, &declared);

    // Then the removed name is reported, and nothing else.
    assert_eq!(gone, vec!["list_dir"]);
}

#[rstest::rstest]
#[test]
fn the_walk_skips_result_table_keys() {
    // Given the walk over the registration sites.
    let names = registered_names();

    // Then no result-table key is mistaken for a function.
    for key in ["status", "headers", "body", "stdout", "stderr"] {
        assert!(
            !names.contains(key),
            "{key} is a result key, not a function"
        );
    }
}

#[rstest::rstest]
#[test]
fn the_walk_finds_the_twelve_browser_functions() {
    // Given the walk, which must see through the `browser_fn!` macro.
    let names = registered_names();

    // Then each browser function is registered.
    for name in [
        "open_tab",
        "list_tabs",
        "navigate",
        "snapshot",
        "click",
        "click_at",
        "type",
        "press",
        "evaluate",
        "screenshot",
        "wait",
        "close_tab",
    ] {
        assert!(
            names.contains(name),
            "{name} is registered through browser_fn!"
        );
    }
}

#[rstest::rstest]
#[test]
fn the_parser_reads_families_the_args_field_and_top_level_functions() {
    // Given the type file's declarations.
    let declared = declared_names();

    // Then a family, its function, the `args` field, and a top-level
    // function are each read once.
    for name in ["fs", "read", "args", "sleep", "browser", "open_tab"] {
        assert!(declared.contains(name), "{name} is not declared");
    }
    // And the composite classes are not mistaken for members.
    assert!(!declared.contains("NameFilter"));
}
