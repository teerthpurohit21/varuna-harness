# plan.md — Narada native web research · APPROVED

**State file.** The user approved the Narada capability and its expanded
scope on 2026-09-07: retrieval plus domain mapping, trusted custom hooks,
authenticated sessions/cookies, proxies, advanced browser arguments, and
owner-approved private-network targets. On 2026-12-28 the user approved the
retrieval design for the Rust build: a native tier by default and Crawl4AI as
an optional container (`decisions.md`). This plan defines the capability
without weakening Varuna's permission, project-trust, untrusted content,
secret-redaction, or sandbox invariants.

## Decision

Narada is Varuna's native, provider-neutral web-research surface. It exposes
`web_search`, `web_fetch`, and `domain_map` as normal `ToolCall`s. A search
adapter gets ranked public-web candidates; a retriever turns selected pages
into bounded, cited Markdown. Search and retrieval are separate traits, so
each stays independently replaceable. No engine's API is exposed directly to
a model.

## Retrieval tiers

1. **Native, the default.** In process: `reqwest` and Narada's own reduction
   of HTML to Markdown. No Python, no browser, no container. It does not run
   a page's JavaScript, and says so when a page comes back empty.
2. **Rendered, optional.** Crawl4AI in its own container, pinned by digest,
   reached over local HTTP. It is never linked into the binary and never
   required. When it is absent the tier reports *unavailable*, never a failed
   fetch. The container is started, killed and reaped by the process guard.

Every result names the tier that produced it. A page is sent to the rendered
tier only when the native one cannot read it or the user asks for it.

## Discovery routing

Narada selects a discovery provider by declared capability rather than by a
provider name embedded in the loop. Its default order is:

1. **Connected-provider grounding.** When a selected model backend's resolved
   credential and official API both declare a usable web-search/grounding
   capability, Narada calls that sanctioned provider tool, captures its cited
   sources, and may retrieve selected pages itself. An ordinary
   ChatGPT/Claude subscription is not assumed to be an API credential or to
   confer this capability; it is usable only after the account integration and
   provider terms explicitly establish it.
2. **Self-hosted SearXNG.** If no eligible provider capability is available,
   use an operator-configured local or self-hosted SearXNG JSON endpoint. This
   is the no-Narada-key general-search fallback; its instance, upstream engines
   and availability remain explicit operator configuration rather than a
   silently selected public endpoint.
3. **Known-domain crawl.** If no discovery index is available but the user
   supplied an approved URL/domain, use sitemap discovery or a bounded crawl
   within that scope.
4. **Ask, never scrape a search-engine UI.** If none of the above is
   available, report that broad web search is unavailable and ask the user for
   a provider, a SearXNG endpoint, or a target URL/domain. Narada never treats
   brittle scraping of Google/Bing/DuckDuckGo result pages as its search
   provider.

Provider grounding is metered according to the connected provider's terms and
tool billing, even where the user has a subscription elsewhere. The normalized
Narada result records discovery provider, capability path, source URLs and
cost/usage evidence separately from retrieval.

## Scope

1. `src/research/` owns Narada. `preflight.rs` is the one address check for
   every web request: a plain http(s) address, every resolved address public,
   pinned for the connection, checked again on each redirect. *Done; `fetch`
   uses it.*
2. Define typed serde requests/results, source provenance, canonical URL
   handling, size/time/page/depth/concurrency budgets, cache metadata and
   structured error outcomes. Returned content is a redacted untrusted-data
   envelope, not an instruction or authority.
2a. For every research-derived conclusion, use `narada-research`: record the
    question, authorised scope, source provenance, evidence snapshot,
    observed/inferred/unknown classification, limitations, and bounded next
    decision. This record is evidence for the durable step, not a replacement
    for Narada's typed result or permission decision.
3. Implement a `SearchProvider` trait and a `Retriever` trait. Providers:
   connected-provider grounding, self-hosted SearXNG, known-domain crawl and
   ask-user, in that order. Retrievers: native, then Crawl4AI. A research
   result always identifies its search provider, capability path, tier,
   fetched URL, retrieval time, usage/cost evidence and truncation/citation
   locations. `web_fetch` is the existing `fetch` tool, kept under that
   name: permission rules, hooks and the agent deny list are written
   against it. *Done on the native tier; a failure is a result whose
   `outcome` names its kind.*
4. Add the Crawl4AI container as the rendered tier: an image pinned by digest
   after an advisory and release review, no host Python, and a network
   profile that enforces the preflight's address rules, because Narada cannot
   pin DNS inside another program's browser.
5. Add `domain_map` and deep crawling only for an explicitly approved target
   scope; it is never automatic fallback research or broad reconnaissance.
6. Support cookies/credentials through Varuna credential references
   (`src/auth/store.rs`) and keyring-backed session profiles only. Secret
   values never enter prompts, durable events, cache keys, reports or logs;
   `src/redaction.rs` runs before any event is written.
7. Support proxies through named, policy-controlled profiles; proxy credentials
   are references, never raw tool arguments.
8. Support user custom hooks only from a trusted, locally installed and
   project-trusted extension. Web/MCP/agent-supplied hook code is rejected.
   Declarative built-in hooks are preferred; executable hooks run only in the
   container profile and are separately permissioned.
9. Support advanced browser launch arguments only in a typed expert browser
   profile, with project trust, direct approval, container isolation and an
   immutable audit record. They are denied in the normal research profile.
10. Support private-network targets only after canonical DNS/IP classification,
    explicit user ownership and CIDR/host scope approval, DNS-rebinding-safe
    connection enforcement, and an isolated egress profile. Loopback, link
    local, cloud metadata and unapproved RFC1918/ULA targets stay denied.
11. Add permission categories, project-trust checks, robots policy, rate
    limits, cancellation/teardown, and a complete ledger result for every
    attempted Narada call.
12. Add focused behavioural/security tests, including redirect/URL-parser
    bypasses, DNS rebinding, proxy and cookie redaction, unsafe hook rejection,
    launch-argument gating, output injection containment, limits, cancellation
    and unowned-target denial.

Items 8, 9 and 10 wait for the container sandbox, which the Rust tree does
not have yet.

## Trigger policy

Narada runs when the user asks for current/external research or the model
explicitly records knowledge insufficiency. It does not silently replace
reasoning based on a subjective claim that the model lacks an answer. Each
trigger is visible in the durable step record and has the normal three-valued
permission decision.

## Security plan (Shani)

**Assets:** operator credentials/cookies, private-network reachability,
workstation/containers, prompt integrity, crawl-cache contents and research
provenance. **Boundaries:** model → ToolCall; Varuna policy → Narada; Narada →
DNS/proxy/native client or Crawl4AI container; browser → target; fetched
content → model context.

**Required controls:** fail-closed URL and resolved-address policy before each
connection/redirect, in both tiers; approved-scope-only mapping; no raw
secrets or raw proxy arguments; project trust plus sandbox for executable
hooks/advanced arguments; bounded resource use; no persistent authenticated
browser context outside its owner; content envelope/redaction/citation
provenance; and cleanup of container, browser, proxy and cache handles when
the parent step ends.

**Excluded:** unowned private/public targets, credential harvesting, bypassing
site access controls, autonomous scanning/exploitation, CAPTCHA evasion, and
executing code supplied by crawled content.

## Acceptance evidence

- A user can search/fetch public HTTPS material and receives bounded Markdown
  with URL, title, timestamp, provenance and citations, on a fresh install
  with no container.
- With the Crawl4AI container absent, a page that needs JavaScript reports
  the rendered tier as unavailable; with it present, the page is read.
- A scoped owner-approved domain map works within page/rate budgets; equivalent
  unapproved mapping is denied before network activity.
- Cookies and proxy credentials work by reference without appearing in model
  context, events, caches or test artifacts.
- Trusted hooks and expert launch arguments require trust, explicit approval
  and sandbox; all other forms are denied.
- Private-target approval is enforced after DNS resolution and every redirect;
  tests prove loopback, metadata, RFC1918/ULA and rebinding bypasses cannot
  escape declared scope, in either tier.
- Every failure and cancellation produces a typed, redacted ledger result and
  closes container/browser/background resources.
- Research conclusions identify their cited evidence, retrieval/provenance path,
  uncertainty, and next decision; later conclusions preserve rather than rewrite
  prior evidence snapshots.

## Sequencing

1. Shared preflight and its policy tests. *Done 2026-12-28.*
2. Typed results, the content envelope, budgets and a named outcome for
   every ending of a fetch. *Done 2026-12-28.*
3. `fetch` on the native tier, with HTML reduced to Markdown. *Done
   2026-12-28.* `web_search` with SearXNG. *Done 2026-12-29, against a
   stand-in only.* Provider grounding is next; the `SearchProvider` trait
   arrives with it, as the second provider.
4. `domain_map` for an approved scope.
5. The Crawl4AI container tier, after the advisory and release review.
6. Authenticated and proxy profiles.
7. Trusted hooks, expert launch profiles and owner-approved private-network
   profiles, once the container sandbox exists.
8. Run behavioural and security evidence, update the graph/state docs and
   record the final image digest, residual risk and implementation notes.

## Open questions

- Does `domain_map` get a native crawl (sitemaps, bounded links), or does it
  wait for the Crawl4AI tier?
- Is Docker an acceptable requirement for the rendered tier on Windows, or is
  that tier WSL-only there?
