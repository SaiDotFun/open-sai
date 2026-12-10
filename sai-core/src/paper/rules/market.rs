use num_bigint::BigUint;
use serde_json::{Value, json};

use crate::{
    errors::{Code, SaiError},
    trade::position::{Lcd, Read},
};

use super::{
    Price, SCALE, Trading, USDC_PLACES, base_fees, decimal, fixed, lcd::QuoteLcd, leverage_bounds,
    liquidation_fee, minimum_fee_usd, open_liquidation, positive_decimal,
};

/// Leverage bounds and the USDC fee schedule for one market.
#[derive(Clone, Debug)]
pub struct RuleParams {
    pub min_leverage: f64,
    pub max_leverage: f64,
    pub min_collateral_usd: f64,
    fees: Value,
}

impl RuleParams {
    pub(crate) fn from_quote(group: &Value, custom_max: u128, fees: Value) -> Option<Self> {
        let (min_leverage, max_leverage) = leverage_bounds(group, custom_max)?;
        let min_collateral_usd = minimum_fee_usd(&fees)? * 5u32;
        decimal(&fees["close_fee_p"])?;
        Some(Self {
            min_leverage: fixed(&min_leverage.into(), 18).parse().ok()?,
            max_leverage: fixed(&max_leverage.into(), 18).parse().ok()?,
            min_collateral_usd: fixed(&min_collateral_usd, USDC_PLACES).parse().ok()?,
            fees,
        })
    }

    pub(crate) fn fee(
        &self,
        collateral: f64,
        leverage: f64,
        opening: bool,
        triggered: bool,
    ) -> Option<f64> {
        let collateral = collateral_units(collateral)?;
        let notional = &collateral * leverage_units(leverage)? / SCALE;
        let (fee, _) = base_fees(
            &self.fees,
            &Price::usdc(),
            notional,
            opening,
            triggered,
            (!opening).then_some(&collateral),
        )?;
        fixed(&fee, USDC_PLACES).parse().ok()
    }
}

impl Trading<'_> {
    /// Read the chain ID advertised by Keeper for public paper placement.
    pub async fn paper_keeper_chain(&self) -> Result<String, SaiError> {
        let route = self.keeper_position_route().await?;
        route["chainId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| {
                SaiError::new(Code::IncompleteData, "Keeper did not advertise a chain ID")
            })
    }

    /// Read public market parameters using the same LCD queries as live previews.
    pub async fn load_paper_market_params(
        &self,
        market_index: u64,
    ) -> Result<(RuleParams, String), SaiError> {
        let unavailable = || {
            SaiError::new(
                Code::IncompleteData,
                "Paper market parameters are unavailable",
            )
        };
        let endpoint = self.lcd_endpoint.ok_or_else(unavailable)?;
        let route = self.position_route(&Lcd(endpoint), false).await?;
        let lcd = QuoteLcd::new(endpoint, route.contract_address);
        let market = lcd
            .market(
                &json!(format!("MarketIndex({market_index})")),
                Read::Snapshot,
            )
            .await
            .ok_or_else(unavailable)?;
        let index = json!(market_index);
        let (group, custom_max, fees) = tokio::join!(
            lcd.group(&market, None),
            lcd.pair_leverage_cap(&index),
            lcd.fees(&market, None),
        );
        let params = RuleParams::from_quote(
            &group.ok_or_else(unavailable)?,
            custom_max.ok_or_else(unavailable)?,
            fees.ok_or_else(unavailable)?,
        )
        .ok_or_else(unavailable)?;
        Ok((params, route.chain_id))
    }
}

pub(crate) fn paper_liquidation_price(
    entry: f64,
    long: bool,
    collateral: f64,
    open_fee: f64,
    leverage: f64,
) -> Option<f64> {
    let entry = Price::new(&entry.to_string(), "Paper fill", None)?;
    open_liquidation(
        &entry,
        long,
        &collateral_units(collateral)?,
        &collateral_units(open_fee)?,
        leverage_units(leverage)?,
    )["price"]
        .as_str()?
        .parse()
        .ok()
}

pub(crate) fn paper_liquidation_fee(collateral: f64) -> Option<f64> {
    liquidation_fee(&collateral_units(collateral)?).parse().ok()
}

fn collateral_units(collateral: f64) -> Option<BigUint> {
    if collateral == 0.0 {
        return Some(BigUint::ZERO);
    }
    positive_decimal(&format!("{collateral:.6}"), "Collateral")
        .ok()
        .map(|units| BigUint::from(units / 10u128.pow(18 - USDC_PLACES)))
}

fn leverage_units(leverage: f64) -> Option<u128> {
    positive_decimal(&leverage.to_string(), "Leverage").ok()
}
