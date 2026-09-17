# plan.md — Narada native web research · APPROVED

**State file.** The user approved the Narada capability and its expanded
scope on 2026-09-07: Crawl4AI-backed retrieval plus domain mapping, trusted
custom hooks, authenticated sessions/cookies, proxies, advanced browser
arguments, and owner-approved private-network targets. This plan defines the
capability without weakening Varuna's permission, project-trust, untrusted
content, secret-redaction, or sandbox invariants.

## Decision

Narada is Varuna's native, provider-neutral web-research surface. It exposes
`web_search`, `web_fetch`, and `domain_map` as normal `ToolCall`s; an adapter
gets ranked public-web candidates, while Crawl4AI renders and extracts selected
pages into bounded, cited Markdown. Crawl4AI is a retrieval/crawling engine,
not the generic search index, so the search adapter remains independently
replaceable. Its API is never exposed directly to a model.

## Discovery routing

Narada selects a discovery provider by declared capability rather than by a
provider name embedded in the loop. Its default order is:

1. **Connected-provider grounding.** When a selected model backend's resolved
   credential and official API both declare a usable web-search/grounding
   capability, Narada calls that sanctioned provider tool, captures its cited
   sources, and may use Crawl4AI to retrieve selected pages. An ordinary
   ChatGPT/Claude subscription is not assumed to be an API credential or to
   confer this capability; it is usable only after the account integration and
   provider terms explicitly establish it.
2. **Self-hosted SearXNG.** If no eligible provider capability is available,
   use an operator-configured local or self-hosted SearXNG JSON endpoint. This
   is the no-Narada-key general-search fallback; its instance, upstream engines
   and availability remain explicit operator configuration rather than a
   silently selected public endpoint.
3. **Known-domain Crawl4AI.** If no discovery index is available but the user
   supplied an approved URL/domain, use Crawl4AI URL seeding, sitemap/Common
   Crawl discovery or bounded deep crawling within that scope.
4. **Ask, never scrape a search-engine UI.** If none of the above is
   available, report that broad web search is unavailable and ask the user for
   a provider, a SearXNG endpoint, or a target URL/domain. Narada never treats
   brittle scraping of Google/Bing/DuckDuckGo result pages as its search
   provider.

Provider grounding is metered according to the connected provider's terms and
tool billing, even where the user has a subscription elsewhere. The normalized
Narada result records discovery provider, capability path, source URLs and
cost/usage evidence separately from Crawl4AI retrieval.

## Scope

1. Add a pinned, reviewed Crawl4AI dependency behind an optional Narada extra
   and install browser assets only in an isolated Narada runtime profile.
2. Define typed requests/results, source provenance, canonical URL handling,
   size/time/page/depth/concurrency budgets, cache metadata and structured
   error outcomes. Returned content is a redacted untrusted-data envelope, not
   an instruction or authority.
2a. For every research-derived conclusion, use `narada-research`: record the
    question, authorised scope, source provenance, evidence snapshot,
    observed/inferred/unknown classification, limitations, and bounded next
    decision. This record is evidence for the durable step, not a replacement
    for Narada's typed result or permission decision.
3. Implement an interchangeable search-provider interface and a Crawl4AI
   fetch adapter. Implement connected-provider grounding, self-hosted SearXNG,
   known-domain Crawl4AI and ask-user fallbacks in that order. A research
   result always identifies its search provider, capability path, fetched URL,
   retrieval time, usage/cost evidence and truncation/citation locations.
4. Add `domain_map` and deep crawling only for an explicitly approved target
   scope; it is never automatic fallback research or broad reconnaissance.
5. Support cookies/credentials through Varuna credential references and
   keyring-backed session profiles only. Secret values never enter prompts,
   durable events, cache keys, reports or logs.
6. Support proxies through named, policy-controlled profiles; proxy credentials
   are references, never raw tool arguments.
7. Support user custom hooks only from a trusted, locally installed and
   project-trusted extension. Web/MCP/agent-supplied hook code is rejected.
   Declarative built-in hooks are preferred; executable hooks run only in the
   container profile and are separately permissioned.
8. Support advanced browser launch arguments only in a typed expert browser
   profile, with project trust, direct approval, container isolation and an
   immutable audit record. They are denied in the normal research profile.
9. Support private-network targets only after canonical DNS/IP classification,
   explicit user ownership and CIDR/host scope approval, DNS-rebinding-safe
   connection enforcement, and an isolated egress profile. Loopback, link
   local, cloud metadata and unapproved RFC1918/ULA targets stay denied.
10. Add permission categories, project-trust checks, preflight URL/network
    validation, robots policy, rate limits, cancellation/teardown, and a
    complete ledger result for every attempted Narada call.
11. Add focused behavioural/security tests, including redirect/URL-parser
    bypasses, DNS rebinding, proxy and cookie redaction, unsafe hook rejection,
    launch-argument gating, output injection containment, limits, cancellation
    and unowned-target denial.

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
DNS/proxy/browser/Crawl4AI; browser → target; fetched content → model context.

**Required controls:** fail-closed URL and resolved-address policy before each
connection/redirect; approved-scope-only mapping; no raw secrets or raw proxy
arguments; project trust plus sandbox for executable hooks/advanced arguments;
bounded resource use; no persistent authenticated browser context outside its
owner; content envelope/redaction/citation provenance; and cleanup of browser,
proxy and cache handles when the parent step ends.

**Excluded:** unowned private/public targets, credential harvesting, bypassing
site access controls, autonomous scanning/exploitation, CAPTCHA evasion, and
executing code supplied by crawled content.

## Acceptance evidence

- A user can search/fetch public HTTPS material and receives bounded Markdown
  with URL, title, timestamp, provenance and citations.
- A scoped owner-approved domain map works within page/rate budgets; equivalent
  unapproved mapping is denied before network activity.
- Cookies and proxy credentials work by reference without appearing in model
  context, events, caches or test artifacts.
- Trusted hooks and expert launch arguments require trust, explicit approval
  and sandbox; all other forms are denied.
- Private-target approval is enforced after DNS resolution and every redirect;
  tests prove loopback, metadata, RFC1918/ULA and rebinding bypasses cannot
  escape declared scope.
- Every failure and cancellation produces a typed, redacted ledger result and
  closes browser/background resources.
- Research conclusions identify their cited evidence, retrieval/provenance path,
  uncertainty, and next decision; later conclusions preserve rather than rewrite
  prior evidence snapshots.

## Sequencing

1. Lock the dependency provenance/version only after an advisory and release
   review; do not install an affected build. Establish protocol and policy
   tests first.
2. Build the public search/fetch path with bounded results and content
   envelopes.
3. Add scoped domain mapping and controlled authenticated/proxy profiles.
4. Add trusted hooks, expert launch profiles and owner-approved private network
   profiles in the container-sandbox path.
5. Run behavioural and security evidence, update the graph/state docs and
   record the final dependency/version, residual risk and implementation notes.
