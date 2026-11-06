# Costs center accounting

Nevermem records each outbound inference attempt, embedding batch and retry before making the call. Final records contain provider-reported token counts, the model, status, operation, and numeric usage details. Prompts, responses and credentials are excluded. A missing final record remains pending rather than disappearing from totals.

The ledger and dated manual expenses use the StateStore interface, so filesystem and PostgreSQL installations use the same accounting path. Daily files contain start and final records; attempt IDs deduplicate them when read. Monetary calculations and token aggregation use BigInt. The API returns decimal strings, avoiding floating-point accumulation and sub-cent rounding.

## Two distinct measures

- **API cost:** reported usage multiplied by a pinned standard rate, for verified OpenAI API endpoints. This is a list-price calculation, not an invoice. Custom endpoints, missing usage and unsupported tiers remain unpriced.
- **API-equivalent estimate:** Codex token usage valued at standard API rates. It is not a subscription charge. Codex does not report enough billing information to infer the user's actual charge. Manual subscription bills belong under Other expenses and are not added to API-equivalent estimates.

Cached input is subtracted from ordinary input before pricing. Reasoning is already included in output and is never added again. An unsupported or incomplete breakdown remains unknown; a provider-reported zero can be priced as zero. Failed calls with reported usage still contribute that usage and its calculated cost.

GPT-5.5 and GPT-5.6 Sol have a 272,000-input-token threshold in the pinned catalog. Direct API requests use the applicable rates for the entire request. Codex reports turn-level totals, which may aggregate several requests: totals over the threshold cannot safely establish each request's context tier, so their API-equivalent estimate remains unknown.

Rate cards are saved with completed attempts. Previously captured Codex records without an equivalent estimate can be valued using the current pinned catalog, while leaving their original unknown charge unchanged. Earlier calls without retained usage cannot be reconstructed. Pricing snapshots must be reviewed when provider prices change; the UI links the pinned source for audit. Unsupported models and tiers are not guessed.

## Sources

The embedded rate data is a limited adapter over [LiteLLM's model price catalog](https://github.com/BerriAI/litellm/blob/0f7d4dc13b493dd6bfe1d03346e309a6494b1711/model_prices_and_context_window.json). The corresponding MIT license ships in the server package. A Python gateway is not required.

Cross-checked on September 20, 2026 against the official [GPT-5.5 model rates and long-context rule](https://developers.openai.com/api/docs/models/gpt-5.5), [GPT-5.6 Sol model rates](https://developers.openai.com/api/docs/models/gpt-5.6-sol), and [OpenAI pricing](https://developers.openai.com/api/docs/pricing).

## Access setup

The dashboard calls authentication credentials **access keys**, reserving token terminology for model usage. MCP setup generates app-specific configuration with the pasted secret, rather than suggesting that a credential record ID can authenticate. Secrets stay in component memory and are copied only on an explicit click. Setup formats follow official [Codex](https://developers.openai.com/codex/mcp), [Claude Code](https://code.claude.com/docs/en/mcp), and [OpenCode](https://opencode.ai/docs/mcp-servers/) documentation.
