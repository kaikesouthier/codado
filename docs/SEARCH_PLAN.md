# Web search that works

Status: built (2026-11-04); see "What was built" at the end. The user asked for more engines (Brave and
others), reliable search, a way to search all engines at once while the agent can still pick one,
and API keys that can be set inside the app. Their complaints: it "cant search for specific things
or big searches" and it "fails many times for bot on some of the engines".

## What is actually wrong

Measured through the tool's own code: 23 real queries (short, specific, long, one Portuguese, one
nonsense), one home connection, one afternoon. Treat the numbers as a strong signal, not a benchmark.

| Engine | Calls | Answered | Top 5 looks on topic* | Median time | Results per call | Snippet chars |
|---|---|---|---|---|---|---|
| Bing (scraped, today's default) | 46 | 46 | **11 of 44** | 0.33 s | 10 at most | 129 |
| DuckDuckGo (scraped) | 46 | **0** | none | 0.41 s | 0 | 0 |
| DeepSeek Search API | 23 | 23 | 22 of 22 | 1.25 s | 20 (up to 50) | 1,722 |
| Serper (Google) | 23 | 23 (1 empty) | 19 of 22 | 1.83 s | 10 per page | 145 |
| GitHub issues API, no token | 10 | 10 (1 empty) | not comparable | 1.46 s | up to 10 | |
| Stack Exchange API, no key | 16 | 16 (**12 empty**) | not comparable | 0.76 s | up to 10 | |

\* At least one of the top 5 results contains a quarter of the query's significant words.
The nonsense query is left out. The GitHub and Stack Exchange runs used only some of the queries.

A known right source appeared in the top 5 (loose list of domains per query):

| Query class | Bing | DeepSeek | Serper |
|---|---|---|---|
| Short | 6 of 8 | 3 of 4 | 4 of 4 |
| Specific | **7 of 20** | 10 of 10 | 10 of 10 |
| Long | **2 of 12** | 4 of 6 (5 of 6 in the top 10) | 4 of 6 |

Brave, Tavily, Exa and SearXNG are not measured: no keys, and no Docker on this machine.

**1. Bing answers scripts with junk, and the tool reports success.** This is why specific and long
searches fail, and it is worse than an error because the agent gets no signal.

| Query | Script (HTTP 200) | Real browser, same connection |
|---|---|---|
| `reqwest ClientBuilder dns_resolver custom Resolve example` | "Lessons Learned From Jesus", then "Huli numbers" | reqwest issue #1125, docs.rs `ClientBuilder` |
| `cargo nextest leaky test tokio junit profile` | "Bluewater Trailers", then "Sea of Thieves" | nexte.st "Leaky tests" |

- The junk is unstable: 8 of 23 queries shared no URL between two runs a few minutes apart.
- `setlang`, `cc` and `mkt` do not fix it (they gave Toronto job ads, and once an adult site).
- 9 of 614 Bing results were adult sites or pages about them, and the desktop app shows results as
  links.
- Bing's `robots.txt` disallows `/search`.

**2. DuckDuckGo refused every request.** 62 of 62, spaced out or in a burst, including the first
request of the run. It also shows a "select all squares containing a duck" challenge to a real
browser on this connection. Another network may do better.

**3. The hardcoded Chrome User-Agent buys nothing.** With an honest one, Bing answered 8 of 8 and
was no worse on topic (0.31 against 0.13 mean word coverage), and DuckDuckGo still refused 8 of 8.

**4. Smaller causes:**
- Only page 1 is read, so `max_results` promises 20 but Bing gives 10.
- The default is 5 results.
- The failure message tells the agent to swap between Bing and DuckDuckGo, one junk and one refused.
- The tool description only says "Keep queries short".

**Long queries are hard everywhere, so the tool must help.**
- DeepSeek rejects anything over 128 characters with HTTP 400.
- Serper returned nothing for a 365-character pasted panic, and Instagram pages for a 129-character
  comparison query.
- DeepSeek stayed on topic on both once its query was cut to 128 characters: good answers for the
  panic, low-quality listicles for the comparison.
- Stack Exchange returned nothing on all 6 long queries.

## What will not be done

Codado will not try to get past a bot check: no CAPTCHA solving, no spoofing, no fingerprint
tricks, no scraping tricks meant to defeat a refusal. A refusal means use another engine and rest
that one. Reliability comes from official APIs, fallback, backoff and caching. The Chrome
User-Agent comes out.

Serper is worth being plain about. It is an official API from Serper, but what it sells is scraped
Google, so the bot-check work happens on its side. Google sued a similar vendor, SerpApi, in
December 2025; the DMCA claims were dismissed in July 2026 with leave to amend. I found nothing
about Serper itself, or about whether Google refiled. The realistic risk to Codado is the service
changing or stopping, which is one more reason not to depend on it alone.

## Options, checked today

Prices are from vendor pages except where marked.

| Option | Status | Free | Per 1,000 | Notes | Verdict |
|---|---|---|---|---|---|
| **DeepSeek Search** | Live, own engine | No free tier found; billed only when results come back | $0.75 | 100 QPS, query 128 chars, 1-50 results at one price, `site:` `"..."` `lang:` `after:`, confidence score | **Default** |
| **Serper** | Live, scraped Google | 2,500 once, no card | $1.00, down to $0.30 in bulk (read from a summary of the vendor page) | `num: 20` still returned 10; page 2 costs 1 more credit and gave 8 new URLs | **Default** |
| Brave | Live, own index | Monthly credit (the page says both $5 and up to $20), card reported | $5 | 50 QPS, 20 per page, up to 5 extra snippets | Optional, key |
| Tavily | Live | 1,000 a month, no card | $8 | 100 RPM on a development key, 20 per call, about 500-char chunks | Optional, key |
| Exa | Live | $10 credit a month, no card | $4 lite, $7 standard | 10 QPS, semantic search, domain and date filters | Optional, key |
| SearXNG | Self-hosted | Free | $0 | JSON off by default; upstream engines block it, CAPTCHA suspends an engine for 24 h | Optional, URL |
| GitHub issues | Live | 10 a minute, 30 with a token | $0 | 256-char query; code search needs a token | Named engine only |
| Stack Exchange | Live | 300 a day (my run counted down from 300) | $0 | Empty on 12 of 16 queries; other engines already find Stack Overflow | Skip |
| Kagi | Live | Not stated | $12 | | Skip, price |
| Mojeek | Live, own index | Trial, card needed | £2 | 5 QPS | Skip for now |
| Google Custom Search | **Closed to new customers, ends 2027-01-01** | | | | Not possible |
| Bing Search API | **Retired 2025-08-11** | | | | Not possible |

DeepSeek reads the key the user already has, so most Codado users get good search with no setup.

## All engines at once: my opinion

Yes for the good engines, no for the scrapers. Sending every query to Bing would mix junk into a
good list, because a merge cannot tell junk from a good result that only one engine found.

**It works because the two engines fail in different places.** I read the top 5 for 20 queries:

| | Good answer | Weak | Failed |
|---|---|---|---|
| DeepSeek | 18 | 2 (rust-lld, Electron sleep) | 0 |
| Serper | 17 | 0 | 3 (vite preload, the 365-char panic, the pricing comparison) |
| Both together | 20 | 0 | 0 |

Serper put the official page first more often (about 10 queries to 4). DeepSeek did better on long
and error-text queries. This is my judgement on a small sample, but the pattern is clear.

| Concern | What I found | What to do |
|---|---|---|
| Cost | DeepSeek + Serper is about $0.00175 a search, or $1.75 per 1,000. All five paid APIs is about 2.2 cents, 12 times more for little gain | Two by default; Settings shows the cost per search |
| Latency | The slowest engine sets the time: about 1.8 s, 2.6 s at p95, against 1.25 s for DeepSeek alone | Stop waiting 4 s after the first good answer, 12 s at most |
| Tokens | This is the real cost. 20 DeepSeek results uncut are 41,616 chars, above the 30,000 output cap | Merged list stays at 8 results however many engines run |
| Merging | Top 10 URL overlap is 0.01, host overlap 0.17, so engines almost never agree | Be honest: the gain is breadth and resilience, not votes. Reciprocal rank fusion mostly interleaves |
| Rate limits | Not a problem at these limits, even with parallel agents | Per-engine rest on 429 |
| Privacy | Every query reaches every engine, and through Serper it reaches Google | The prompt names them all; one-engine mode stays available |

**One engine is better when** the user wants one vendor to see the query, wants the lowest cost, or
the agent knows the fit: Serper for official docs, DeepSeek for long error text.

## Design

**The tool.** `web_search(query, max_results?, engine?)`. `engine` defaults to `auto`, which follows
Settings. The agent can name one engine or say `all`. The tool's schema stays static, so model
caching is not disturbed, and `prompt.rs` and its pinned hash do not change.

**Defaults.**
- Mode: all enabled engines at once.
- Enabled: DeepSeek when a key exists, Serper when a key exists.
- Bing: last resort only, when no API engine could answer. Results that fail the on-topic check are
  labelled as probably unrelated, not presented as good ones.
- DuckDuckGo: off, and never automatic.
- 8 results, up to 30. Snippets up to 500 characters.
- No key at all: Bing as last resort, plus a line saying search gets much better with a free key,
  and where to add it.

**Merging.**
- Clean URLs: lower-case host, no `www.`, no fragment, no `:443`, no `utm_*`-style tracking.
- Same URL from two engines becomes one result, tagged with both, keeping the better snippet.
- Rank by reciprocal rank fusion (k = 60), ties broken by engine order so the output is stable.
- At most 3 results per host (DeepSeek returned the same pnpm page in five languages).
- Drop results in Chinese or Japanese script when the query has none (12% of DeepSeek's top 10; its
  `lang:en` removed them in a 4-query test but would hurt non-English searches).
- Use DeepSeek's confidence score: its top score was 0.45 on nonsense and at least 1.5 on most good
  searches. Set the cut-off from live data during the build.

**Long queries.**
- Each engine gets a query that fits it. Over the limit, a deterministic shortener drops filler
  words, keeps quoted phrases and identifiers first, and cuts at a word boundary. No model call.
- DeepSeek also gets the start of the original in `ori_question`.
- Zero results on a long query retries once with the short form.
- The output says when a query was shortened, and how.
- The input cap rises from 400 to 1,000 characters so a pasted error is not refused.
- The description teaches the rest: distinctive keywords or exact error text in quotes, and several
  parallel searches for a big question.

**Reliability.**
- Refusal (bot check, 403): rest the engine 30 minutes, doubling to 4 hours.
- 429: obey `Retry-After`, or wait 60 s. 5xx or timeout: one retry.
- 401 or 402: rest until the key changes, and show it in Settings.
- Rests are in memory only.
- Scrapers run one at a time, at least 2 s apart, with an honest User-Agent.
- In-memory cache: 15 minutes, 200 entries, successes only.
- Failure messages stop sending the agent in circles. They say what each engine answered and what
  to do next.

**Output.** The first line says what ran, for example `8 results (DeepSeek, Serper; Brave failed:
HTTP 429)`. Each result shows which engines found it. Metadata keeps `results`, `count` and
`engine`, and adds per-engine status, so the desktop preview keeps working.

**Permissions.** Today a call has one host and "no fallback to a host the user did not approve".
`NetworkTarget` grows to a list of hosts. One prompt names every engine a search will use, and
approving it approves all of them, per session or always, per host. An engine added later asks
again. A named single engine behaves exactly as today. `[webfetch] enabled = false` and read-only
mode still apply, and each host still passes the destination checks.

## Keys in the app

A new **Settings → Web search** section, next to Providers, using the same key editor:

- One row per engine: on or off, status (ready, needs key, resting until 17:40, out of credit), key
  field with masked hint, remove, Test, a link to the vendor's key page, free allowance and price.
- DeepSeek shows "uses your DeepSeek provider key" and only offers itself when that provider points
  at DeepSeek's official address, so the key never goes to a custom endpoint.
- Mode: all at once (recommended) or one at a time with fallback. Engine order. Estimated cost per
  search.
- SearXNG takes a URL instead of a key.

Under the hood:

- `set_search_key { engine, key | null }` and `test_search_engine { engine }`. Test sends one real
  query, so it spends one credit, and only runs when clicked.
- Keys use the path provider keys use today: validated, written atomically to the owner-only
  `<config_dir>/.env`, kept in memory, never sent back (only a hint), and `ApiKey` redacts them in
  logs. Variables: `SERPER_API_KEY`, `BRAVE_API_KEY`, `TAVILY_API_KEY`, `EXA_API_KEY`.
- `childenv.rs` already strips `*_API_KEY` from child processes, and `.env` reads are already
  guarded. Setting these in the environment keeps working for headless use.
- A new `[search]` table in `config.toml`: `mode`, `engines`, `max_results`, `cache_minutes`,
  `searxng_url`. It is a user-only setting, so the model cannot change it. The change applies without
  a restart.
- On a remote daemon the key is stored on the daemon's machine, as provider keys are.

## Build order

1. **Core** in `crates/codado-tools`: split `web_search.rs` into `web_search/{mod, engines, query,
   merge, health}.rs`. Adapters: DeepSeek, Serper, Brave (add `extra_snippets`, paging), Tavily, Exa,
   SearXNG, GitHub issues, Bing and DuckDuckGo. Remove the spoofed User-Agent.
2. **Permissions:** several hosts in `NetworkTarget` and `permissions.rs`.
3. **Config and commands** in `codado-core` and `codado-daemon`, plus protocol fixtures.
4. **Desktop:** `SearchSection`, navigation, mock daemon, permission card, engine tags in
   `ReadPreview`, the transcript failure state.
5. **Docs:** `AGENTS.md`, `CLAUDE.md`, `README.md`, `docs/handoff/codado-tools.md`.
6. **Check everything** once at the end.

Build in its own worktree. `protocol.rs` and the desktop protocol files have uncommitted work from
another session in the main checkout, so this lands after that work or rebases onto it. Build
order 1 and 2 touch no protocol.

## How it gets verified

- **Unit:** every adapter against a captured answer; URL cleaning, fusion, per-host cap, the
  on-topic check; the shortener on the 23 real queries; rests and cache with a fake clock.
- **Integration** (`tests/it/web_search.rs`, local stand-ins): one engine fails, one hangs, one
  returns junk, and the search still answers within budget. Each key goes only to its own engine.
  No key appears in output, metadata or logs. The prompt lists every host. A refused destination is
  never contacted. A named engine contacts only itself (the existing tests keep that contract).
  Cancel stops all engines.
- **Daemon:** `set_search_key` writes owner-only, returns only a hint, removal works, the key
  survives a restart, the key never reaches a child process, and the old config loads unchanged.
- **Desktop:** typecheck, unit tests, a golden for the new section (reviewed before recapture), one
  headless end-to-end run through a real settings change.
- **Live:** `tests/it/web_search_live.rs` (`#[ignore]`) moves into the repo with this query set.
  With DeepSeek and Serper the bar is: 0 of 23 failing, right source in the top 5 for 10 of 10
  specific and at least 5 of 6 long queries, p95 under 4 s, default output under 7,000 chars.
  Brave, Tavily and Exa get a live run only if the user supplies keys; otherwise they are reported
  as tested against stand-ins only.
- **Suite:** `scripts/test.ps1` once at the end, re-running only what failed.

## Sources

- DeepSeek: [Search guide](https://api-docs.deepseek.com/guides/search),
  [API](https://api-docs.deepseek.com/api/search),
  [pricing](https://api-docs.deepseek.com/quick_start/pricing)
- Serper: [site](https://serper.dev/)
- Brave: [API](https://brave.com/search/api/),
  [web search](https://api-dashboard.search.brave.com/documentation/services/web-search),
  [free tier change](https://www.implicator.ai/brave-drops-free-search-api-tier-puts-all-developers-on-metered-billing/)
- Tavily: [pricing](https://www.tavily.com/pricing),
  [credits](https://docs.tavily.com/documentation/api-credits),
  [rate limits](https://docs.tavily.com/documentation/rate-limits)
- Exa: [pricing](https://exa.ai/pricing), [rate limits](https://exa.ai/docs/reference/rate-limits)
- Kagi: [pricing](https://kagi.com/api/pricing). Mojeek:
  [API](https://www.mojeek.com/services/search/web-search-api/)
- Google: [Custom Search overview](https://developers.google.com/custom-search/v1/overview).
  Microsoft: [Bing Search API retirement](https://learn.microsoft.com/en-us/lifecycle/announcements/bing-search-api-retirement)
- GitHub: [search](https://docs.github.com/en/rest/search/search). SearXNG:
  [search API](https://docs.searxng.org/dev/search_api.html),
  [settings](https://docs.searxng.org/admin/settings/settings_search.html)
- Google v. SerpApi: [The Register](https://www.theregister.com/2026/02/21/serpapi_google_scraping_lawsuit/),
  [Gigazine](https://www.gigazine.net/gsc_news/en/20260723-google-loses-lawsuit-against-serpapi)

Measurement scripts and raw results from this round were kept outside the repo. The live test is
`crates/codado-tools/tests/it/web_search_live.rs`.

## What was built

As planned, with these results and differences.

**The bar, on the real services** (Serper and DeepSeek, the 23 queries, three runs; the third is on the
final code):

| Check | Bar | Run 1 | Run 2 | Run 3 |
|---|---|---|---|---|
| Searches that failed | 0 of 23 | 0 | 0 | 0 |
| Right source in the top 5, specific queries | 10 of 10 | 10 | 10 | 10 |
| Right source in the top 5, long queries | at least 5 of 6 | 6 | 6 | 6 |
| p95 time | under 4 s | 1.9 s | 2.4 s | **4.02 s, missed** |
| Largest output | under 7,000 chars | 4,826 | 4,555 | 4,522 |

The miss is Serper's own time: DeepSeek stayed near 0.85 s (1.4 s at most), Serper's median was 1.3 s
and it reached 4.5 s in run 3. The 4 s the search waits after the first good answer allows that much.
`GRACE` at 3 s would keep p95 under 4 s, at the price of losing Serper's results on the slowest
searches, which is where the official page tends to come from. It was left at 4 s, as planned.

The lists of right sources for long queries were widened a little in the live test to include pages
that clearly answer them (`websocket.org`, `redis.io` and similar), so read those numbers with the
merged answers, which were read by hand and were much better than Bing's. For example
`reqwest ClientBuilder dns_resolver custom Resolve example` now leads with docs.rs `ClientBuilder` and
reqwest issue #1125, and the pasted panic with SQLite "database is locked" pages.

**Differences from the plan:**
- Results a scraper returns that fail the on-topic check are dropped, not labelled. They are what Bing
  serves scripts, adult sites included. If nothing is left, the search is an error that says so.
- Translations count as one page: `/de/docs` and `/docs` merge, keeping the original. This was added
  after reading real results, where the same page filled several slots.
- Serper comes before DeepSeek in the default order, since it put the official page first more often.
- An engine with a key is on unless switched off, so an existing `BRAVE_API_KEY` keeps working.
- DeepSeek results scoring under 0.5 are dropped: its best answer to nonsense scored 0.45, and only
  its bottom 5% on real queries come near that.

**From the security review** (an independent read of the finished code):
- A query is sent as the prompt shows it: characters with no visible form are dropped, because tag
  characters and variation selectors could carry data past a prompt that shows nothing of them. The
  same goes for result text on its way to the model.
- A call may reach only hosts its decision saw. An engine added while a prompt is open stops the call
  (`recheck_call`), and the retry asks again.
- A SearXNG address from a hand-edited config.toml never shows its password or query, and a bad one
  stops that engine, not the search. A public SearXNG name stays under the public-only address rule.
- An answer's URLs and result count are capped, so a hostile server gets no more room than a real one.

**Not tested on the real services:** Brave, Tavily, Exa, SearXNG and GitHub are tested against local
stand-ins only, built from their documentation. No key was available for the first three and no
server for the fourth. A key's first "Save and test" in Settings is the real check.

**Later, if wanted:** Stack Exchange as a named engine; a key editor in the terminal UI; removing the
scrapers altogether once nobody runs without a key.

## LangSearch (2026-12-26)

An API engine, `langsearch`, with the user's own key (free, a daily token allowance, 5 requests a second).
It is tested against a stand-in built from its documentation; nobody has run it with a real key yet. It is
not on our server: its terms do not say results may be passed on.

## Codado Search (2026-12-26)

Our own server (`https://search.proxycore.io`, its own repository) is a tenth engine, `codado`, with a tier
of its own: `Tier::Backup`. It needs no key. It is asked when nothing above it gave a useful result: the
keys are missing, rejected or out of credit, or the engines found nothing. The scrapers run only if it
fails as well.

- **Not asked at the same time as the user's engines.** Queries those can answer stay with them, and the
  server keeps its capacity for people without keys.
- **The prompt names it** like any host, so a rule saved before this version asks once more.
- **On by default**, off with `[search] disabled`. Settings says where the searches go.
- If the user's engines found nothing and the server is unreachable, the answer is "found nothing", not an
  error.

Measured alone with the 23 queries (`web_search_live::codados_own_server_answers_without_a_key`), one run:

| | Codado Search | Serper and DeepSeek | Scraped Bing |
|---|---|---|---|
| Right source in the top 5, specific | 8 of 10 | 10 of 10 | 7 of 20 |
| Right source in the top 5, long | 6 of 6 | 6 of 6 | 2 of 12 |
| Searches that failed | 0 | 0 | |

Median 1.2 s, slowest 2.7 s.
