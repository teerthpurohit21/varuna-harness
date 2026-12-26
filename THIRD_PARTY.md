# Third-party attributions

Varuna adapts design and, where noted, ported implementation shapes from
the projects below. Each row names its licence; copyright and permission
notices are reproduced in `licenses/` when code is ported rather than
merely referenced.

| Project | License | What Varuna takes |
|---|---|---|
| [opencode](https://github.com/anomalyco/opencode) | MIT | The credential model — a *set* of `{id, provider, value}` where value is a tagged union of OAuth or Key. See `varuna/auth/credential.py` and `decisions.md`. |
| [oh-my-pi](https://github.com/can1357/oh-my-pi) | MIT | The shape of the OAuth provider registry: one interface, one module per provider, with PKCE / device-code / callback-server flows. |
| [pi](https://github.com/earendil-works/pi) | MIT | Project trust as an input-loading guard on repository-supplied executable configuration. |
| [deepseek-harness](https://github.com/deepseek-ai/deepseek-harness) | MIT | Documented defect classes adopted as rules — see `.claude/rules/runtime-safety.md` — and the named-seam tool execution pipeline. |
| [impeccable](https://github.com/pbakaus/impeccable) 4.11.1 | Apache-2.0 | For `assets/skills/frontend/SKILL.md`: separating product screens from persuasive pages, refine versus redesign, the list of required states, and the final polish order. |
| [taste-skill](https://github.com/Leonxlnx/taste-skill) 2.5.1 | MIT | For the same file: marketing-page rules on first screen, equal edges, real imagery and plain copy, and checking in a real browser at fixed widths. |
| [unslop](https://github.com/heydamir/unslop) by Damir Sokolovsky | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) | For the same file: signs of AI-made UI, fixing one layer at a time with spacing first, quiet chrome and spacing values. Shortened, reworded and changed. |
| [frontend-design](https://github.com/anthropics/claude-plugins-official/tree/main/plugins/frontend-design) 1.1.1, Anthropic | Apache-2.0 | For the same file: choosing a direction from the subject, spending boldness in one place, common default looks to avoid, and interface wording. |
| [react-best-practices](https://github.com/vercel-labs/agent-skills), Vercel | MIT | For the same file: the order of performance work, from request chains and bundle size to re-renders. |

Design *ideas* need no attribution to be used, and much of the above is
convergent practice rather than anything one project owns. This file exists
because some of it is close enough to a port that saying so is both correct
and cheap.

No code from these projects is vendored at this commit. The frontend skill
is written in its own words and copies no passage from the five skills
credited above; it loads the originals by name when they are installed.
