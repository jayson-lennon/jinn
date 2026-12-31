# Temp-dir residue — what the suite leaked, by family

The catalog of what jinn's test suite and e2e tier left in `$TMPDIR`
before this task fixed them, the source location that produced each
family, and the fix that removes it. The next leak is compared against
this table, not rediscovered.

`just lint-temp-guard` refuses the two shapes that produced every
family here: a `std::mem::forget` of a test temp dir, and a raw
`tempfile` constructor outside `jinn-testutil`. It is the compile-time
rule, and it is what enforces this table; a post-suite scan of `$TMPDIR`
was tried and removed — it could not tell one worktree's live run from
another's residue, so it failed clean runs under concurrency.

## Families

| Family | Shape in `$TMPDIR` | Produced by | Fix |
| --- | --- | --- | --- |
| A — canvas artifacts | `jinn-test-XXXXXX/app.html` (also `one.html`, `two.html`, `a.html`, `b.html`, `x.html`, `data.json`) | Nine test helpers that called `std::mem::forget` on a `jinn_testutil::temp::tempdir()` so the artifact path would outlive the helper: `crates/slices/jinn-canvas/src/lib.rs` (`artifact`, `activation_clears_a_binding_whose_file_is_gone`, `a_second_serve_for_a_session_swaps_its_artifact`, `serving_another_session_leaves_the_first_untouched`, `a_swap_keeps_the_sessions_undrained_clicks`, `CanvasRecordForTest::new`), `crates/slices/jinn-webui2/src/canvas.rs` (`artifact`, `a_sibling_file_under_the_artifacts_directory_is_served`), `crates/slices/jinn-canvas-msg/src/lib.rs` (`marked`) | Each helper returns the dir together with the path, and the test binds both for its own scope; `Drop` removes the dir when the test ends, on panic too. |
| B — sign-in store | `.tmpXXXXXX/auth.json` — no `jinn-test-` prefix | Tests that built a `CredentialStore` over a raw `tempfile::tempdir()`: `crates/jinn-llm-support/src/transcript_export.rs` (`unsigned_keys`), `crates/jinn-provider-config/src/registry_tests.rs` (`a_sign_in_block_is_unavailable_until_its_account_is_signed_in`, `a_sign_in_block_is_available_once_its_account_is_signed_in`). The bytes in every leaked file match `signed_in_keys()` exactly (`client_id: "c"`, `subject: "s"`, `scopes: ["openid"]`); jinn-auth's own rigs write `oaiapp_1`/`user_1` and never leaked. | The dirs are built through `jinn_testutil::tempdir()`, so they carry the prefix and an owner whose `Drop` removes them. |
| C — Chromium singleton | `org.chromium.Chromium.XXXXXX/` holding `SingletonCookie` and `SingletonSocket`; `org.chromium.Chromium.chromium_chrome_url_fetcher_.*` | The e2e tier's Playwright Chromium. `webui/client2/e2e/harness.mjs` set `TMPDIR` and `HOME` for the jinn child, but Playwright's own browser inherited the real temp dir, so one singleton directory per browser launch stayed behind. | Playwright's `launchOptions.env` carries a `TMPDIR` under the run's scratch root, so the singleton lands inside the root `teardownJinn` already removes. |
| D — e2e scratch roots | `jinn-webui2-e2e/<worktree-slug>/run-XXXXXX/` | A spec that ended without its fixture tearing down: a killed run, or `JINN_E2E_KEEP`. | Not a harness leak. `just webui2-e2e-clean` kills a slug's jinn and removes its `run-*` roots. A root whose jinn is **alive** belongs to a running tier in another worktree and is never touched. |

## Pre-change listing

Taken before any source edit, at 2026-12-31T18:32:59Z, `TMPDIR=/tmp`.

| Family | Count | Notes |
| --- | --- | --- |
| A | 570 dirs | 14 empty, 556 non-empty. Top-level names: `app.html` ×426, `two.html` ×47, `data.json` ×38, `a.html` ×31, `b.html` ×27, `one.html` ×20, `x.html` ×5. mtimes: 364 on 2026-12-30, 206 on 2026-12-31. |
| B | 29 dirs | Every one holds exactly one `auth.json`. Roughly one per suite run across 2026-12-30 and 2026-12-31. |
| C | 311 dirs | 34 processes of a long-lived manual Chromium (`~/.config/chromium-headless/scoped_dir*`) were alive at snapshot time and own a share of these. That share is live-owned and was excluded from the clear-out. |
| D | 1 dir | `jinn-webui2-e2e/canvas-removal/run-qDsTew`, owned by a live jinn (pid 359302) from the `canvas-removal` worktree. Excluded. |

Unrelated `$TMPDIR` entries at snapshot time: 313 (names and digest
`4ed630ced3e3f42452d245d6257ecfc5` of the sorted listing).

## Clear-out

Families A and B were removed by exact path: each of the 599 directory
names was listed to a file first, checked against its family's shape
(`jinn-test-` head for A, `.tmp` plus six alphanumerics for B), checked
not to be a symlink, and then removed one path at a time with a literal
name. No glob, variable, or bare root was ever passed to a recursive
`rm`. Playwright was not running, and the only live e2e jinn owned
family D's one root, so nothing live was touched.

After the clear-out: A = 0, B = 0. The unrelated listing was taken again
and its digest was identical — `4ed630ced3e3f42452d245d6257ecfc5` — so
nothing outside the two families changed.

## Post-change listing

Measured with a **private `TMPDIR`** (`TMPDIR=/tmp/jinn-residue-probe
just test-one <filter>`), because `/tmp` is shared by every worktree on
the machine: a suite running in a sibling worktree that still has the old
code writes its own `jinn-test-*` and `.tmp*` directories into the same
`/tmp`, and a count taken there attributes them to the wrong branch.
Every test in every changed crate was run that way.

| Crate | Filter | Tests | Residue after |
| --- | --- | --- | --- |
| `jinn-canvas`, `jinn-webui2` (canvas), `jinn-remote`, and every other crate with `tests::a_*` | `tests::a_` | 1436 | 0 |
| `jinn-canvas-msg` | `registry_insert_replaces_a_sessions_record` | 1 | 0 |
| `jinn-provider-config` | `registry_tests` | 94 | 0 |
| `jinn-auth` | `credential_store`, `sign_in`, `token_source`, `jwt::tests` | 80 | 0 |
| `jinn-session-turn` (hooks runner) | `hooks::runner` | 8 | 0 |
| `jinn-remote` | `run_tests` | 55 | 0 |

**Total: 1,674 tests, 0 directories left.** The pre-existing canvas
failure `a_drain_ask_reaches_the_actor_through_the_bus` (it fails on
`main` too) was run as well and leaves nothing behind: its `Artifact`
drops during the panic's unwind, which is the panic-safety an ordinary
binding gives and `mem::forget` did not.

The e2e tier was measured the same way, by the singleton-directory test
rather than by `TMPDIR`: one `just webui2-e2e-one 'session\.spec'` run
(20 passed) created **zero** `org.chromium.Chromium.*/SingletonSocket`
directories in `/tmp`, where every earlier run left one per browser
launch, and `BROWSER_TMP` was gone when the run ended. The component
updater's `org.chromium.Chromium.chromium_chrome_url_fetcher_*`
directories still appear from time to time; they belong to the
long-lived manual Chromium under `~/.config/chromium-headless`, whose
three live pids own every `SingletonSocket` in `/tmp` at the time of
writing.

### Two families the pre-change listing did not show

- `retained_tempdir` roots holding `data/` and `sessions.db` appear in
  `/tmp` **while** a suite is running and vanish when each test binary
  exits — the `ctor` destructor removes exactly the ones that binary
  registered. A count taken mid-run lists them; a count taken after the
  last binary exits does not. They are not a leak.
- `/tmp` is shared by every worktree. A sibling worktree running the
  suite with the old code writes the old residue into the same
  directory. Measure with a private `TMPDIR`, or after every other
  suite on the machine has finished.
