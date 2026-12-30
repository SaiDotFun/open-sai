# Sai CLI v0.5.0

The MCP server has 16 tools instead of 50. If you saved permission rules for
the old names, update them before you trade. An agent can now also place a live
trade in one call, without a preview.

## Check Your Permission Rules First

**A deny rule on a retired tool name no longer blocks anything.** Suppose you
allow `mcp__sai__*` and deny `mcp__sai__trade_leverage`. After this update your
agent can change leverage through `trade_adjust`. Add the new deny rule before
you restart your MCP client:

- **All live trading.** Deny `mcp__sai__trade_*`.
- **Take-profit, stop-loss, leverage, or margin.** Deny
  `mcp__sai__trade_adjust`.
- **Cancels.** Deny `mcp__sai__trade_cancel`. A deny rule on `trade_close` no
  longer covers them.
- **Partial closes.** Deny `mcp__sai__trade_close`. This also blocks full closes.
- **Resetting, funding, or withdrawing from a paper run.** Deny
  `mcp__sai__paper_run`.
- **Anything else.** Find its new tool in [Old Names](#old-names) and deny that.

Check patterns too. `mcp__sai__trade_*` still covers all four live trade tools,
but `mcp__sai__paper_trade_*` and `mcp__sai__preview_*` match nothing.

In Claude Code 2.1.352 or later, a deny rule in a settings file can block one
action, such as `mcp__sai__trade_adjust(action:leverage)`. Don't use this for a
default `view`, because the rule doesn't match when the agent leaves `view` out.

**Ask rules and hooks stop matching too.** Suppose you allow `mcp__sai__*` but
ask before `mcp__sai__trade_leverage`. After this update your agent can change
leverage without asking. Move each ask rule and hook matcher to the new name.

Allow rules on retired names also stop matching, so your client asks again. An
allow rule on `trade_close` covers full and partial closes, but not cancels.

In Codex, make the same changes to `disabled_tools` and to any `approval_mode`
set for one tool. `disabled_tools` takes exact names without the `mcp__sai__`
prefix, and patterns don't work there. To block all live trading, list
`trade_open`, `trade_close`, `trade_cancel`, and `trade_adjust`. An
`enabled_tools` list hides the new tools until you add them.

## Upgrade

- Run `sai update`, then restart or reconnect your MCP client. A running client
  keeps the old tools until then. If `sai update` refuses, see
  [Install or Update](https://github.com/SaiDotFun/open-sai#install-or-update).
- If you installed the Sai skill, run `sai skill install --force`. The old copy
  names the old tools. This also replaces any edits you made to it.
- CLI commands keep their names. `sai trade close` and `sai paper fills` change,
  as described [below](#other-changes).

## Trade Without a Preview

`preview_digest` is now optional in `trade_open`, `trade_close`, `trade_cancel`,
and `trade_adjust`, as `--preview-digest` already was in the CLI. An agent can
send a trade you asked for, or one your automation covers, in one call. The
server tells agents to preview first when you ask to see a trade, when a term is
unclear, or when the trade was the agent's own idea.

- **To approve each trade yourself, keep your client's approval on.** Don't
  allow `mcp__sai__trade_*` to run without asking.
- **To require a preview, run `sai config set trade.require_preview true`.** Sai
  then refuses any live trade without a matching digest, from an agent or the
  CLI. The setting is off by default.
- Without a digest, a market open submits at Keeper's current price. `slippage`
  is still required, and limits the fill from that price.
- With a digest, nothing changes. If the trade no longer matches the preview,
  or the market price moved too far, Sai submits nothing. An empty or wrong
  digest is refused.
- `trade_open` refuses `reference_price` without `preview_digest`.

## The 16 Tools

- **Setup:** `mcp_info`, `auth_list`, `auth_use`
- **Reads:** `market_read`, `account_read`
- **Live trades:** `preview`, `trade_open`, `trade_close`, `trade_cancel`,
  `trade_adjust`
- **Live intents:** `intent_status`, `intent_wait`
- **Paper trading:** `paper_trade`, `paper_read`, `paper_run`,
  `paper_intent_wait`

Live and paper trades never share a tool, and `preview` never submits.

Cancelling an order is now separate from closing a position, so you can let an
agent cancel unfilled orders and still approve every close. If an order fills
just as it is cancelled, Sai may close the new position at market.

`trade_close` with `cancel_order=true` submits nothing and names `trade_cancel`.
[#340](https://github.com/SaiDotFun/open-sai/issues/340)

## Old Names

Calling a retired name runs nothing. The error has the code `TOOL_RENAMED` and
names the replacement. These names keep working: `mcp_info`, `auth_list`,
`auth_use`, `intent_status`, `intent_wait`, `trade_open`, `trade_close`, and
`paper_intent_wait`.

- `auth_status`: use `auth_list`.
- `market_list`, `market_prices`: use `market_read` with `view` set to
  `markets` or `prices`.
- `account_overview`, `account_positions`, `account_balances`,
  `account_history`: use `account_read` with `view` set to the last word.
- `intent_local`: use `intent_status` with `view=local`.
- `logs_intent`: use `intent_status` with `view=log`.
- `preview_open`, `preview_close`, `preview_tpsl`, `preview_leverage`,
  `preview_margin`: use `preview` with `action` set to the last word. To cancel
  an order, use `action=cancel` instead of `cancel_order=true`.
- `preview_partial_close`: use `preview` with `action=close` and `percent`.
- `trade_partial_close`: use `trade_close` with `percent`.
- `trade_tpsl`, `trade_leverage`, `trade_margin`: use `trade_adjust` with
  `action` set to the last word.
- `paper_trade_open`, `paper_trade_close`, `paper_trade_cancel`,
  `paper_trade_tpsl`, `paper_trade_leverage`, `paper_trade_margin`: use
  `paper_trade` with `action` set to the last word.
- `paper_trade_partial_close`: use `paper_trade` with `action=close` and
  `percent`.
- `paper_init`, `paper_reset`, `paper_fund`, `paper_withdraw`: use `paper_run`
  with `action` set to the last word.
- `paper_account_overview`, `paper_account_positions`,
  `paper_account_balances`, `paper_account_history`: use `paper_read` with
  `view` set to the last word.
- `paper_orders`, `paper_fills`, `paper_pnl`, `paper_stats`, `paper_runs`,
  `paper_journal`, `paper_verify`: use `paper_read` with `view` set to the last
  word.
- `paper_intent_status`: use `paper_read` with `view=intents`.

## Other Changes

- `sai trade close ID` and `trade_close` refuse an order that hasn't filled.
  Before, a full close could cancel it. Use `sai trade cancel ID` or
  `trade_cancel` instead.
- Paper trades open again on markets without their own leverage cap, such as BTC
  and ETH. Previews for those markets show fees and a liquidation price again.
  [#346](https://github.com/SaiDotFun/open-sai/pull/346)
- Every MCP tool takes money, prices, leverage, and slippage as decimal strings,
  such as `"100"`. This now includes `capital_usd` and `amount` in `paper_run`.
  Paper tools also accept a JSON number. Live tools refuse one, so Sai submits
  exactly the text you sent. `trade_open` also refuses the text `"null"` for an
  optional price. Leave the argument out instead.
- Trades no longer wait for each other. Before, an open or an unknown outcome
  held back your next trade until you checked it. `RECENT_OPEN_PENDING` is gone.
  `allow_concurrent_open` and `--allow-concurrent-open` are still accepted and do
  nothing.
- If Keeper doesn't answer, Sai sends the same request again with the same key,
  up to three times in all. Keeper keeps one intent per key, so a resend can't
  trade twice. If there's still no answer, you get `OUTCOME_UNKNOWN` with the
  key. Check that key before you send the same trade again.
- `blockingIntents` in the account overview is now `unresolvedIntents`, without
  `scope`. In `sai doctor`, an unknown outcome is a warning instead of a failure,
  and `details.blocking` is now `details.unresolved`.
- `sai paper fills` and `paper_read` with `view=fills` now take an end as well
  as a start. Both ends accept an RFC 3339 time or a UTC date, and include the
  time or day you give. For example,
  `sai paper fills --since 2026-12-01 --until 2026-12-07`.
