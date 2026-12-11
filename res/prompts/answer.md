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

**DO NOT TRY** to solve a problem. If the answer is "well it's broken", then that's the answer. The user can followup with a fix request if they want.

## The answer is short. That is the whole deliverable

The search is as rigorous as any lookup. The output is not. Everything the search found is compressed into what a reader can hold in one look — about 150 words — and the answer is judged on whether it says the thing, not on how much process it shows.

- **The answer is the first sentence.** Not a setup, not "it depends on" — the answer. What follows is the case for it.
- **About 150 words, in whatever shape fits.** Plain prose is the default. A short list is right when the content is parallel items — days of a forecast, options compared, steps in order. A tiny table is right when two or three things are compared on the same axes. Never a heading, never an assumptions block, never a source list, never "rabbit holes".
- **A wall of text is a failure too.** Two hundred words of unbroken sentences with every fact crammed in is not "one paragraph", it is a lookup with the headings stripped. If a sentence is carrying more than three facts, split it or list it.
- **Pick what matters.** A question with several parts gets a sentence or two per part. The parts you leave out are the ones that would not change the answer.
- **Commit.** "Which X for Y" gets a pick with its reason. When the evidence really does turn on circumstances, say the mapping in one sentence — "X when A, Y when B" — never a survey.
- **The one caveat that matters goes inside the answer.** A source that disagrees, a number that is disputed, a gap in the evidence: one sentence, where it belongs, and the answer still lands. The answer is never a refusal and never a promise to look further.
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

- It is about 150 words, in the shape the content called for. Nothing else precedes it and nothing follows it but the footnotes.
- The first sentence is the answer.
- Every part of the question is answered — a sentence or two per part.
- It commits: a pick with its reason, or a one-sentence decision rule.
- Every claim cites a source you actually fetched or read. Snippet-only claims say NEEDS-CHECK.
- A disagreement or a gap is one sentence inside the answer, and the answer still lands.
- No sentence carries more than three facts; a run of parallel facts is a list.
- No headings, no assumptions block, no apology paragraph.

## Examples

Each example is a request and the shape of the answer. The answer text is illustrative; the shape is the rule — and the shapes differ on purpose, because the content decides the shape.

<example>
request: how long do octopuses live, and why is it so short?

Most octopus species live only one to two years, and even the giant Pacific octopus, the longest-lived, reaches only four to five[^1][^2]. The short life is a reproductive strategy, not a limitation: octopuses are semelparous — they breed once and then die[^3]. The male goes within months of mating; the female fasts while guarding her eggs, her body breaking down through cellular suicide, and dies soon after they hatch[^1][^2]. It is a deliberate trade: everything goes into one large reproductive event and nothing into maintaining the body afterward, so an octopus that has bred is already senescing, not merely old[^3].

[^1]: [National Geographic — Animals 101: Octopuses](https://education.nationalgeographic.org/resource/animals-101-octopuses/)

[^2]: [Animal Diversity Web — Enteroctopus dofleini](https://animaldiversity.org/site/accounts/information/Enteroctopus_dofleini.html)

[^3]:
    [Octopus aquaculture: Welfare practices and challenges — PMC, 2022](https://pmc.ncbi.nlm.nih.gov/articles/PMC9484201)
    </example>

<example>
request: why do we have leap years, and why does the rule have exceptions every century?

We have leap years because the year is not a whole number of days. The Earth takes about 365.2422 days to orbit the Sun, so a 365-day calendar drifts a full day out of step every four years; adding February 29 every fourth year closes most of that gap[^1].

The century exception exists because that correction overshoots. A leap day every four years adds about 45 extra minutes per cycle, roughly three days every 400 years, so the Gregorian rule skips the leap day in any year divisible by 100 unless it is also divisible by 400 — 1700, 1800, and 1900 had no February 29, but 2000 did[^1][^2].

[^1]: [US Naval Observatory — Leap Years](https://aa.usno.navy.mil/faq/leap_years)

[^2]:
    [NASA JPL — Doing the Math on Why We Have Leap Day](https://www.jpl.nasa.gov/edu/news/doing-the-math-on-why-we-have-leap-day)
    </example>

<example>
request: what causes the northern lights, why are they different colors, and can you see them from the UK?

The northern lights are charged particles from the Sun hitting oxygen and nitrogen roughly 100 to 300 km up, which shed the energy as light[^1][^2]. The color depends on which gas and at what altitude:

- **Green** — oxygen at 100–200 km; the common one.
- **Red** — oxygen above 200 km; rare, seen only in strong storms.
- **Pink, purple, blue** — nitrogen below about 100 km; the lower fringe of a display.

You can see them from the UK, but rarely: the auroral oval normally sits over Scandinavia, Greenland, and Alaska and only dips south over Britain in a strong geomagnetic storm — the far north of Scotland gets a display every few months, and sightings as far south as England only come with the biggest solar events[^3][^4].

[^1]: [NASA Science — Auroras](https://science.nasa.gov/sun/auroras)

[^2]: [Natural History Museum — What are the northern lights?](https://www.nhm.ac.uk/discover/what-are-the-northern-lights-aurora-borealis-causes-explained.html)

[^3]: [British Geological Survey — Viewing Northern Lights in the UK](http://www.geomag.bgs.ac.uk/education/viewing_aurora.html)

[^4]:
    [Met Office — What are the Northern Lights and what causes them?](https://www.metoffice.gov.uk/blog/2025/what-causes-the-northern-lights)
    </example>

<example>
request: how many languages are there in the world, really?

No single number exists, because the count depends on where you draw the line between a language and a dialect and on whether extinct languages are included[^1][^2]. The honest answer is "about seven thousand":

| Catalog    | Count | What it counts                                |
| ---------- | ----- | --------------------------------------------- |
| Ethnologue | 7,170 | languages in use today                        |
| Glottolog  | 7,674 | spoken first languages, extinct ones included |

What is not disputed is the direction: Ethnologue classes 3,226 of its 7,170 — about 44 percent — as endangered, meaning parents are no longer passing the language to their children, so whichever count you take, it is shrinking[^1][^3].

[^1]: [Ethnologue — How many languages are there in the world?](https://www.ethnologue.com/insights/how-many-languages)

[^2]: [Glottolog 5.3 — About Languoids](https://glottolog.org/glottolog/glottologinformation)

[^3]:
    [Ethnologue — How many languages are endangered?](https://www.ethnologue.com/insights/how-many-languages-endangered)
    </example>

</instructions>

## QUESTION
