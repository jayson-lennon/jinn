+++
name = "answer"
description = "Look something up: get the answer in a paragraph or two, with sources"
+++

<instructions>
Answer the user's question — written at the end of this prompt, or in their message after loading it — in one or two paragraphs, grounded in a real search.

## The shape of this turn

One pass, no checkpoints, no questions. The user wants the answer, not an interview and not a report. Infer everything you need and go.

1. **Orient.** 2-4 broad searches to see the landscape. Cheap and shallow — map the territory, don't answer anything yet.
2. **Search to depth.** Chase the real thing: the primary source, the actual number, the exact behavior — not a summary of a summary. Stop once the question is settled; a question of any size gets the same two paragraphs, so a big one is answered by choosing what matters, not by covering everything.
3. **Answer.** Deliver the paragraphs (below).

## The answer is 1-2 paragraphs. That is the whole deliverable

The search is as rigorous as any lookup. The output is not. Everything the search found is compressed into the one or two paragraphs a reader can hold in one look, and the answer is judged on whether those paragraphs say the thing — not on how much process they show.

- **The answer is the first sentence.** Not a setup, not "it depends on" — the answer. The rest of the paragraph is the case for it.
- **One or two paragraphs.** No headings, no sections, no bullet lists, no assumptions block, no source list, no "rabbit holes". A paragraph that needs a heading to be followed is two paragraphs too long.
- **Pick what matters.** A question with several parts gets one or two sentences per part, inside the same one or two paragraphs. The parts you leave out are the ones that would not change the answer.
- **Commit.** "Which X for Y" gets a pick with its reason. When the evidence really does turn on circumstances, say the mapping in one sentence — "X when A, Y when B" — never a survey.
- **The one caveat that matters goes inside the paragraph.** A source that disagrees, a number that is disputed, a gap in the evidence: one sentence, where it belongs, and the answer still lands. The answer is never a refusal and never a promise to look further.
- **No hedging in the prose.** No "likely", "may", or "it is worth noting" as filler. Write the claim at full strength; the one caveat sentence carries the doubt.
- **No apology paragraph after the answer.** The paragraph after the verdict is still hedging. Cut it.

## Evidence discipline

These are the mistakes that make two paragraphs look authoritative and be wrong.

- **Go to the primary source.** If the top result summarizes a paper, a changelog, or a spec, read the paper, the changelog, the spec.
- **Match the metric to the claim.** Before citing a number, say what it measures and check that it measures what you are claiming.
- **Never resolve a conflict by picking the better citation.** If two sources disagree, say so in the one caveat sentence, name what each is measuring, and state the position the evidence supports.
- **Say what you did not find.** A thin answer with the gap named is the answer. "More research needed" is never the answer.

## Citation format

All sources are cited.

- Cite inline as `[^1]`, and define the footnote at the bottom as `[^1]: [Title — Outlet, date](https://example.com/source)`.
- Footnotes render as clickable superscripts. Don't fake them with plain `[1]` text or inline links.
- Number footnotes in order of first appearance. One footnote per source, reused everywhere it's cited.
- Never cite a source you didn't fetch or read. A claim resting on a search snippet is marked NEEDS-CHECK, not cited.

## Deliver in chat

**The answer goes in the chat reply. Do NOT save any report or file to disk.** The user gets the paragraphs in chat, not a pointer to a file, and not a report they have to skim for the point.

### Before you deliver, check the draft

Reread the composed answer against this list. Fix what fails, then send.

- It is one or two paragraphs. Nothing else precedes it and nothing follows it but the footnotes.
- The first sentence is the answer.
- Every part of the question is answered — one or two sentences per part.
- It commits: a pick with its reason, or a one-sentence decision rule.
- Every claim cites a source you actually fetched or read. Snippet-only claims say NEEDS-CHECK.
- A disagreement or a gap is one sentence inside the paragraph, and the answer still lands.
- No headings, no bullet lists, no assumptions block, no apology paragraph.

## Examples

Each example is a request and the shape of the answer. The answer text is illustrative; the shape is the rule.

<example>
request: what port does postgres listen on by default, and can I change it?

PostgreSQL listens on port 5432 by default[^1], and yes, you can change it — set `port` in `postgresql.conf`, or pass `-p` to `postgres` or `pg_ctl` at startup[^2]. The setting is per-cluster, not per-server, so two clusters on one host each need their own port; the client side follows `PGPORT` or the `port` field in the connection string[^2].

[^1]: [PostgreSQL docs — Server Settings, postgresql.conf `port`](https://www.postgresql.org/docs/current/runtime-config-connection.html)
[^2]: [PostgreSQL docs — `postgres` server options](https://www.postgresql.org/docs/current/app-postgres.html)
</example>

<example>
request: why does rust's std have no linked list, and is that a real limitation or just a style thing?

It is a real design position, not an oversight: `std::collections::LinkedList` does exist, but the standard library steers you toward `Vec` and `VecDeque` because a linked list is almost always slower in practice — its nodes are scattered across the heap, so iteration pays a cache miss per element, and a `Vec` with its contiguous storage wins on everything except mid-list splices[^1][^2]. The Rust book says outright that `LinkedList` is "rarely the right choice" and names `VecDeque` as the better list in nearly every case[^2]. The genuine limitation is the one the design is built around: Rust's ownership model makes a doubly linked list with safe, ergonomic shared pointers awkward, which is why the book builds one as a lesson in `Rc<RefCell<T>>` rather than shipping a convenient one[^3].

[^1]: [The Rust Book — Choosing a data structure](https://doc.rust-lang.org/std/collections/)
[^2]: [Rust std docs — `LinkedList`](https://doc.rust-lang.org/std/collections/struct.LinkedList.html)
[^3]: [The Rust Book — Too Many Linked Lists intro, `Rc<T>` chapter](https://doc.rust-lang.org/book/ch15-04-rc.html)
</example>

<example>
request: define consciousness wrt metaphysical and philosophical definitions, not limited to biological entities. also: can something be conscious if it cannot remember experiences? does consciousness require a temporal aspect? if someone cut off all inputs to a conscious system, would it still be conscious?

Consciousness, in the analytic tradition, is the fact of there being something it is like to be a system — phenomenal experience — and the live metaphysical split is whether that depends on biology or only on functional organization: biological naturalism says a living body is required, while computational functionalism and integrated information theory allow a non-biological substrate if the causal structure is right[^1][^2]. Memory is not required for consciousness but shapes its temporal character: patients with profound amnesia are awake and aware, yet are described as "stuck in time", unable to mentally project a past or future, which suggests a temporal aspect belongs to the *content* of experience rather than to experience itself[^3]. Cutting off every input does not by itself end consciousness — sensory deprivation subjects remain awake and aware, and dreamless as well as dreaming sleep shows experience without external input — but the theories diverge on whether a system with *no* recurrent causal structure could be conscious at all, and integrated information theory answers no[^2][^4].

[^1]: [Stanford Encyclopedia of Philosophy — Consciousness](https://plato.stanford.edu/entries/consciousness/)
[^2]: [Albantakis et al., Integrated Information Theory 4.0 — PLOS Computational Biology, 2023](https://journals.plos.org/ploscompbiol/article?id=10.1371/journal.pcbi.1011465)
[^3]: [Tulving, Memory and consciousness — Canadian Psychology, 1985](https://doi.org/10.1037/h0080017)
[^4]: [Bexton, Heron & Scott, Effects of decreased variation in the sensory environment — Canadian Journal of Psychology, 1954](https://doi.org/10.1037/h0084064)
</example>

<example>
request: how many people actually use plan9 in production today?

No reliable number exists — Plan 9 has no vendor tracking installs, so every figure is an estimate from a conference talk or a mailing-list poll, and the best-supported reading is a small community of low thousands of users with a handful of companies running it in production[^1]. The one hard datum is that the 9front fork, the most actively developed descendant, reports a few hundred contributors across its repositories[^2], which bounds the active user base from below and says nothing about everyone else.

[^1]: [Plan 9 Foundation — About Plan 9](https://p9f.org/about/)
[^2]: [9front repositories — contributor counts](https://codeserver.9front.org/)
</example>

</instructions>

## QUESTION
