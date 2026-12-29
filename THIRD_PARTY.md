# Third-party attributions

Varuna adapts design and, where noted, ported implementation shapes from
the projects below. Each row names its licence; copyright and permission
notices are reproduced in `licenses/` when code is ported rather than
merely referenced.

| Project | License | What Varuna takes |
|---|---|---|
| [opencode](https://github.com/anomalyco/opencode) | MIT | The credential model — a *set* of `{id, provider, value}` where value is a tagged union of OAuth or Key. See `src/auth/` and `decisions.md`. The table of provider error messages in `src/backends/model/phrases.rs` is adapted from `packages/ai/src/provider-error.ts` (Copyright (c) 2025 opencode; notice in `licenses/opencode.txt`). Its Rust library `opencode-ai` 0.1.1 is part of the program and speaks to the model providers. `src/backends/model/catalog.json` is a shortened copy of that library's model catalog, from commit 7953b7316dc1 of 2026-12-28. In `src/backends/model/`, the price rules in `catalog.rs` follow `packages/ai-rs/crates/opencode-ai/src/cost.rs`, and the compression of ChatGPT requests in `http.rs` follows `packages/core/src/plugin/provider/chatgpt.ts`. How long to wait for a lost network or a busy server, in `src/engine/patience.rs` and `src/backends/model/failure.rs`, is translated from `packages/core/src/model-retry.ts`, commit d7366baf4872 of 2026-12-29. How long an answer to ask for, in `src/backends/model/mod.rs` and `src/engine/model.rs`, follows `packages/core/src/session/model-request.ts` of the same commit. So does the choice of pictures for a request in `src/engine/pictures.rs`. How a picture is made small in `src/picture.rs` follows `packages/core/src/image/photon-normalize.ts` of that commit. How a user goes back in a chat and forward again (`src/engine/undo.rs`, `src/cli/back.rs`) is modelled on `packages/core/src/session/revert.ts` and `packages/tui/src/routes/session/index.tsx`. Taking changes back file by file (`src/permissions/take_back.rs`) comes from the first of these two. What a yes for good and a no with words do (`src/permissions/consent.rs`, `src/permissions/saved.rs`) comes from `packages/core/src/permission.ts`, `permission/saved.ts` and `permission/policy.ts`. The list of tasks in `src/cli/todo.rs` is translated from `packages/tui/src/component/todo-item.tsx`, and from `ui/src/tool_info.rs` and `tui/src/plugins/sidebar_todo.rs` in `packages/cli-rs/crates`. The limits for messages on the desktop in `src/cli/notice.rs` come from `packages/cli-rs/crates/tui/src/features/attention/`. The keys for messages during work (`src/cli/later.rs`, `src/pending.rs`) do what they do in `packages/tui/src/component/prompt/index.tsx`, and the list of ways to sign in (`src/cli/login.rs`) follows `packages/tui/src/component/dialog-integration.tsx`. Commands in the background (`src/tools/background.rs`, `src/engine/behind.rs`, `src/cli/background.rs`) follow `packages/core/src/tool/plugin/shell.ts`, `packages/cli-rs/crates/cli/src/run/prompt.rs` and `packages/tui/src/routes/session/composer/shell-tab.tsx`, and the process that ends them after Varuna (`src/process/guard.rs`) does what `packages/process-daemon/src/service/ownership.rs` does. |
| [oh-my-pi](https://github.com/can1357/oh-my-pi) | MIT | The shape of the OAuth provider registry: one interface, one module per provider, with PKCE / device-code / callback-server flows. |
| [pi](https://github.com/earendil-works/pi) | MIT | Project trust as an input-loading guard on repository-supplied executable configuration. |
| [deepseek-harness](https://github.com/deepseek-ai/deepseek-harness) | MIT | Documented defect classes adopted as rules — see `.claude/rules/runtime-safety.md` — and the named-seam tool execution pipeline. |
| [impeccable](https://github.com/pbakaus/impeccable) 4.11.1 | Apache-2.0 | For `assets/skills/frontend/SKILL.md`: separating product screens from persuasive pages, refine versus redesign, the list of required states, and the final polish order. |
| [taste-skill](https://github.com/Leonxlnx/taste-skill) 2.5.1 | MIT | For the same file: marketing-page rules on first screen, equal edges, real imagery and plain copy, and checking in a real browser at fixed widths. |
| [unslop](https://github.com/heydamir/unslop) by Damir Sokolovsky | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) | For the same file: signs of AI-made UI, fixing one layer at a time with spacing first, quiet chrome and spacing values. Shortened, reworded and changed. |
| [frontend-design](https://github.com/anthropics/claude-plugins-official/tree/main/plugins/frontend-design) 1.1.1, Anthropic | Apache-2.0 | For the same file: choosing a direction from the subject, spending boldness in one place, common default looks to avoid, and interface wording. |
| [react-best-practices](https://github.com/vercel-labs/agent-skills), Vercel | MIT | For the same file: the order of performance work, from request chains and bundle size to re-renders. |
| [ponytail](https://github.com/DietrichGebert/ponytail) 5.3.3 | MIT | For `assets/skills/code-review/SKILL.md`: one list ranked worst first with three plain levels, reading the connected code, and naming code to delete. |
| [superpowers](https://github.com/obra/superpowers) 7.0.2, Jesse Vincent | MIT | For the same file: root cause before any fix, stopping to question the design after repeated failed fixes, and checking a review comment before acting on it. |
| [mattpocock-skills](https://github.com/mattpocock/skills) 1.3.1, Matt Pocock | MIT | For the same file: a quick failing check first, ranked causes tested one at a time, and what makes a test worth having. |
| [open-code-review](https://github.com/alibaba/open-code-review), Alibaba and contributors | Apache-2.0 | For the same file: accounting for every changed file, checking each quoted line, and treating the change as data. For `src/engine/review.rs`: which failures of automatic review to guard against. No code is taken. |
| [code-review, pr-review-toolkit and feature-dev](https://github.com/anthropics/claude-plugins-official/tree/main/plugins), Anthropic | Apache-2.0 | For the same file: trying to disprove a finding, stating confidence, and looking for swallowed errors. |
| [awesome-claude-code-subagents](https://github.com/VoltAgent/awesome-claude-code-subagents), VoltAgent | MIT | Most role files in `.claude/agents/`, copied unchanged. They help to build Varuna and are not part of the program (notice in `licenses/voltagent-subagents.txt`). |

Design *ideas* need no attribution to be used, and much of the above is
convergent practice rather than anything one project owns. This file exists
because some of it is close enough to a port that saying so is both correct
and cheap.

Apart from what that table says, nothing from these projects is included. The frontend and
code-review skills are written in their own words and copy no passage from
the skills credited above. The frontend skill loads the originals by name
when they are installed. Two more skills, `deslop` and
`thermo-nuclear-code-quality-review`, came without a licence file, so the
code-review skill takes ideas from them and no text.
