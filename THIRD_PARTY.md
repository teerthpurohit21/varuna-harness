# Third-party attributions

Harness adapts design and, where noted, ported implementation shapes from
the projects below. All are MIT-licensed; their copyright and permission
notices are reproduced in `licenses/` when code is ported rather than
merely referenced.

| Project | License | What Harness takes |
|---|---|---|
| [opencode](https://github.com/anomalyco/opencode) | MIT | The credential model — a *set* of `{id, provider, value}` where value is a tagged union of OAuth or Key. See `harness/auth/credential.py` and `decisions.md`. |
| [oh-my-pi](https://github.com/can1357/oh-my-pi) | MIT | The shape of the OAuth provider registry: one interface, one module per provider, with PKCE / device-code / callback-server flows. |
| [pi](https://github.com/earendil-works/pi) | MIT | Project trust as an input-loading guard on repository-supplied executable configuration. |
| [deepseek-harness](https://github.com/deepseek-ai/deepseek-harness) | MIT | Documented defect classes adopted as rules — see `.claude/rules/runtime-safety.md` — and the named-seam tool execution pipeline. |

Design *ideas* need no attribution to be used, and much of the above is
convergent practice rather than anything one project owns. This file exists
because some of it is close enough to a port that saying so is both correct
and cheap.

No code from these projects is vendored at this commit.
