# VAR-11 — Multi-credential OAuth account connection

- Owner: Teerth Purohit
- Linear: [VAR-11](https://linear.app/varuna/issue/VAR-11/w3-teerth-multi-credential-oauth-account-connection)
- Status: Partly done (local, 2026-12-26) · Milestone: Account connection · Estimate: 8 points
- Branch: `teerth2108/var-11-w3-teerth-multi-credential-oauth-account-connection`
- HTML source: §09 and credential decisions

## Rust result (2026-12-26)

Rust: `src/auth/`. Several credentials per provider, keyring storage, fallback to another credential, typed reconnect error, OpenRouter browser login, and (2026-12-27) OpenAI's sign-in for using a ChatGPT plan (`src/auth/chatgpt.rs`), tested only against a local fake of OpenAI.

Not done or changed: No Claude or Google subscription login. Anthropic does not allow it for third-party apps and Google only for named partners. Those subscriptions work through their own command-line tools (VAR-17). One ChatGPT account at a time.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Deliver multi-provider, multi-account credential selection where OAuth and API
keys are peers and a credential failure can never masquerade as model failure.

## Work slices

1. Implement `{id, provider, value}` with `Key` and `OAuth` value variants.
2. Resolve backend credentials through selectors with deterministic fallback.
3. Implement keyring persistence and coordinated refresh with redacted events.
4. Add only provider-sanctioned PKCE, device-code, or manual-paste flows for
   the approved OpenAI and Anthropic account integrations.
5. Keep API-key and local-backend paths operational and independent of OAuth.
6. Test connect, expiry, revocation, reconnect guidance, selector fallback, and
   all-OAuth-revoked operation.

## Acceptance checks

- One revoked credential selects another eligible credential when available.
- Exhaustion produces a typed reconnect error, never a model error.
- Tokens, cookies, refresh values, and client secrets are absent from every
  config, prompt, event, cache key, report, log, and fixture artifact.
- The suite passes with all OAuth credentials revoked through an eligible key
  or local-backend path.

## Evidence gate

```powershell
python -m pytest tests/auth tests/credentials -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Record provider protocol/version evidence and terms assumptions by reference,
not copied secrets. Handoff selectors, capability/refresh contracts, redaction
evidence, infrastructure-failure labels, and unresolved provider limitations.

