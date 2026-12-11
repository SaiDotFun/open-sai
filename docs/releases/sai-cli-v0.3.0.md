# Sai CLI v0.3.0

Sai 0.3.0 adds paper trading to the native CLI. Use `sai paper` to trade
with a simulated balance on live mainnet prices. The engine fills orders
locally without signing or submitting transactions.

## Upgrade

- Run `sai update` on a managed installation, or download and verify the
  release archive to replace an extracted binary. Live trading keeps the same
  profile, commands, and workflow.

## Paper Trades and Accounts

- Add `paper` before the live `trade`, `account`, or `intent` command. For
  example, use `sai paper trade open`, `sai paper account positions`, or
  `sai paper intent status`. Use `sai paper orders` and `sai paper fills` to
  inspect resting orders and recorded outcomes.
  [#311](https://github.com/SaiDotFun/open-sai/pull/311),
  [#315](https://github.com/SaiDotFun/open-sai/pull/315)
- Start with `sai paper init`. Use `fund` and `withdraw` to change the
  simulated cash balance. Use `reset` to settle the current run and start
  another, and `runs` to list past and current runs. To see the starting
  capital, relay delay, and engine idle timeout, run `sai config list --paper`.
  Each account's events go into one shared, append-only journal at
  `$SAI_HOME/paper/journal.jsonl`. Use `sai paper journal` to read it.
  [#310](https://github.com/SaiDotFun/open-sai/pull/310)

## Local Engine and Price Tape

- The local engine reads oracle prices from the configured Sai Keeper.
  Mainnet is the default. The engine applies
  a configurable relay delay, which defaults to two blocks, and simulates
  market, limit, and stop orders, take-profit and stop-loss exits, fees, and
  liquidations.
  [#313](https://github.com/SaiDotFun/open-sai/pull/313),
  [#314](https://github.com/SaiDotFun/open-sai/pull/314)
- The engine saves oracle writes to dated JSONL files under
  `$SAI_HOME/paper/prices/`. Use `sai paper tape list` to see what was recorded
  or `sai paper tape record` to record in the foreground. See the
  [current paper trading workflow](https://uniquedivine.com/ai-skills/sai/workflows/paper-trading)
  for endpoint selection and recording in a separate profile while the
  trading engine runs.
  [#314](https://github.com/SaiDotFun/open-sai/pull/314)

## Results and Verification

- Use `sai paper pnl`, `sai paper equity`, and `sai paper stats` to review
  performance. Use `sai paper compare` to compare runs, `sai paper export` to
  save data for analysis, and `sai paper verify` to check the paper ledger.
  [#312](https://github.com/SaiDotFun/open-sai/pull/312)
- Deferred engine and report edge cases are tracked in
  [#316](https://github.com/SaiDotFun/open-sai/issues/316).
