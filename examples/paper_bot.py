"""Place one simulated BTC order and record the price observed by the bot."""

import json
import subprocess


def main() -> None:
    prices = subprocess.check_output(["sai", "market", "prices"], text=True)
    tokens = json.loads(prices)["oracle"]["tokenPricesUsd"]
    price = next(
        (row["priceUsd"] for row in tokens if row["token"]["symbol"] == "BTC"),
        None,
    )
    if price is None or not price > 0:
        raise SystemExit("Sai Keeper did not return a positive BTC price")

    subprocess.run(
        [
            "sai",
            "paper",
            "trade",
            "open",
            "--market",
            "BTC",
            "--side",
            "long",
            "--type",
            "market",
            "--amount",
            "25",
            "--leverage",
            "2",
            "--slippage",
            "1",
            "--reason",
            f"Example bot observed BTC at ${price:,.2f}",
            "--wait",
        ],
        check=True,
    )


if __name__ == "__main__":
    main()
