# Paper Trading Runs Locally on Keeper Prices

## Status

Implemented

## Context

Traders and agents need to practice with mainnet prices and a simulated
balance. Open orders and positions need price updates after the command exits.
[SaiDotFun/open-sai#293](https://github.com/SaiDotFun/open-sai/issues/293),
[SaiDotFun/open-sai#293 Interface Contract](https://github.com/SaiDotFun/open-sai/issues/293#issuecomment-7579933519)

## Decision

Run paper trades locally using public mainnet Keeper price writes. The
simulator signs and sends no trades. The CLI, MCP server, and engine share one
append-only journal per `SAI_HOME` at `paper/journal.jsonl`. The journal holds
every account's runs. A paper trade starts the background engine if needed.
The engine saves the oracle writes it sees to a local price tape.
[SaiDotFun/open-sai#310](https://github.com/SaiDotFun/open-sai/pull/310),
[SaiDotFun/open-sai#311](https://github.com/SaiDotFun/open-sai/pull/311),
[SaiDotFun/open-sai#314](https://github.com/SaiDotFun/open-sai/pull/314),
[SaiDotFun/open-sai#321](https://github.com/SaiDotFun/open-sai/pull/321)

Each run records a relay delay in blocks. A market order uses the first
oracle write strictly past the delay after placement. An adverse move beyond
the slippage limit leaves the order unfilled. Limit and stop entries,
take-profit, and stop-loss require a crossing that still holds on the first
write at or beyond the delay. When they fill, they use the trigger price.
A move back across the trigger restarts the wait at the next crossing.

The engine rechecks attached take-profit and stop-loss against the eligible
oracle write for both market and resting entries. Invalid attached settings
leave a market entry unfilled with reason `invalid_tp_sl`. A limit or stop
entry stays resting with its cash reserved and needs a new confirming write.
Take-profit and stop-loss consider only writes after they are armed.
Liquidation is checked first on every write.
[SaiDotFun/open-sai#313](https://github.com/SaiDotFun/open-sai/pull/313)

## Consequences

The simulator applies market fees for opens, closes, and triggers, and caps
gross profit at 900% of position collateral. Trigger-price fills can differ
from live fills when prices gap. Paper market fills omit price impact, so a
paper round trip can look cheaper than the same live trade. V1 omits
borrowing fees, so long-held paper positions can show higher returns or
liquidate later.
[SaiDotFun/open-sai#311](https://github.com/SaiDotFun/open-sai/pull/311),
[SaiDotFun/open-sai#303](https://github.com/SaiDotFun/open-sai/issues/303)
