#!/usr/bin/env python3
"""Generates `doc/turn-coordinator.md` from the tree.

Emitters and consumers columns are derived by scanning every `.rs` file
under `crates/` and `src/` (test modules and test files excluded), so a
re-run after a code change re-derives them. The "coordinator response"
column is hand-written: it names the handler, which is the one thing a
grep cannot recover. `--verify` re-derives the columns and fails if the
committed doc disagrees with the tree.

Usage: python3 doc/gen-turn-coordinator.py [--verify]
"""
from __future__ import annotations
import os, re, sys, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "doc" / "turn-coordinator.md"
SKIP = {"target", "vendor", "node_modules", ".git", "webui"}

def rust_files() -> list[pathlib.Path]:
    out: list[pathlib.Path] = []
    for base in ("crates", "src"):
        for dp, dn, fn in os.walk(ROOT / base):
            dn[:] = [d for d in dn if d not in SKIP]
            for f in fn:
                if f.endswith(".rs"):
                    out.append(pathlib.Path(dp) / f)
    return sorted(out)

def crate_of(p: pathlib.Path) -> str:
    s = p.relative_to(ROOT).as_posix()
    if s.startswith("crates/slices/"):
        return s.split("/")[2]
    if s.startswith("crates/"):
        return s.split("/")[1]
    return "jinn (bin)"

def production_body(src: str) -> str:
    """Everything before the first `#[cfg(test)]` that introduces a module."""
    m = re.search(r"^#\[cfg\(test\)\]\s*\n(?:pub\s+)?mod\s", src, re.M)
    return src[: m.start()] if m else src

def is_test_file(p: pathlib.Path) -> bool:
    s = p.relative_to(ROOT).as_posix()
    return p.name.endswith("_tests.rs") or "/tests/" in s or s.startswith("tests/")

def producers(msg: str) -> dict[str, int]:
    """Crates that construct `msg {` at a `publish(` site, in production code."""
    pat = re.compile(r"publish\(\s*(?:[a-z_]+::)?" + re.escape(msg) + r"\s*\{")
    out: dict[str, int] = {}
    for p in rust_files():
        if is_test_file(p):
            continue
        n = len(pat.findall(production_body(p.read_text())))
        if n:
            out[crate_of(p)] = out.get(crate_of(p), 0) + n
    return dict(sorted(out.items()))

def indirect(msg: str) -> list[str]:
    """Crates that publish `msg` through an action enum (a `publish(command)`),
    found by the struct literal appearing inside a `*Action` variant."""
    out: set[str] = set()
    lit = re.compile(r"(?:[A-Za-z]+Action::" + re.escape(msg) + r"\(|" + re.escape(msg) + r"\s*\{\s*$)")
    for p in rust_files():
        if is_test_file(p):
            continue
        body = production_body(p.read_text())
        if re.search(r"Action::\w*\(" + re.escape(msg) + r"\(|\(" + re.escape(msg) + r"\s*\{", body) and re.search(r"\.publish\(command\)", body):
            out.add(crate_of(p))
    return sorted(out)

def consumers(msg: str) -> list[str]:
    """Crates whose spawn declares `.handles::<msg>()`."""
    out: set[str] = set()
    pat = re.compile(r"\.handles::<(?:[a-z_]+::)?" + re.escape(msg) + r">\(\)")
    for p in rust_files():
        if pat.search(p.read_text()):
            out.add(crate_of(p))
    return sorted(out)

def fmt_crates(d: dict[str, int] | list[str]) -> str:
    if isinstance(d, dict):
        return ", ".join(f"`{k}`" + (f" ×{v}" if v > 1 else "") for k, v in d.items()) or "—"
    return ", ".join(f"`{c}`" for c in d) or "—"

def has_field(msg: str, field: str = "turn") -> bool:
    """Whether the struct `msg` declares a field named `turn`."""
    pat = re.compile(r"pub struct " + re.escape(msg) + r"\s*\{(.*?)\n\}", re.S)
    for p in rust_files():
        m = pat.search(p.read_text())
        if m and re.search(r"\bpub " + field + r":", m.group(1)):
            return True
    return False

def crate_for_msg(msg: str) -> str:
    for p in rust_files():
        if re.search(r"pub struct " + re.escape(msg) + r"\s*\{", p.read_text()):
            return crate_of(p)
    return "?"

# ---- the hand-written column: message -> (section, response) ----
# Each entry: message, carries-turn (auto), emitters (auto), consumers (auto),
# coordinator response (written here, verified to name a real fn).
RESPONSE: dict[str, str] = {
    "EnqueueUserMessage": "Does not handle. The session actor lands the entry and publishes `DispatchPrepared`.",
    "DispatchPrepared": "`on_dispatch_prepared` → `dispatch(kind)`: mint, assemble, refuse-or-settle, publish `SendToLlmProvider`. A `FreshUser` with no entry mints nothing.",
    "EnqueueResumeTurn": "Does not handle. The session actor pushes the entry and publishes `DispatchPrepared` with `PreparedKind::Resume`.",
    "SendToLlmProvider": "Sole publisher (`dispatch`). Does not handle its own message.",
    "StreamCompleted": "`on_stream_completed`: token-gated; `ack_stream_with_calls` + `Next`; `RuleIntercept`/`RepetitionLoop`/retryable `Error` route to their handlers; otherwise `settle(.., Completion)` stages `End`/`Cancel` until `HistoryFolded`.",
    "HistoryFolded": "`on_history_folded`: pops the staged settle for `(session, turn)` and runs it — `End` reads the now-final tail, `Cancel` clears the generation the fold finalized.",
    "StreamToken": "Does not handle. The session actor appends, admitting by token.",
    "ToolExecutionCompleted": "`on_tool_execution_completed`: `close_call`; an emptied work set settles at once (`ToolClose` has no fold to wait for).",
    "RegisterToolBatch": "`on_register_tool_batch`: `register_and_dispatch` is the coordinator's alone; publishes `ToolBatchRegistered` so the orchestrator runs the batch. `Continue` settles through `continue_tool_loop`.",
    "CancelTurn": "`on_cancel_turn`: a token that is not the live turn is dropped at debug; otherwise `begin_cancel` → `CancelToolBatch` + synthesized `StreamCompleted(Canceled)`; `StartedAndSettled` settles inline.",
    "RetryStalledSession": "`on_retry_stalled_session`: token must be live and not draining; publishes `RewindForRetry`, re-dispatches on `RewindApplied`.",
    "GiveUpProviderRetries": "`on_give_up_provider_retries`: token-gated; `ack_stream_with_calls(End)` + `GiveUpProviderError` to the session actor; `TurnCompleted { Error }`.",
    "RewindForRetry": "Publishes it. The session actor rewinds history and answers `RewindApplied`.",
    "RewindApplied": "`on_rewind_applied`: mints and dispatches the resumed turn after the rewind's history half has landed.",
    "GiveUpProviderError": "Publishes it. The session actor writes the error entry and drains the queue to the input box.",
    "SettleTurnHistory": "Publishes it (`settle_history`). The session actor does drain + sweep + `Idle` in one handler.",
    "LandUserEntry": "Publishes it (`stage_land`) and stages the admitted grant; the session actor pushes the entry and answers `EntryLanded`.",
    "EntryLanded": "`on_entry_landed`: pops the staged grant for `(session, turn)`; `refused` settles the turn as errored, otherwise `dispatch_admitted(FreshUser)` runs against the history that now holds the entry.",
    "RecordDispatch": "Publishes it. The session actor records the transcript dispatch row.",
    "RecordTranscriptExport": "Publishes it. The session actor records a transcript export row.",
    "DrainPendingMutations": "Publishes it. The session actor applies pending history mutations and drains steering.",
    "AdoptTranscriptEdit": "Publishes it. The session actor adopts the model's transcript edit.",
    "BuildContinuationFooter": "Publishes it. The session actor builds the continuation footer.",
    "ContinuationFooter": "`on_continuation_footer`: resumes the staged dispatch with the footer applied.",
    "ContinuationPrepared": "`on_continuation_prepared`: the session actor has prepared a continuation; dispatches it.",
    "RunHandoffFold": "Publishes it. The session actor runs the handoff fold; both handoff flags clear when it is sent.",
    "FireHandoff": "Publishes it. The session actor writes the handoff marker entry and answers `GateLanded`.",
    "FireContinuation": "Publishes it. The session actor writes the continuation marker and answers `GateLanded`.",
    "GateLanded": "`on_gate_landed`: the gate's history half landed; dispatches `Resume` for an `IdleDirect` fire or `ToolContinuation` for a `MidLoop` one. The one place a fired gate dispatches from.",
    "ToolBatchRegistered": "Publishes it. The orchestrator runs the batch it asked to register.",
    "CancelToolBatch": "Publishes it on `on_cancel_turn`; the inference actor also publishes it on a rule intercept. The orchestrator synthesizes one `ToolExecutionCompleted` per open call.",
    "ToolCallsDispatched": "Does not handle. The orchestrator publishes it when the batch the coordinator registered is running; the watchdogs arm on it.",
    "TurnCompleted": "Sole publisher (`settle_end`, `settle_cancel`, `on_give_up_provider_retries`). Outcome read from the history tail at `End`; `Canceled` at `Cancel`.",
    "SessionPhaseChanged": "`on_session_phase_changed`: the `Idle` edge drains the session's queue through `dispatch`.",
    "PushChatEntry": "Publishes it for the stall/give-up marker line the user reads; the session actor writes the entry.",
}

SECTIONS: list[tuple[str, list[str]]] = [
    ("A. Lifecycle controls — the coordinator's inputs and hand-offs", [
        "EnqueueUserMessage", "DispatchPrepared", "EnqueueResumeTurn", "CancelTurn",
        "RetryStalledSession", "GiveUpProviderRetries", "SessionPhaseChanged",
    ]),
    ("B. Stream facts", ["SendToLlmProvider", "StreamCompleted", "HistoryFolded", "StreamToken"]),
    ("C. Tool facts — work-set inputs", ["ToolExecutionCompleted", "RegisterToolBatch", "ToolBatchRegistered", "CancelToolBatch", "ToolCallsDispatched"]),
    ("D. History commands — coordinator → session actor", [
        "RecordDispatch", "RecordTranscriptExport", "DrainPendingMutations",
        "AdoptTranscriptEdit", "BuildContinuationFooter", "ContinuationFooter",
        "LandUserEntry", "EntryLanded",
        "RewindForRetry", "RewindApplied", "GiveUpProviderError", "SettleTurnHistory",
        "RunHandoffFold", "FireHandoff", "FireContinuation", "GateLanded", "ContinuationPrepared",
    ]),
    ("E. Phase projection — the coordinator's outputs", ["TurnCompleted", "PushChatEntry"]),
]

LEDGER_WRITES: list[tuple[str, str, str]] = [
    # method, handler file::fn, trigger
    ("`mint`", "`dispatch` (`handlers/dispatch.rs`)", "`DispatchPrepared` — a fresh user turn, a resume, a stall/loop/rule retry, or a tool-loop continuation"),
    ("`mint_dispatch_with_stamp`", "`dispatch` (`handlers/dispatch.rs`)", "same; mints and stamps the `Streaming` projection in one step"),
    ("`register_and_dispatch`", "`on_register_tool_batch` (`handlers/work.rs`)", "`RegisterToolBatch` — the orchestrator accepted a batch"),
    ("`ack_stream_with_calls`", "`on_stream_completed` (`handlers/work.rs`)", "`StreamCompleted` with tool calls or a terminal reason"),
    ("`ack_stream_with_calls`", "`on_give_up_provider_retries` (`handlers/retry.rs`)", "`GiveUpProviderRetries` — the provider-error budget is spent"),
    ("`ack_stream_ended`", "`settle_undispatched` (`handlers/dispatch.rs`)", "a minted turn refused before `SendToLlmProvider`"),
    ("`begin_cancel`", "`on_cancel_turn` (`handlers/cancel.rs`)", "`CancelTurn` for the live turn"),
    ("`close_call`", "`on_tool_execution_completed` (`handlers/work.rs`)", "`ToolExecutionCompleted` closed the last open call"),
    ("`remove`", "`settle_history` (`handlers/settle.rs`) — the coordinator's own `turns` map", "every `End` and `Cancel` settle drops the session's `TurnFlags`"),
]

STATE: list[tuple[str, str, str]] = [
    ("`handoff_pending`, `handoff_continuation_owed`", "`CoordinatorActor.turns` (`TurnFlags`)", "`handoff.rs` gate and routing; `settle.rs` fold decision; `dispatch.rs` stamp"),
    ("`continuation_pending`, `continuation_loop_owed`", "`CoordinatorActor.turns` (`TurnFlags`)", "`handoff.rs` gate and routing; `work.rs` `Continue` arm"),
    ("`pending_cancel_drain`", "`CoordinatorActor.turns` (`TurnFlags`)", "`cancel.rs` arms it; `settle.rs` takes it into `SettleTurnHistory.drain_to_input`"),
    ("`pending_sends`", "`CoordinatorActor`", "`dispatch.rs` staged continuation, released on `ContinuationFooter`"),
    ("`pending_lands`", "`CoordinatorActor`", "`enqueue.rs` stages the admitted grant per `(session, turn)`; released on `EntryLanded`"),
    ("`pending_settles`", "`CoordinatorActor`", "`settle.rs` stages `End`/`Cancel` per `(session, turn)`; released on `HistoryFolded`"),
    ("`phase`, `streaming_*_indices`", "`SessionCoreEphemeral` (session aggregate)", "renderer; the coordinator writes `phase` only through `mint_dispatch*` and `SettleTurnHistory`"),
    ("`stream_dispatched_at`, `stream_request_model`", "`SessionCoreEphemeral` (session aggregate)", "stale-stream guard (`RecordDispatch`); cleared by `SettleTurnHistory`"),
    ("`message_queue`", "`SessionCoreEphemeral` (session aggregate)", "the coordinator's `Idle` drain and the session actor's enqueue path"),
]

def build() -> str:
    lines: list[str] = []
    L = lines.append
    L("# The turn coordinator — messages, state, and ledger writes")
    L("")
    L("Generated by `doc/gen-turn-coordinator.py`; re-run it after a change to any")
    L("message, handler, or ledger write, and run it with `--verify` to check the")
    L("committed file against the tree. Emitters and consumers are derived from")
    L("`publish(` sites and `.handles::<..>()` declarations in production code.")
    L("")
    L("The turn coordinator (`crates/slices/jinn-turn-coordinator`) is the single")
    L("authority on turns: it alone writes the turn ledger, alone publishes")
    L("`SendToLlmProvider`, `TurnCompleted`, and the synthesized")
    L("`StreamCompleted(Canceled)`, and alone holds a turn's lifecycle flags. It")
    L("never writes a chat entry; every history mutation it needs is a command")
    L("to the session actor in `jinn-turn-coordinator-msg`, answered by a fact.")
    L("")
    L("## Messages")
    L("")
    L("Every message that can start, resume, retry, register work into, or end a")
    L("turn carries a `TurnToken`. The coordinator drops one whose token is not")
    L("the live turn, at `debug`.")
    L("")
    for title, msgs in SECTIONS:
        L(f"### {title}")
        L("")
        L("| Message | Kind | Carries turn | Emitters | Consumers | Coordinator response |")
        L("|---|---|---|---|---|---|")
        for m in msgs:
            kind = "—"
            for p in rust_files():
                src = p.read_text()
                mm = re.search(r"((?:[a-z_]+::)?" + re.escape(m) + r")\s*\{", src)
                if re.search(r"pub struct " + re.escape(m) + r"\s*\{", src):
                    dm = re.search(r"trouper::schema::(Command|Event)\)\]\n(?:#\[(?:[^\]]|\n)*\]\n)*pub struct " + re.escape(m) + r"\b", src)
                    kind = dm.group(1) if dm else "—"
                    break
            prods = producers(m)
            if not prods:
                # published through an intent result rather than `.publish(`
                pat_nm = re.compile(r"new_message\(\s*(?:[a-z_]+::)?" + re.escape(m) + r"\s*\{")
                for p in rust_files():
                    if is_test_file(p):
                        continue
                    n = len(pat_nm.findall(production_body(p.read_text())))
                    if n:
                        prods[crate_of(p)] = prods.get(crate_of(p), 0) + n
                prods = dict(sorted(prods.items()))
            emitters = fmt_crates(prods)
            ind = [c for c in indirect(m) if c not in prods]
            if ind:
                emitters = (emitters + "; " if emitters != "—" else "") + "via action enum: " + fmt_crates(ind)
            if emitters == "—":
                emitters = "`" + crate_for_msg(m) + "` (definition; see response)"
            carries = "**yes**" if has_field(m) else ("n/a — new turn" if m == "EnqueueUserMessage" else "no")
            resp = RESPONSE.get(m, "—")
            L(f"| `{m}` | {kind} | {carries} | {emitters} | {fmt_crates(consumers(m))} | {resp} |")
        L("")
    L("## State ownership")
    L("")
    L("| Field | Owner | Read by |")
    L("|---|---|---|")
    for f, o, r in STATE:
        L(f"| {f} | {o} | {r} |")
    L("")
    L("## Ledger writes")
    L("")
    L("Every `TurnLedger` write method has exactly one production caller, and it")
    L("is in the coordinator. Test fixtures arrange the ledger directly.")
    L("")
    L("| Method | Caller | Trigger |")
    L("|---|---|---|")
    for mth, caller, trig in LEDGER_WRITES:
        L(f"| {mth} | {caller} | {trig} |")
    L("")
    return "\n".join(lines)

def verify(text: str) -> list[str]:
    """Every crate named as an emitter or consumer must match the tree, and every fn named in the response column must exist."""
    errs: list[str] = []
    # 1. every response names a real `on_*` handler in the coordinator
    coord_src = "\n".join(p.read_text() for p in (ROOT / "crates/slices/jinn-turn-coordinator/src").rglob("*.rs"))
    for m, resp in RESPONSE.items():
        for fn in re.findall(r"`(on_[a-z_]+)`", resp):
            if not re.search(r"fn " + fn + r"\b", coord_src):
                errs.append(f"{m}: response names `{fn}`, which does not exist in jinn-turn-coordinator")
    # 2. every ledger-write caller fn exists
    for mth, caller, _ in LEDGER_WRITES:
        for fn in re.findall(r"`([a-z_]+)` \(`handlers/", caller):
            if not re.search(r"fn " + fn + r"\b", coord_src):
                errs.append(f"ledger write {mth}: caller `{fn}` does not exist")
    # 3. every message row's derived columns match the doc
    for title, msgs in SECTIONS:
        for m in msgs:
            if not re.search(r"pub struct " + re.escape(m) + r"\s*\{", "\n".join(p.read_text() for p in rust_files())):
                errs.append(f"{m}: no struct definition found")
                continue
            row = next((l for l in text.splitlines() if l.startswith(f"| `{m}` |")), None)
            if row is None:
                errs.append(f"{m}: no row in the doc")
                continue
            want_c = fmt_crates(consumers(m))
            got_c = row.split("|")[5].strip()
            if want_c != got_c:
                errs.append(f"{m}: consumers in doc {got_c!r} != tree {want_c!r}")
            want_e = fmt_crates(producers(m))
            got_e = row.split("|")[4].strip()
            if want_e != "—" and not got_e.startswith(want_e):
                errs.append(f"{m}: emitters in doc {got_e!r} != tree {want_e!r}")
            want_t = "**yes**" if has_field(m) else ("n/a — new turn" if m == "EnqueueUserMessage" else "no")
            got_t = row.split("|")[3].strip()
            if want_t != got_t:
                errs.append(f"{m}: carries-turn in doc {got_t!r} != tree {want_t!r}")
    # 4. single-authority greps
    single = {
        "SendToLlmProvider": ["jinn-turn-coordinator"],
        "TurnCompleted": ["jinn-turn-coordinator"],
    }
    for m, allowed in single.items():
        extra = [c for c in producers(m) if c not in allowed]
        if extra:
            errs.append(f"{m}: published outside the coordinator by {extra}")
    sc = producers("StreamCompleted")
    extra = [c for c in sc if c not in ("jinn-inference", "jinn-turn-coordinator")]
    if extra:
        errs.append(f"StreamCompleted: published outside inference/coordinator by {extra}")
    return errs

def main() -> int:
    text = build()
    if "--verify" in sys.argv:
        committed = OUT.read_text() if OUT.exists() else ""
        if committed != text:
            print("doc/turn-coordinator.md is stale: re-run doc/gen-turn-coordinator.py", file=sys.stderr)
            return 2
        errs = verify(text)
        for e in errs:
            print("VERIFY: " + e, file=sys.stderr)
        print("verify: " + ("OK" if not errs else f"{len(errs)} mismatch(es)"))
        return 1 if errs else 0
    OUT.write_text(text)
    errs = verify(text)
    for e in errs:
        print("VERIFY: " + e, file=sys.stderr)
    print(f"wrote {OUT.relative_to(ROOT)}; verify: " + ("OK" if not errs else f"{len(errs)} mismatch(es)"))
    return 1 if errs else 0

if __name__ == "__main__":
    raise SystemExit(main())
