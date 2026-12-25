# Token usage and cost

How TaroBird counts tokens and money for a Bot, and what it does not know. Usage Overview, the Bot dashboard and `/usage` all read the same ledger.

## Three kinds of amounts

| Kind | Meaning | Counts toward the budget |
| --- | --- | --- |
| Reported | The engine sent an amount for the turn. An amount of 0 is a known zero. | Yes |
| Estimated | The engine sent tokens but no amount. The tokens are multiplied by the public API list price of the provider and model that ran that turn. | No |
| Unpriced | There are tokens, but no amount and no price that certainly applies. | No |

Reported and estimated amounts are stored and shown separately. A turn can have both. If only part of a turn could be priced, the turn counts as unpriced and keeps the part that is known.

Two more counters explain gaps:

- **Unmetered**: the engine finished a turn without any token count. The automatic title of a new conversation is one with Claude Code and omp, whose side questions return no counts.
- **Earlier records**: turns from before the ledger noted where an amount came from. They are never priced afterwards, because the ledger does not keep the model of each old turn.

An estimate is not a bill. A subscription is charged differently from the API, and so are discounts, regional prices and contracts.

## What each engine provides

| Engine | Tokens | Amount |
| --- | --- | --- |
| Claude Code | Input, output, cache reads and writes | Reported by Claude Code |
| Codex (app server) | Input, output, cache reads, cache writes when sent | Estimated for the `openai` provider |
| Codex (`exec` mode) | Input, output, cache reads | Unpriced: this mode does not name the provider |
| Antigravity | Input, output, thoughts, cache reads | Estimated for the listed Gemini models |
| DeepSeek | Input, output, cache reads and writes for each step | Estimated for the official provider; a step with cache writes is unpriced |
| Pi, omp | Input, output, cache reads and writes | Reported by the engine. A 0 for a model without prices is unknown, not free |
| OpenCode | Input, output, thoughts, cache reads and writes | Reported when above 0, otherwise unknown |
| Kimi | Only when Kimi sends them | Unknown |
| Custom ACP agents | When the agent sends `usage` with its answer | Reported when the agent sends a session cost in USD; never estimated |

Failed, stopped and cancelled turns are recorded with whatever the engine had already reported.

Input, output and cache are separate numbers that add up to the total. Engines that include cache hits in the input, or thoughts in the output, are split so that no token counts twice.

## Prices

The prices are in [`src/codex/usage-pricing.ts`](../../src/codex/usage-pricing.ts). They were checked on **2026-12-24** against:

- OpenAI: <https://developers.openai.com/api/docs/pricing>, including Fast, Flex and Ultrafast processing and the higher price of a request with more than 272,000 input tokens
- Google: <https://aistudio.google.com/docs/pricing>, including the announced changes for Gemini 4 and Gemini 3.8 Flash
- DeepSeek: <https://api-docs.deepseek.com/quick_start/pricing/>, including peak hours

An estimate is calculated once, when the turn ends, and then stored. A later price change does not alter it. The ledger keeps the date of the newest price check next to the estimate.

A turn stays unpriced when the provider is unknown or a proxy, when the model or tier is not listed, when the token counts contradict each other, or when cache writes have no published price.

When you change a price, check it on the provider's page and update `PRICES_CHECKED` and the date above.
