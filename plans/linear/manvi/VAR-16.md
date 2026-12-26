# VAR-16 — DeepSeek and local Ollama model adapters

- Owner: Manvi Soni
- Linear: [VAR-16](https://linear.app/varuna/issue/VAR-16/w6-manvi-deepseek-and-local-ollama-model-adapters)
- Status: Done, live check open (local, 2026-12-26) · Milestone: Normalizer & context economics · Estimate: 5 points
- Branch: `teerth2108/var-16-w6-manvi-deepseek-and-local-ollama-model-adapters`
- HTML source: §§07, 09, 13

## Rust result (2026-12-26)

Rust: `src/backends/model/{openai_compat,ollama,responses}.rs`. Newer OpenAI models use the Responses API.

Not done or changed: Tested against fake servers and recorded provider streams only: there is no DeepSeek key and Ollama is not installed on the machine.

The commands under the evidence gate below are the old Python ones; use `cargo test`.

## Outcome

Add DeepSeek and credential-free local Ollama adapters behind the frozen model
protocol, with truthful capabilities and normalized failures.

## Work slices

1. Bind both adapters to the canonical provider/event/ToolCall contracts.
2. Stream text and tool-call fragments into the documented forms.
3. Declare capabilities without changing canonical step records.
4. Validate model configuration and normalize malformed, timeout, transport,
   and authentication outcomes.
5. Use fake HTTP/local endpoints for deterministic integration tests.
6. Prove Ollama performs no credential lookup and remains the local floor.

## Acceptance checks

- Fixture responses normalize identically to the documented contract.
- Malformed response, timeout, and authentication failure become typed results.
- Ollama succeeds against a fake local endpoint with no credentials.
- An all-OAuth-revoked configuration retains an eligible local path.

## Evidence gate

```powershell
python -m pytest tests/backends/test_deepseek.py tests/backends/test_ollama.py -q
python -m pytest -q
python -m ruff check varuna tests
python -m ruff format --check varuna tests
```

## Checkpoint and handoff

Handoff response fixtures, capability declarations, transport error taxonomy,
no-credential evidence, and adapter compatibility results against VAR-15's
normalizer and routing contract.

