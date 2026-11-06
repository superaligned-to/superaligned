# Token and cost accounting for Nevermem

Research date: 2026-09-20. This is a library recommendation and implementation contract, not a claim that the costs page is implemented.

## Recommendation

Use a versioned snapshot of LiteLLM's model-price database behind a small TypeScript pricing adapter. Keep the runtime in Node; adopting the whole Python gateway is unnecessary for reading its public JSON catalog. Use provider-reported usage, and decimal arithmetic for money. The catalog supplies rates, not proof of a customer's final bill.

| Candidate | Fit | Decision |
| --- | --- | --- |
| [LiteLLM](https://docs.litellm.ai/docs/completion/token_usage) and its [price map](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json) | Cost helpers plus provider/model rate data; Python SDK or gateway | Best pricing data source; evaluate its license and pin the catalog revision before bundling |
| [Models.dev](https://github.com/anomalyco/models.dev) | Public JSON API; useful provider/model metadata | Useful for provider and model selection; do not combine catalogs silently to fill missing billing fields |
| [AgentOps tokencost](https://github.com/AgentOps-AI/tokencost) | Prompt token and price estimation | Useful for forecasts; pre-call estimates cannot establish actual billed usage |

LiteLLM documents distinct cache read/write, long-context, reasoning, and service-tier rates, plus custom pricing overrides. Those distinctions matter more than a generic `tokens × price` helper. [Pricing documentation](https://docs.litellm.ai/docs/proxy/custom_pricing).

## What the repository records today

- `llm.ts` carries only optional input/output usage. There is no durable ledger of all AI calls.
- `llm-openai.ts` reads prompt/completion totals but discards cached-token details, reasoning breakdown, returned model, and service tier.
- `llm-codex.ts` reads input/output counts from CLI events. That does not establish whether a call was billed through an API account or a subscription.
- `embeddings/openai-compatible.ts` returns vectors and discards response usage. Each batch and retry must be accounted for independently.
- Recall's text-length token estimate measures packing budget; it is not a provider billing measurement.
- Old observations and recall journals cannot reconstruct missing provider usage or historical prices accurately.

## Accuracy contract

1. Keep separate measures: data entering/leaving Nevermem, provider-reported AI input/output tokens, and money. Text volume is not automatically a billable token count. Label tokenizer-derived counts as estimates and retain the tokenizer/model/version used.
2. Capture each outbound attempt, including embedding batches and schema retries. Use a stable attempt ID and provider request ID for deduplication. A failed or timed-out call with no usage is unknown, not free. A successfully billed response with invalid application content still counts.
3. Retain requested model, returned model, actual provider endpoint identity, operation, timestamp, status, raw usage fields, billing mode, and currency. Never infer the billing provider just because an endpoint speaks OpenAI's protocol.
4. Normalize each provider separately. For OpenAI, cached tokens are a subset of prompt tokens and reasoning is a breakdown of completion tokens; do not add either subset to its parent total. Preserve details for future verification. [OpenAI response schema](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create).
5. Price only supported, fully understood combinations of provider, model version, tier, region, modality, and usage. Unknown model, cache rate, billing mode, or pricing rule must produce an explicit unpriced record. No fuzzy model-name matching for billing.
6. Store the effective rate card, source URL/revision, retrieval date, applicable pricing tier, and calculated amount with each event. A catalog refresh must not rewrite historical costs. Custom account rates need an explicit effective date.
7. Use decimal arithmetic throughout calculation and aggregation. Round for display only. Test small charges that would disappear if rounded individually.
8. Call token-rate totals “Calculated AI cost”. Call invoice or provider-cost-API amounts “Billed cost”. Show coverage: priced calls, unpriced calls, missing usage, and when tracking started. Never label a partial subtotal “total cost”.
9. Codex subscription usage stays unpriced unless the billing mode and allocation rule are explicitly configured. Displaying API list prices as actual subscription spend would be false.
10. Hosting, database, cache, subscriptions, taxes, credits, discounts, and external agents' own AI calls require separate billing sources or entered amounts. Nevermem's internal AI ledger cannot discover those bills.

## Proposed page

An admin-only Tokens & costs page, grouped near Activity:

- Window selector and tracking-start date.
- Provider-reported input, cached input, output, and embedding tokens.
- Calculated AI subtotal with priced/unpriced coverage alongside it.
- Daily cost and token charts; table by operation, provider, model, and app when attribution is recorded.
- Call detail with raw usage, selected rate card, calculation, retry/attempt IDs, and explicit reasons for missing costs.
- Separate traffic-volume section for observations and recalled context; do not blend those counts into provider usage.
- Separate external-cost section marked untracked until billing data exists.

Store the append-only ledger and pricing snapshots through the existing persistence interface, supporting filesystem and PostgreSQL. Cache summaries only; Redis must not be the accounting source of truth. Enforce admin access server-side. Avoid retaining prompts in the accounting ledger.

## Required tests before shipping

- Cached/uncached mix, output reasoning subsets, zero usage versus absent usage.
- Embedding batches, schema retries, malformed successful responses, timeouts, and ledger write failures.
- Subscription/custom endpoint/unknown model remain unpriced.
- Tier thresholds, date/version selection, cache-write durations where supported, and discount overrides.
- Fractional-cent aggregation, duplicate events, concurrent writers, restart recovery, and identical filesystem/PostgreSQL outcomes.
- Partial totals cannot render as complete totals; unavailable data cannot render as zero.
- Reconcile a fixture of real provider usage plus a documented rate card against an independently calculated expected amount.

No library can guarantee invoice accuracy from incomplete usage or a community catalog alone. Provider billing reconciliation is the final check.
