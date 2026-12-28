#!/usr/bin/env python3
"""`doc/turn-coordinator.md` — the turn system as a claim|evidence table.

The table is the spec. Every row is a claim about the turn system, and
every claim cell carries its evidence: a pointer into the tree. The
script writes the markdown from the table and, with `--verify`, checks
every pointer against the tree — both ways. A listed emitter must
publish, and a crate that publishes must be listed; a ledger write must
be where the table says and nowhere else; a flag must live on one struct.
A drift is a verify failure, never a silent regeneration.

Evidence grammar (one pointer per claim, `;`-separated):

  `<crate> publishes <Msg> [x N]`   a production file in that crate constructs the literal
  `<crate> handles <Msg>`          that crate's spawn declares `.handles::<..>()`
  `<Msg> carries turn`             the struct declares `pub turn:`
  `<file>::<fn> calls <method>`    that `fn` in that file calls `.<method>(`
  `<file>::<fn> solely <method>`   the above, and no other production site does
  `<field> on <Struct>`            the field is declared on that struct
  `<field> only on <Struct>`       the above, and nowhere else
  `test <name>`                    that `fn` exists under a test attribute
  `sole publisher <Msg>`           exactly one crate constructs the literal
  `-`                              no claim (the row does not assert this column)

Usage: python3 doc/gen-turn-coordinator.py [--verify]
"""
from __future__ import annotations

import os
import re
import sys
import pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT = ROOT / "doc" / "turn-coordinator.md"
SKIP = {"target", "vendor", "node_modules", ".git", "webui"}
COORD = "jinn-turn-coordinator"
LEDGER_METHODS = (
    "mint", "mint_dispatch", "mint_dispatch_with_stamp", "register_and_dispatch",
    "ack_stream_ended", "ack_stream_with_calls", "close_call", "begin_cancel",
    "finish_streaming", "remove",
)

# ---------------------------------------------------------------- tree reads

def rust_files() -> list[pathlib.Path]:
    out: list[pathlib.Path] = []
    for base in ("crates", "src"):
        for dp, dn, fn in os.walk(ROOT / base):
            dn[:] = [d for d in dn if d not in SKIP]
            out += [pathlib.Path(dp) / f for f in fn if f.endswith(".rs")]
    return sorted(out)

def crate_of(p: pathlib.Path) -> str:
    s = p.relative_to(ROOT).as_posix()
    if s.startswith("crates/slices/"):
        return s.split("/")[2]
    if s.startswith("crates/"):
        return s.split("/")[1]
    return "jinn"

def is_test_file(p: pathlib.Path) -> bool:
    s = p.relative_to(ROOT).as_posix()
    return p.name.endswith("_tests.rs") or p.name == "tests.rs" or "/tests/" in s or s.startswith("tests/")

def _strip_cfg_test_fns(s: str) -> str:
    """Remove every item-level `#[cfg(test)] fn .. { }`, brace-matched."""
    out: list[str] = []
    i = 0
    pat = re.compile(r"^#\[cfg\(test\)\]\s*\n((?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?fn\s+\w+[^\{]*\{)", re.M)
    while True:
        m = pat.search(s, i)
        if not m:
            out.append(s[i:])
            break
        out.append(s[i:m.start()])
        depth, j = 0, m.end() - 1
        while j < len(s):
            if s[j] == "{":
                depth += 1
            elif s[j] == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        i = j + 1
    return "".join(out)

_CACHE: dict[str, str] = {}
def prod(p: pathlib.Path) -> str:
    k = p.as_posix()
    if k not in _CACHE:
        s = p.read_text()
        m = re.search(r"^#\[cfg\(test\)\]\s*\n(?:pub\s+)?mod\s", s, re.M)
        if m:
            s = s[: m.start()]
        _CACHE[k] = _strip_cfg_test_fns(s)
    return _CACHE[k]

def production_files() -> list[pathlib.Path]:
    return [p for p in rust_files() if not is_test_file(p) and not crate_of(p).endswith("-msg")]

# ---------------------------------------------------------------- resolvers

def publishers(msg: str) -> dict[str, int]:
    """crate -> count of struct-literal constructions in production code."""
    pat = re.compile(r"(?<![:\w])" + re.escape(msg) + r"\s*\{\s*\n")
    out: dict[str, int] = {}
    for p in production_files():
        body = prod(p).replace("pub struct " + msg + " {", "pub struct " + msg + " /*def*/ {")
        # `path::Msg {` is one construction, not two: blank the path.
        body = re.sub(r"[\w:]+::(" + re.escape(msg) + r"\s*\{)", r"\1", body)
        n = len(pat.findall(body))
        if n:
            out[crate_of(p)] = out.get(crate_of(p), 0) + n
    return dict(sorted(out.items()))

def handlers(msg: str) -> list[str]:
    pat = re.compile(r"\.handles::<(?:[\w:]+::)?" + re.escape(msg) + r">\(\)")
    return sorted({crate_of(p) for p in rust_files() if pat.search(p.read_text())})

def struct_body(name: str) -> str | None:
    pat = re.compile(r"pub struct " + re.escape(name) + r"\s*\{(.*?)\n\}", re.S)
    for p in rust_files():
        m = pat.search(p.read_text())
        if m:
            return m.group(1)
    return None

def carries_turn(msg: str) -> bool:
    body = struct_body(msg)
    return body is not None and re.search(r"\bpub turn\s*:", body) is not None

def field_owner(field: str) -> list[str]:
    """Every struct that declares `[pub] field:` in production code."""
    out: set[str] = set()
    pat = re.compile(r"pub struct (\w+)\s*\{(.*?)\n\}", re.S)
    fpat = re.compile(r"^\s*(?:pub(?:\([a-z]+\))?\s+)?" + re.escape(field) + r"\s*:", re.M)
    for p in rust_files():
        if is_test_file(p):
            continue
        for m in pat.finditer(prod(p)):
            if fpat.search(m.group(2)):
                out.add(m.group(1))
    return sorted(out)

def fn_body(file: str, fn: str) -> str | None:
    """The body of `fn` in `file` (a path suffix like `handlers/work.rs`)."""
    for p in rust_files():
        if not (p.as_posix().endswith("/" + file) or p.name == file):
            continue
        body = prod(p)
        m = re.search(r"\bfn " + re.escape(fn) + r"\b[^\{]*\{", body)
        if not m:
            continue
        depth, j = 0, m.end() - 1
        while j < len(body):
            if body[j] == "{":
                depth += 1
            elif body[j] == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        return body[m.end(): j]
    return None

def ledger_callers(method: str) -> list[tuple[str, str, str]]:
    """(crate, file, enclosing fn) for every production ledger write of `method`."""
    pat = re.compile(r"(?:turn_ledger\s*\.\s*|turn_ledger::)\s*" + re.escape(method) + r"\b", re.S)
    out: list[tuple[str, str, str]] = []
    for p in production_files():
        if p.name == "turn_ledger.rs":
            continue
        body = prod(p)
        for m in pat.finditer(body):
            fns = re.findall(r"\bfn (\w+)", body[: m.start()])
            out.append((crate_of(p), p.name, fns[-1] if fns else "?"))
    return out

_TEST_ROOTS = [ROOT / "crates/slices/jinn-turn-coordinator", ROOT / "crates/slices/jinn-tools", ROOT / "crates/slices/jinn-bot"]
def test_exists(name: str) -> bool:
    pat = re.compile(r"^\s*(?:pub(?:\(crate\))?\s+)?(?:async\s+)?fn\s+" + re.escape(name) + r"\b", re.M)
    return any(pat.search(p.read_text()) for r in _TEST_ROOTS for p in r.rglob("*.rs"))

def handled_by_coordinator() -> list[str]:
    src = (ROOT / "crates/slices" / COORD / "src/coordinator_actor.rs").read_text()
    return sorted({n.split("::")[-1] for n in re.findall(r"\.handles::<([\w:]+)>\(\)", src)})

# ---------------------------------------------------------------- evidence check

def check_pointer(ev: str, where: str) -> str | None:
    """Return None when `ev` holds, else a one-line mismatch."""
    ev = ev.strip()
    if ev in ("—", ""):
        return None
    m = re.fullmatch(r"`([^`]+)` publishes (\w+)(?: ×(\d+))?", ev)
    if m:
        crate, msg, n = m.group(1), m.group(2), int(m.group(3) or 1)
        got = publishers(msg).get(crate, 0)
        return None if got == n else f"{where}: table says `{crate}` publishes {msg} ×{n}; tree has ×{got}"
    m = re.fullmatch(r"`([^`]+)` handles (\w+)", ev)
    if m:
        crate, msg = m.group(1), m.group(2)
        return None if crate in handlers(msg) else f"{where}: table says `{crate}` handles {msg}; its spawn does not declare it"
    m = re.fullmatch(r"`?(\w+) carries turn`?", ev)
    if m:
        msg = m.group(1)
        return None if carries_turn(msg) else f"{where}: table says {msg} carries turn; it has no `pub turn:`"
    m = re.fullmatch(r"`?([\w/]+\.rs)::(\w+)`? calls (\w+)", ev)
    if m:
        file, fn, method = m.groups()
        body = fn_body(file, fn)
        if body is None:
            return f"{where}: `{file}::{fn}` does not exist"
        if not re.search(r"(?:\.|::)" + re.escape(method) + r"\b", body):
            return f"{where}: `{file}::{fn}` does not name `.{method}`"
        return None
    m = re.fullmatch(r"`?([\w/]+\.rs)::(\w+)`? solely (\w+)", ev)
    if m:
        file, fn, method = m.groups()
        body = fn_body(file, fn)
        if body is None or not re.search(r"(?:\.|::)" + re.escape(method) + r"\b", body):
            return f"{where}: `{file}::{fn}` does not name `.{method}`"
        stem = file.split("/")[-1]
        others = [f"{c}:{f}::{g}" for c, f, g in ledger_callers(method) if not (f == stem and g == fn)]
        if others:
            return f"{where}: `.{method}()` is also called by {', '.join(others)}"
        return None
    m = re.fullmatch(r"`?(\w+) only on (\w+)`?", ev)
    if m:
        field, owner = m.groups()
        extra = [o for o in field_owner(field) if o != owner]
        return f"{where}: `{field}` is also declared on {', '.join(extra)}" if extra else None
    m = re.fullmatch(r"`?(\w+) on (\w+)`?", ev)
    if m:
        field, owner = m.groups()
        owners = field_owner(field)
        if owner not in owners:
            return f"{where}: `{field}` is not declared on `{owner}` (found on {owners or 'nothing'})"
        return None
    m = re.fullmatch(r"test (\w+)", ev)
    if m:
        return None if test_exists(m.group(1)) else f"{where}: test `{m.group(1)}` does not exist"
    m = re.fullmatch(r"`?sole publisher (\w+)`?", ev)
    if m:
        pubs = publishers(m.group(1))
        return None if len(pubs) == 1 else f"{where}: table says {m.group(1)} has one publisher; tree has {pubs}"
    return f"{where}: evidence `{ev}` is not in the grammar"

def check_cell(cell: str, where: str) -> list[str]:
    return [e for e in (check_pointer(p, where) for p in cell.split(";")) if e]

MESSAGES: list[tuple[str, str, str, str, str, str]] = [
    # (section, message, emitters evidence, consumers evidence, carries-turn evidence, coordinator response)
    # --- section A ---
    ("A", "EnqueueUserMessage",
     "`jinn` publishes EnqueueUserMessage; `jinn-bot` publishes EnqueueUserMessage ×2; `jinn-discord` publishes EnqueueUserMessage; `jinn-remote` publishes EnqueueUserMessage ×2; `jinn-term` publishes EnqueueUserMessage; `jinn-tools` publishes EnqueueUserMessage ×5; `jinn-workflows` publishes EnqueueUserMessage ×2",
     "`jinn-session-turn` handles EnqueueUserMessage",
     "—",
     "Does not handle. The session actor lands the entry and publishes `DispatchPrepared`."),
    ("A", "DispatchPrepared",
     "`jinn-session-turn` publishes DispatchPrepared ×2",
     "`jinn-turn-coordinator` handles DispatchPrepared",
     "`DispatchPrepared` carries turn",
     "`on_dispatch_prepared` → `dispatch(kind)`: mint, assemble, refuse-or-settle, publish `SendToLlmProvider`. A `FreshUser` with no entry mints nothing."),
    ("A", "EnqueueResumeTurn",
     "`jinn-sidebar` publishes EnqueueResumeTurn",
     "`jinn-session-turn` handles EnqueueResumeTurn",
     "`EnqueueResumeTurn` carries turn",
     "Does not handle. The session actor pushes the entry and publishes `DispatchPrepared` with `PreparedKind::Resume`."),
    ("A", "CancelTurn",
     "`jinn-bot` publishes CancelTurn; `jinn-kernel` publishes CancelTurn ×4; `jinn-remote` publishes CancelTurn; `jinn-tools` publishes CancelTurn; `jinn-watchdog` publishes CancelTurn ×6; `jinn-webui2` publishes CancelTurn",
     "`jinn-inference` handles CancelTurn; `jinn-turn-coordinator` handles CancelTurn",
     "`CancelTurn` carries turn",
     "`on_cancel_turn`: a token that is not the live turn is dropped at debug; otherwise `begin_cancel` → `CancelToolBatch` + synthesized `StreamCompleted(Canceled)`; `StartedAndSettled` settles inline."),
    ("A", "RetryStalledSession",
     "`jinn-watchdog` publishes RetryStalledSession ×2",
     "`jinn-turn-coordinator` handles RetryStalledSession",
     "`RetryStalledSession` carries turn",
     "`on_retry_stalled_session`: token must be live and not draining; publishes `RewindForRetry`, re-dispatches on `RewindApplied`."),
    ("A", "GiveUpProviderRetries",
     "`jinn-watchdog` publishes GiveUpProviderRetries",
     "`jinn-turn-coordinator` handles GiveUpProviderRetries",
     "`GiveUpProviderRetries` carries turn",
     "`on_give_up_provider_retries`: token-gated; `ack_stream_with_calls(End)` + `GiveUpProviderError` to the session actor; `TurnCompleted { Error }`."),
    ("A", "SessionPhaseChanged",
     "`jinn-kernel` publishes SessionPhaseChanged",
     "`jinn-discord` handles SessionPhaseChanged; `jinn-tools` handles SessionPhaseChanged; `jinn-turn-coordinator` handles SessionPhaseChanged; `jinn-webui2` handles SessionPhaseChanged",
     "—",
     "`on_session_phase_changed`: the `Idle` edge drains the session's queue through `dispatch`."),
    # --- section B ---
    ("B", "SendToLlmProvider",
     "`jinn-turn-coordinator` publishes SendToLlmProvider",
     "`jinn-inference` handles SendToLlmProvider; `jinn-session-turn` handles SendToLlmProvider; `jinn-watchdog` handles SendToLlmProvider",
     "`SendToLlmProvider` carries turn",
     "Sole publisher (`dispatch`). Does not handle its own message."),
    ("B", "StreamCompleted",
     "`jinn-inference` publishes StreamCompleted ×4; `jinn-turn-coordinator` publishes StreamCompleted",
     "`jinn-citations` handles StreamCompleted; `jinn-inference` handles StreamCompleted; `jinn-session-turn` handles StreamCompleted; `jinn-turn-coordinator` handles StreamCompleted; `jinn-watchdog` handles StreamCompleted",
     "`StreamCompleted` carries turn",
     "`on_stream_completed`: token-gated; `ack_stream_with_calls` + `Next`; `RuleIntercept`/`RepetitionLoop`/retryable `Error` route to their handlers; otherwise `settle(.., Completion)` stages `End`/`Cancel` until `HistoryFolded`."),
    ("B", "HistoryFolded",
     "`jinn-session-turn` publishes HistoryFolded",
     "`jinn-turn-coordinator` handles HistoryFolded",
     "`HistoryFolded` carries turn",
     "`on_history_folded`: pops the staged settle for `(session, turn)` and runs it — `End` reads the now-final tail, `Cancel` clears the generation the fold finalized."),
    ("B", "StreamToken",
     "`jinn-inference` publishes StreamToken ×2",
     "`jinn-session-turn` handles StreamToken",
     "`StreamToken` carries turn",
     "Does not handle. The session actor appends, admitting by token."),
    # --- section C ---
    ("C", "ToolExecutionCompleted",
     "`jinn-mcp-slice` publishes ToolExecutionCompleted ×4; `jinn-tools` publishes ToolExecutionCompleted ×6",
     "`jinn-citations` handles ToolExecutionCompleted; `jinn-session-turn` handles ToolExecutionCompleted; `jinn-tools` handles ToolExecutionCompleted; `jinn-turn-coordinator` handles ToolExecutionCompleted; `jinn-watchdog` handles ToolExecutionCompleted; `jinn-webui2` handles ToolExecutionCompleted",
     "`ToolExecutionCompleted` carries turn",
     "`on_tool_execution_completed`: `close_call`; an emptied work set settles at once (`ToolClose` has no fold to wait for)."),
    ("C", "RegisterToolBatch",
     "`jinn-tools` publishes RegisterToolBatch",
     "`jinn-turn-coordinator` handles RegisterToolBatch",
     "`RegisterToolBatch` carries turn",
     "`on_register_tool_batch`: `register_and_dispatch` is the coordinator's alone; publishes `ToolBatchRegistered` so the orchestrator runs the batch. `Continue` settles through `continue_tool_loop`."),
    ("C", "ToolBatchRegistered",
     "`jinn-turn-coordinator` publishes ToolBatchRegistered",
     "`jinn-tools` handles ToolBatchRegistered",
     "`ToolBatchRegistered` carries turn",
     "Publishes it. The orchestrator runs the batch it asked to register."),
    ("C", "CancelToolBatch",
     "`jinn-inference` publishes CancelToolBatch; `jinn-turn-coordinator` publishes CancelToolBatch",
     "`jinn-tools` handles CancelToolBatch",
     "—",
     "Publishes it on `on_cancel_turn`; the inference actor also publishes it on a rule intercept. The orchestrator synthesizes one `ToolExecutionCompleted` per open call."),
    ("C", "ToolCallsDispatched",
     "`jinn-tools` publishes ToolCallsDispatched",
     "`jinn-watchdog` handles ToolCallsDispatched",
     "`ToolCallsDispatched` carries turn",
     "Does not handle. The orchestrator publishes it when the batch the coordinator registered is running; the watchdogs arm on it."),
    # --- section D ---
    ("D", "RecordDispatch",
     "`jinn-turn-coordinator` publishes RecordDispatch",
     "`jinn-session-turn` handles RecordDispatch",
     "—",
     "Publishes it. The session actor records the transcript dispatch row."),
    ("D", "RecordTranscriptExport",
     "`jinn-turn-coordinator` publishes RecordTranscriptExport",
     "`jinn-session-turn` handles RecordTranscriptExport",
     "—",
     "Publishes it. The session actor records a transcript export row."),
    ("D", "DrainPendingMutations",
     "`jinn-turn-coordinator` publishes DrainPendingMutations",
     "`jinn-session-turn` handles DrainPendingMutations",
     "`DrainPendingMutations` carries turn",
     "Publishes it. The session actor applies pending history mutations and drains steering."),
    ("D", "AdoptTranscriptEdit",
     "`jinn-turn-coordinator` publishes AdoptTranscriptEdit",
     "`jinn-session-turn` handles AdoptTranscriptEdit",
     "`AdoptTranscriptEdit` carries turn",
     "Publishes it. The session actor adopts the model's transcript edit."),
    ("D", "BuildContinuationFooter",
     "`jinn-turn-coordinator` publishes BuildContinuationFooter",
     "`jinn-session-turn` handles BuildContinuationFooter",
     "`BuildContinuationFooter` carries turn",
     "Publishes it. The session actor builds the continuation footer."),
    ("D", "ContinuationFooter",
     "`jinn-session-turn` publishes ContinuationFooter",
     "`jinn-turn-coordinator` handles ContinuationFooter",
     "`ContinuationFooter` carries turn",
     "`on_continuation_footer`: resumes the staged dispatch with the footer applied."),
    ("D", "LandUserEntry",
     "`jinn-turn-coordinator` publishes LandUserEntry",
     "`jinn-session-turn` handles LandUserEntry",
     "`LandUserEntry` carries turn",
     "Publishes it (`stage_land`) and stages the admitted grant; the session actor pushes the entry and answers `EntryLanded`."),
    ("D", "EntryLanded",
     "`jinn-session-turn` publishes EntryLanded",
     "`jinn-turn-coordinator` handles EntryLanded",
     "`EntryLanded` carries turn",
     "`on_entry_landed`: pops the staged grant for `(session, turn)`; `refused` settles the turn as errored, otherwise `dispatch_admitted(FreshUser)` runs against the history that now holds the entry."),
    ("D", "RewindForRetry",
     "`jinn-turn-coordinator` publishes RewindForRetry",
     "`jinn-session-turn` handles RewindForRetry",
     "`RewindForRetry` carries turn",
     "Publishes it. The session actor rewinds history and answers `RewindApplied`."),
    ("D", "RewindApplied",
     "`jinn-session-turn` publishes RewindApplied",
     "`jinn-turn-coordinator` handles RewindApplied",
     "`RewindApplied` carries turn",
     "`on_rewind_applied`: mints and dispatches the resumed turn after the rewind's history half has landed."),
    ("D", "GiveUpProviderError",
     "`jinn-turn-coordinator` publishes GiveUpProviderError",
     "`jinn-session-turn` handles GiveUpProviderError",
     "`GiveUpProviderError` carries turn",
     "Publishes it. The session actor writes the error entry and drains the queue to the input box."),
    ("D", "SettleTurnHistory",
     "`jinn-turn-coordinator` publishes SettleTurnHistory",
     "`jinn-session-turn` handles SettleTurnHistory",
     "`SettleTurnHistory` carries turn",
     "Publishes it (`settle_history`). The session actor does drain + sweep + `Idle` in one handler."),
    ("D", "RunHandoffFold",
     "`jinn-turn-coordinator` publishes RunHandoffFold",
     "`jinn-session-turn` handles RunHandoffFold",
     "`RunHandoffFold` carries turn",
     "Publishes it. The session actor runs the handoff fold; both handoff flags clear when it is sent."),
    ("D", "FireHandoff",
     "`jinn-turn-coordinator` publishes FireHandoff",
     "`jinn-session-turn` handles FireHandoff",
     "`FireHandoff` carries turn",
     "Publishes it. The session actor writes the handoff marker entry and answers `GateLanded`."),
    ("D", "FireContinuation",
     "`jinn-turn-coordinator` publishes FireContinuation",
     "`jinn-session-turn` handles FireContinuation",
     "`FireContinuation` carries turn",
     "Publishes it. The session actor writes the continuation marker and answers `GateLanded`."),
    ("D", "GateLanded",
     "`jinn-session-turn` publishes GateLanded ×2",
     "`jinn-turn-coordinator` handles GateLanded",
     "`GateLanded` carries turn",
     "`on_gate_landed`: the gate's history half landed; dispatches `Resume` for an `IdleDirect` fire or `ToolContinuation` for a `MidLoop` one. The one place a fired gate dispatches from."),
    ("D", "ContinuationPrepared",
     "`jinn-session-turn` publishes ContinuationPrepared",
     "`jinn-turn-coordinator` handles ContinuationPrepared",
     "`ContinuationPrepared` carries turn",
     "`on_continuation_prepared`: the session actor has prepared a continuation; dispatches it."),
    # --- section E ---
    ("E", "TurnCompleted",
     "`jinn-turn-coordinator` publishes TurnCompleted ×4",
     "`jinn` handles TurnCompleted; `jinn-bot` handles TurnCompleted; `jinn-remote` handles TurnCompleted; `jinn-watchdog` handles TurnCompleted",
     "`TurnCompleted` carries turn",
     "Sole publisher (`settle_end`, `settle_cancel`, `on_give_up_provider_retries`). Outcome read from the history tail at `End`; `Canceled` at `Cancel`."),
    ("E", "PushChatEntry",
     "`jinn-applets` publishes PushChatEntry; `jinn-boot` publishes PushChatEntry ×2; `jinn-bot` publishes PushChatEntry ×4; `jinn-chat-input` publishes PushChatEntry; `jinn-chat-log-view` publishes PushChatEntry; `jinn-config-watch` publishes PushChatEntry; `jinn-export` publishes PushChatEntry ×2; `jinn-inference` publishes PushChatEntry ×3; `jinn-mcp-slice` publishes PushChatEntry; `jinn-model-market` publishes PushChatEntry; `jinn-session-lifecycle` publishes PushChatEntry ×14; `jinn-sidebar` publishes PushChatEntry ×6; `jinn-stream-rule-picker` publishes PushChatEntry; `jinn-turn-coordinator` publishes PushChatEntry; `jinn-watchdog` publishes PushChatEntry ×9",
     "`jinn-session-turn` handles PushChatEntry",
     "—",
     "Publishes it for the stall/give-up marker line the user reads; the session actor writes the entry."),
]

# (ledger method, caller evidence, trigger)
LEDGER_WRITES: list[tuple[str, str, str]] = [
    ("`mint_dispatch_with_stamp`", "`handlers/dispatch.rs::admit` solely mint_dispatch_with_stamp", "every dispatch — `DispatchPrepared`, a resume, a stall/loop/rule retry, a tool-loop continuation"),
    ("`register_and_dispatch`", "`handlers/work.rs::on_register_tool_batch` solely register_and_dispatch", "`RegisterToolBatch` — the orchestrator accepted a batch"),
    ("`ack_stream_with_calls`", "`handlers/work.rs::on_stream_completed` calls ack_stream_with_calls", "`StreamCompleted` with tool calls or a terminal reason"),
    ("`ack_stream_with_calls`", "`handlers/retry.rs::on_give_up_provider_retries` calls ack_stream_with_calls", "`GiveUpProviderRetries` — the provider-error budget is spent"),
    ("`ack_stream_ended`", "`handlers/dispatch.rs::settle_undispatched` solely ack_stream_ended", "a minted turn refused before `SendToLlmProvider`"),
    ("`begin_cancel`", "`handlers/cancel.rs::on_cancel_turn` solely begin_cancel", "`CancelTurn` for the live turn"),
    ("`close_call`", "`handlers/work.rs::on_tool_execution_completed` solely close_call", "`ToolExecutionCompleted` closed the last open call"),
    ("`remove`", "`handlers/settle.rs::settle_history` calls remove", "every `End` and `Cancel` settle drops the session's `TurnFlags` — the coordinator's own map, not the ledger"),
]

# (fields, owner evidence, read by)
STATE: list[tuple[str, str, str]] = [
    ("`handoff_pending`, `handoff_continuation_owed`", "handoff_pending only on TurnFlags; handoff_continuation_owed only on TurnFlags", "`handoff.rs` gate and routing; `settle.rs` fold decision; `dispatch.rs` stamp"),
    ("`continuation_pending`, `continuation_loop_owed`", "continuation_pending only on TurnFlags; continuation_loop_owed only on TurnFlags", "`handoff.rs` gate and routing; `work.rs` `Continue` arm"),
    ("`pending_cancel_drain`", "pending_cancel_drain only on TurnFlags", "`cancel.rs` arms it; `settle.rs` takes it into `SettleTurnHistory.drain_to_input`"),
    ("`pending_sends`", "pending_sends only on CoordinatorActor", "`dispatch.rs` staged continuation, released on `ContinuationFooter`"),
    ("`pending_lands`", "pending_lands only on CoordinatorActor", "`enqueue.rs` stages the admitted grant per `(session, turn)`; released on `EntryLanded`"),
    ("`pending_settles`", "pending_settles only on CoordinatorActor", "`settle.rs` stages `End`/`Cancel` per `(session, turn)`; released on `HistoryFolded`"),
    ("`phase`, `streaming_entry_index`, `streaming_thinking_entry_index`, `streaming_tool_call_indices`", "phase on SessionCoreEphemeral; streaming_entry_index on SessionCoreEphemeral; streaming_thinking_entry_index on SessionCoreEphemeral; streaming_tool_call_indices on SessionCoreEphemeral", "renderer; the coordinator writes `phase` only through `mint_dispatch*` and `SettleTurnHistory`"),
    ("`stream_dispatched_at`, `stream_request_model`", "stream_dispatched_at on SessionCoreEphemeral; stream_request_model on SessionCoreEphemeral", "stale-stream guard (`StreamCompleted` vs `stream_dispatched_at`); cleared by `SettleTurnHistory`"),
    ("`message_queue`", "message_queue on SessionCoreEphemeral", "the coordinator's `Idle` drain and the session actor's enqueue path"),
]

# (scenario, kind, evidence) — the real-bus test that proves it
COVERAGE: list[tuple[str, str, str]] = [
    ("DispatchPrepared — idle-direct send, land in flight, landed", "input", "test idle_direct_send_publishes_one_request_carrying_the_entry"),
    ("DispatchPrepared — resume over standing history", "input", "test resume_publishes_one_request_over_the_standing_history"),
    ("DispatchPrepared — FreshUser without an entry mints nothing", "input", "test fresh_user_without_an_entry_publishes_nothing"),
    ("EntryLanded — refused land settles errored, nothing sent", "input", "test refused_land_settles_errored_without_a_request"),
    ("StreamCompleted — Finished → Succeeded after the fold", "input", "test finished_stream_settles_succeeded_after_the_history_fold"),
    ("StreamCompleted — terminal Error settles at once", "input", "test terminal_error_settles_error_at_once"),
    ("StreamCompleted — retryable Error holds the turn open", "input", "test retryable_error_alone_holds_the_turn_open"),
    ("StreamCompleted — Canceled → Canceled and Idle", "input", "test cancel_mid_stream_completes_canceled_and_returns_to_idle"),
    ("ToolExecutionCompleted — close continues the loop", "input", "test tool_round_register_then_close_continues_the_loop"),
    ("RegisterToolBatch — answers Registered for a live turn", "input", "test register_tool_batch_answers_registered_for_a_live_turn"),
    ("CancelTurn — live turn, mid-stream", "input", "test cancel_mid_stream_completes_canceled_and_returns_to_idle"),
    ("RetryStalledSession — rewind then redispatch under the same turn", "input", "test stall_retry_rewinds_then_redispatches_under_the_same_turn"),
    ("GiveUpProviderRetries — Error settle", "input", "test give_up_after_a_retryable_error_completes_error"),
    ("SessionPhaseChanged — Idle drains the queue", "input", "test idle_edge_drains_the_queued_message_to_the_wire"),
    ("GateLanded — idle-direct fire dispatches once, marker before entry", "input", "test idle_direct_gate_fire_dispatches_once_after_the_marker"),
    ("GateLanded — mid-loop fire dispatches one continuation", "input", "test mid_loop_gate_fire_dispatches_one_continuation"),
    ("HistoryFolded — gates the End settle", "input", "test finished_stream_settles_succeeded_after_the_history_fold"),
    ("RewindApplied — continues the stall retry", "input", "test stall_retry_rewinds_then_redispatches_under_the_same_turn"),
    ("ContinuationPrepared / ContinuationFooter — tool continuation", "input", "test tool_round_register_then_close_continues_the_loop"),
    ("CancelTurn — stale token", "stale", "test stale_cancel_turn_is_dropped"),
    ("RetryStalledSession — stale token", "stale", "test stale_retry_is_dropped"),
    ("GiveUpProviderRetries — stale token", "stale", "test stale_give_up_is_dropped"),
    ("EntryLanded — stale token", "stale", "test stale_entry_landed_is_dropped"),
    ("HistoryFolded — stale token", "stale", "test stale_history_folded_is_dropped"),
    ("GateLanded — stale token", "stale", "test stale_gate_landed_is_dropped"),
    ("RewindApplied — stale token", "stale", "test stale_rewind_applied_is_dropped"),
    ("stall_watchdog — retry reaches the coordinator", "watchdog", "test stall_watchdog_retry_redispatches_the_live_turn"),
    ("provider_error_watchdog — retry reaches the coordinator", "watchdog", "test provider_error_watchdog_retry_redispatches_the_live_turn"),
    ("tool_call_watchdog — cancel settles the live turn", "watchdog", "test tool_call_watchdog_cancel_settles_the_live_turn"),
    ("stuck_loop_watchdog — cancel settles the live turn", "watchdog", "test stuck_loop_watchdog_cancel_settles_the_live_turn"),
    ("stream_rule_watchdog — cancel settles the live turn", "watchdog", "test stream_rule_watchdog_cancel_settles_the_live_turn"),
    ("repeat_tool_call_watchdog — cancel settles the live turn", "watchdog", "test repeat_tool_call_watchdog_cancel_settles_the_live_turn"),
    ("fuzzy_tool_call_watchdog — cancel settles the live turn", "watchdog", "test fuzzy_tool_call_watchdog_cancel_settles_the_live_turn"),
    ("tell_session — run to an idle bot", "caller", "test tell_session_run_to_an_idle_bot_reaches_the_provider"),
    ("tell_session — queued run, drained on Idle", "caller", "test tell_session_queued_run_reaches_the_provider_after_the_busy_turn_ends"),
    ("tell_session — turn to a plain session", "caller", "test tell_session_turn_to_a_plain_session_reaches_the_provider"),
    ("tell_session — interrupt steers the next request", "caller", "test tell_session_interrupt_steers_the_busy_session_into_its_next_request"),
    ("bot trigger — ParentCompleted fires the bot", "caller", "test fired_trigger_dispatch_reaches_the_provider"),
    ("spawn_subagent — the child's run", "caller", "test spawn_subagent_child_run_reaches_the_provider"),
]

# Scenarios the table asserts beyond a single message. These are the
# invariants; a row fails when any pointer does.
SCENARIOS: list[tuple[str, str, str]] = [
    ("Single publisher of `SendToLlmProvider`", "sole publisher SendToLlmProvider", "the coordinator alone dispatches"),
    ("Single publisher of `TurnCompleted`", "sole publisher TurnCompleted", "the coordinator alone settles"),
    ("Single ledger writer", "; ".join(
        f"`handlers/{f}::{fn}` solely {m}" for f, fn, m in [
            ("dispatch.rs", "admit", "mint_dispatch_with_stamp"),
            ("work.rs", "on_register_tool_batch", "register_and_dispatch"),
            ("dispatch.rs", "settle_undispatched", "ack_stream_ended"),
            ("cancel.rs", "on_cancel_turn", "begin_cancel"),
            ("work.rs", "on_tool_execution_completed", "close_call"),
        ]), "every `TurnLedger` write is the coordinator's"),
    ("`StreamCompleted` synthesizers", "`jinn-inference` publishes StreamCompleted ×4; `jinn-turn-coordinator` publishes StreamCompleted ×1", "the inference actor reports; the coordinator synthesizes the `Canceled` report on cancel"),
    ("`CancelTurn` with `TurnToken::default()` is a wildcard", "`handlers/cancel.rs::token_names_live_turn` calls default", "a zero token names whatever is live: Esc on an idle session has nothing to name. Kernel, sidebar, bot and tools publish it; remote and webui2 resolve the live token"),
    ("`StreamCompleted` is stale-gated by `dispatched_at`, not `turn`", "`handlers/work.rs::on_stream_completed` calls dispatched_at", "a completion older than the session's `stream_dispatched_at` is a superseded stream's; the `turn` field is carried but not what is compared"),
    ("Every coordinator input has a real-bus test", "—", "the Coverage table names one test per handled message; `--verify` fails on a handled message without a row"),
]

# ---------------------------------------------------------------- render

SECTION_TITLES = {
    "A": "A. Lifecycle controls — the coordinator's inputs and hand-offs",
    "B": "B. Stream facts",
    "C": "C. Tool facts — work-set inputs",
    "D": "D. History commands — coordinator and session actor",
    "E": "E. Phase projection — the coordinator's outputs",
}

def build() -> str:
    L: list[str] = []
    A = L.append
    A("# The turn coordinator — claims and evidence")
    A("")
    A("Every row is a claim about the turn system; every claim cell carries the")
    A("pointer that holds it up. `doc/gen-turn-coordinator.py` writes this file")
    A("from the table and `--verify` checks each pointer against the tree, both")
    A("ways: a listed emitter must publish and a crate that publishes must be")
    A("listed; a ledger write must be where the table says and nowhere else; a")
    A("flag must live on one struct. The table is the spec. When the code moves")
    A("under it, fix the row deliberately — never regenerate past a failure.")
    A("")
    A("The turn coordinator (`crates/slices/jinn-turn-coordinator`) is the single")
    A("authority on turns: it alone writes the turn ledger, alone publishes")
    A("`SendToLlmProvider`, `TurnCompleted`, and the synthesized")
    A("`StreamCompleted(Canceled)`, and alone holds a turn's lifecycle flags. It")
    A("never writes a chat entry; every history mutation it needs is a command")
    A("to the session actor in `jinn-turn-coordinator-msg`, answered by a fact.")
    A("")
    A("## Messages")
    A("")
    A("Every message that can start, resume, retry, register work into, or end a")
    A("turn carries a `TurnToken`. The coordinator drops one whose token is not")
    A("the live turn, at `debug` — with one exception, recorded under Scenarios:")
    A("a zero token names whatever is live.")
    A("")
    for sec in "ABCDE":
        A("### " + SECTION_TITLES[sec])
        A("")
        A("| Message | Emitters — evidence | Consumers — evidence | Carries turn — evidence | Coordinator response |")
        A("|---|---|---|---|---|")
        for s, m, pe, he, ce, resp in MESSAGES:
            if s != sec:
                continue
            A(f"| `{m}` | {pe} | {he} | {ce} | {resp} |")
        A("")
    A("## Scenarios")
    A("")
    A("Claims that span more than one message. Each is an invariant.")
    A("")
    A("| Scenario | Evidence | Why it holds |")
    A("|---|---|---|")
    for sc, ev, why in SCENARIOS:
        A(f"| {sc} | {ev} | {why} |")
    A("")
    A("## State ownership")
    A("")
    A("| Field | Owner — evidence | Read by |")
    A("|---|---|---|")
    for f, o, r in STATE:
        A(f"| {f} | {o} | {r} |")
    A("")
    A("## Ledger writes")
    A("")
    A("Every `TurnLedger` write method has exactly one production caller, and it")
    A("is in the coordinator. `solely` is the row's guarantee; the tree is")
    A("searched for any other. Test fixtures arrange the ledger directly.")
    A("")
    A("| Method | Caller — evidence | Trigger |")
    A("|---|---|---|")
    for mth, caller, trig in LEDGER_WRITES:
        A(f"| {mth} | {caller} | {trig} |")
    A("")
    A("## Coverage")
    A("")
    A("Every message the coordinator handles, every token-carrying input's stale")
    A("drop, every watchdog's action, and every entry path into a turn from")
    A("outside the turn system is proven on a bus with the session actor spawned")
    A("beside the coordinator — each ending at a request on the wire, a")
    A("`TurnCompleted` outcome, an `Idle` edge, or a proven no-op.")
    A("")
    A("| Scenario | Kind | Proving test — evidence |")
    A("|---|---|---|")
    for subject, kind, test in COVERAGE:
        A(f"| {subject} | {kind} | {test} |")
    A("")
    return "\n".join(L)

# ---------------------------------------------------------------- verify

def verify() -> list[str]:
    errs: list[str] = []
    # 1. every message row: emitters/consumers listed == tree (both ways), carries-turn iff field
    for s, m, pe, he, ce, resp in MESSAGES:
        pubs = publishers(m)
        listed = {}
        for c, n in re.findall(r"`([^`]+)` publishes \w+(?: ×(\d+))?", pe):
            listed[c] = int(n or "1")
        if listed != pubs:
            errs.append(f"{m}: emitters in table {listed} != tree {pubs}")
        hnd = handlers(m)
        listed_h = re.findall(r"`([^`]+)` handles \w+", he)
        if sorted(listed_h) != hnd:
            errs.append(f"{m}: consumers in table {sorted(listed_h)} != tree {hnd}")
        want_c = carries_turn(m)
        if want_c != ("carries turn" in ce):
            errs.append(f"{m}: carries-turn in table {ce!r} != tree {want_c}")
        for fn in re.findall(r"`(on_[a-z_]+)`", resp):
            src = "\n".join(p.read_text() for p in (ROOT / "crates/slices" / COORD / "src").rglob("*.rs"))
            if not re.search(r"\bfn " + fn + r"\b", src):
                errs.append(f"{m}: response names `{fn}`, which does not exist in {COORD}")
    # 2. every evidence pointer in every table resolves
    for sc, ev, _ in SCENARIOS:
        errs += check_cell(ev, f"scenario `{sc}`")
    for f, o, _ in STATE:
        errs += check_cell(o, f"state `{f}`")
    for mth, caller, _ in LEDGER_WRITES:
        errs += check_cell(caller, f"ledger `{mth}`")
    for subject, _, test in COVERAGE:
        errs += check_cell(test, f"coverage `{subject}`")
    # 3. every ledger method with a production caller is in the table
    tabled = set()
    for mth, caller, _ in LEDGER_WRITES:
        tabled |= set(re.findall(r"(?:solely|calls) (\w+)", caller))
    for mth in LEDGER_METHODS:
        if mth not in tabled and ledger_callers(mth):
            errs.append(f"ledger write {mth} has production callers {ledger_callers(mth)} but no row")
    # 4. every handled message has a coverage row
    covered = " ".join(s for s, _, _ in COVERAGE)
    for m in handled_by_coordinator():
        if not re.search(r"\b" + re.escape(m) + r"\b", covered):
            errs.append(f"coverage: handled message {m} has no row")
    # 5. every watchdog actor has a row
    for p in sorted((ROOT / "crates/slices/jinn-watchdog/src").glob("*_watchdog_actor.rs")):
        w = p.name.removesuffix("_actor.rs")
        if not re.search(r"\b" + re.escape(w) + r"\b", covered):
            errs.append(f"coverage: watchdog `{w}` has no row")
    return errs

def main() -> int:
    text = build()
    if "--verify" in sys.argv:
        committed = OUT.read_text() if OUT.exists() else ""
        if committed != text:
            print("doc/turn-coordinator.md is stale: re-run doc/gen-turn-coordinator.py", file=sys.stderr)
            return 2
        errs = verify()
        for e in errs:
            print("VERIFY: " + e, file=sys.stderr)
        print("verify: " + ("OK" if not errs else f"{len(errs)} mismatch(es)"))
        return 1 if errs else 0
    OUT.write_text(text)
    errs = verify()
    for e in errs:
        print("VERIFY: " + e, file=sys.stderr)
    print(f"wrote {OUT.relative_to(ROOT)}; verify: " + ("OK" if not errs else f"{len(errs)} mismatch(es)"))
    return 1 if errs else 0

if __name__ == "__main__":
    raise SystemExit(main())
