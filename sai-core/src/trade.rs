//! Trade previews and one reservation and submission path for CLI and MCP.

mod actions;
mod cancel;
mod confirmation;
pub(crate) mod estimates;
mod position;
mod position_change;
mod update;

use std::{
    future::{Future, pending},
    time::{Duration, Instant},
};

use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::time::sleep;
use uuid::Uuid;

use crate::{
    errors::{Code, SaiError},
    keeper::{self, Keeper, SUBMIT},
    log::{EventContext, Field, Level},
    storage::{IntentStatus, Session, Storage, StorageError},
};

pub use actions::{MARKET_PRICE_NOTICE, OpenTrade, OrderType, Side, close_preview};
pub use confirmation::{Confirmation, digest_bytes, positive_decimal, preview_digest};
pub use estimates::{PreviewMode, paper_liquidation_mark};
pub use position_change::{
    MarginDirection, PositionAction, PositionMode, parse_partial_close_percent,
};
pub use update::{leverage_preview, tpsl_preview};

/// Waits before each resend, after an attempt without a valid reply.
const RESEND_DELAYS: [Duration; 2] = [Duration::from_millis(250), Duration::from_secs(1)];
/// Covers three attempts that each run into their own timeout.
const SUBMIT_DEADLINE: Duration = Duration::from_secs(35);

#[derive(Clone, Debug, Serialize)]
pub struct TradeIntent {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<TradeTarget>,
    body: Value,
}

#[derive(Clone, Debug, Serialize)]
struct TradeTarget {
    #[serde(rename = "userTradeId")]
    trade_id: String,
}

impl TradeIntent {
    pub fn new(kind: &'static str, trade_id: Option<String>, body: Value) -> Self {
        Self {
            kind,
            target: trade_id.map(|trade_id| TradeTarget { trade_id }),
            body,
        }
    }

    fn is_market_open(&self) -> bool {
        self.kind == "OPEN_TRADE" && self.body["orderType"] == "market"
    }
}

#[derive(Clone, Debug)]
pub struct TradePreview {
    pub intent: TradeIntent,
    pub reference_price: Option<String>,
    pub quote: Option<Value>,
    pub warning: Option<&'static str>,
    leverage_collateral: Option<LeverageCollateral>,
    position_route: Option<position::PositionRoute>,
    position_owner_verified: Option<bool>,
    estimates: Option<Value>,
    margin_change: bool,
}

#[derive(Clone, Debug, Serialize)]
struct LeverageCollateral {
    before: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
}

impl TradePreview {
    pub fn new(intent: TradeIntent) -> Self {
        Self {
            intent,
            reference_price: None,
            quote: None,
            warning: None,
            leverage_collateral: None,
            position_route: None,
            position_owner_verified: None,
            estimates: None,
            margin_change: false,
        }
    }

    pub fn output(&self, account: Option<&str>) -> Value {
        let mut output = json!({"addr": account, "dryRun": true});
        if self.intent.is_market_open() {
            output["requiresMarketPriceRefresh"] = json!(true);
        }
        if let Some(quote) = &self.quote {
            output["quote"] = quote.clone();
        }
        if let Some(collateral) = &self.leverage_collateral {
            output["collateralBaseUnits"] = json!(collateral);
        }
        output["intent"] = json!(self.intent);
        if self.position_owner_verified == Some(false) {
            output["positionOwnerVerified"] = json!(false);
        }
        if let Some(estimates) = &self.estimates {
            output["estimates"] = estimates.clone();
        } else if self.intent.kind == "CANCEL_PENDING_TRADE" {
            output["estimates"] = cancel::estimates();
        }
        if let Some(price) = &self.reference_price {
            output["referencePrice"] = json!(price);
        }
        if let Some(warning) = self.warning {
            output["warning"] = json!(warning);
        }
        output
    }

    pub fn confirmed_output(&self, account: Option<&str>) -> Value {
        let mut output = self.output(account);
        if self.intent.kind == "CLOSE_POSITION" && self.position_owner_verified != Some(true) {
            return output;
        }
        if let Some(route) = &self.position_route {
            output["positionRoute"] = json!(route);
        }
        if self.execution_refusal(true).is_none()
            && !self.has_unknown_partial_leverage()
            && !self.leverage_collateral_unverified()
        {
            output["previewDigest"] = json!(preview_digest(self, account));
        }
        attach_collateral_usd(&mut output);
        output
    }

    /// Format the live terms a client can confirm over MCP.
    pub fn mcp_preview_output(&self, account: Option<&str>) -> Value {
        let mut output = self.cli_preview_output(account);
        if self.intent.kind == "OPEN_TRADE" && account.is_none() {
            output
                .as_object_mut()
                .expect("preview object")
                .shift_remove("previewDigest");
            output["confirmationStatus"] = json!("informational");
            if output["estimates"]["execution"]["status"] != "would_be_rejected" {
                output["recovery"] = json!({
                    "action": "connect_and_preview",
                    "message": "Connect a Sai account, then call preview with action=open again for that account.",
                });
            }
        }
        output
    }

    /// Include only confirmations that the CLI can use to submit.
    pub fn cli_preview_output(&self, account: Option<&str>) -> Value {
        let mut output = self.output(account);
        if let Some(route) = &self.position_route {
            output["positionRoute"] = json!(route);
            let execution = &output["estimates"]["execution"];
            let rejected = execution["status"] == "would_be_rejected";
            if rejected && let Some(fields) = output.as_object_mut() {
                fields.shift_remove("quote");
            }
            if self.position_owner_verified != Some(false)
                && (!self.requires_market_price_refresh() || self.reference_price.is_some())
                && self.execution_refusal(true).is_none()
                && !self.has_unknown_partial_leverage()
                && !self.leverage_collateral_unverified()
            {
                output["previewDigest"] = json!(preview_digest(self, account));
            }
        }
        attach_collateral_usd(&mut output);
        output
    }

    /// Report a quote that cannot be confirmed. An unverified market oracle
    /// blocks only a confirmation; Perp checks the price at execution.
    fn execution_refusal(&self, require_oracle: bool) -> Option<&Value> {
        let execution = &self.estimates.as_ref()?["execution"];
        (execution["status"] == "would_be_rejected"
            || (require_oracle
                && matches!(
                    execution["code"].as_str(),
                    Some("OraclePublicationTimeUnknown" | "OraclePriceUnavailable")
                )))
        .then_some(execution)
    }

    fn has_unknown_partial_leverage(&self) -> bool {
        self.intent.kind == "DECREASE_POSITION_SIZE"
            && self
                .quote
                .as_ref()
                .is_none_or(|quote| quote["effectiveLeverage"].is_null())
    }

    fn leverage_collateral_unverified(&self) -> bool {
        self.is_standalone_position_update()
            && self.intent.body["requestedLeverage"].is_string()
            && self.leverage_collateral.is_none()
    }

    pub fn is_market_close(&self) -> bool {
        self.intent.kind == "CLOSE_POSITION"
    }

    fn position_id(&self) -> Result<Value, SaiError> {
        self.intent
            .target
            .as_ref()
            .and_then(|target| serde_json::from_str(&target.trade_id).ok())
            .ok_or_else(SaiError::internal)
    }

    pub fn requires_market_price_refresh(&self) -> bool {
        self.intent.is_market_open()
    }
}

type ReservationCallback<'a> = dyn Fn(&str, &str) + Sync + 'a;

#[derive(Default)]
pub struct SubmitOptions<'a> {
    pub confirmation: Option<Confirmation<'a>>,
    /// Word refusals for an MCP caller, with or without a confirmation.
    pub mcp: bool,
    /// Receive the pinned account and committed key before dispatch to Keeper.
    pub on_reserved: Option<&'a ReservationCallback<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptedTrade {
    pub intent_key: String,
    pub status: &'static str,
    pub message: &'static str,
}

/// Use the same Keeper endpoint for session validation, reservation, and submission.
pub struct Trading<'a> {
    keeper: Keeper<'a>,
    lcd_endpoint: Option<&'a str>,
    require_preview: bool,
    storage: &'a Storage<'a>,
    events: EventContext<'a>,
}

/// Show the position's collateral before and after the change in dollars,
/// next to the base-unit fields, so no one has to convert USDC units.
/// Previews quote USDC positions only, valued at $1 per USDC.
fn attach_collateral_usd(output: &mut Value) {
    let quote = &output["quote"];
    let base_units = &output["collateralBaseUnits"];
    let intent = &output["intent"];
    let units = |value: &Value| value.as_str().and_then(|text| text.parse::<u128>().ok());
    let (before, after) = if intent["kind"] == "DECREASE_POSITION_SIZE" {
        let before = units(&quote["collateralBefore"]);
        let reduction = units(&intent["body"]["collateral"]["amountUsdc"]);
        (
            before,
            before.zip(reduction).and_then(|(b, r)| b.checked_sub(r)),
        )
    } else if intent["body"]["requestedLeverage"].is_null() {
        (None, None)
    } else if quote.is_null() {
        (units(&base_units["before"]), units(&base_units["after"]))
    } else {
        (
            units(&quote["collateralBefore"]),
            units(&quote["collateralAfter"]),
        )
    };
    let usd = |units: Option<u128>| crate::usdc::base_units_usd(&json!(units?.to_string()));
    let (Some(before), Some(after)) = (usd(before), usd(after)) else {
        return;
    };
    if let Some(fields) = output.as_object_mut() {
        fields.shift_insert(
            2,
            "collateral".into(),
            json!({"beforeUsd": before, "afterUsd": after}),
        );
    }
}

impl<'a> Trading<'a> {
    pub fn new(endpoint: &'a str, storage: &'a Storage<'a>, events: EventContext<'a>) -> Self {
        Self {
            keeper: Keeper::new(endpoint, events),
            lcd_endpoint: None,
            require_preview: false,
            storage,
            events,
        }
    }

    /// Select the LCD used for live contract checks and preview estimates.
    pub fn with_lcd_endpoint(mut self, endpoint: &'a str) -> Self {
        self.lcd_endpoint = Some(endpoint);
        self
    }

    /// Refuse every submission that carries no confirmation (`trade.require_preview`).
    pub fn with_required_preview(mut self, required: bool) -> Self {
        self.require_preview = required;
        self
    }

    pub fn load_session(&self, account: Option<&str>) -> Result<Session, SaiError> {
        Ok(self
            .storage
            .load_active_trade_session(self.keeper.endpoint(), account)?)
    }

    /// Produce a route-bound preview for callers that require confirmation.
    pub async fn confirmed_trade_preview(
        &self,
        session: &Session,
        mut preview: TradePreview,
    ) -> Result<Value, SaiError> {
        let endpoint = self.keeper.endpoint();
        self.storage.check_active_trade(session, endpoint)?;
        if !matches!(
            preview.intent.kind,
            "OPEN_TRADE" | "CLOSE_POSITION" | "CANCEL_PENDING_TRADE"
        ) {
            return Err(SaiError::internal());
        }
        if !preview.is_market_close() {
            preview.position_route = self
                .basic_trade_route(session, &preview, true, None)
                .await?;
        }
        let market_row = if preview.requires_market_price_refresh() {
            let row = self.refresh_market_quote(&mut preview).await?;
            let price = preview
                .reference_price
                .as_deref()
                .ok_or_else(SaiError::internal)?;
            confirmation::reference_price_units(price, "Current price")?;
            Some(row)
        } else {
            None
        };
        self.estimate_preview(&mut preview, Some(session), PreviewMode::Mcp, market_row)
            .await?;
        self.load_session(Some(session.addr()))?;
        Ok(preview.confirmed_output(Some(session.addr())))
    }

    async fn basic_trade_route(
        &self,
        session: &Session,
        preview: &TradePreview,
        bind_open: bool,
        confirmation: Option<&Confirmation<'_>>,
    ) -> Result<Option<position::PositionRoute>, SaiError> {
        let account = session.addr();
        let no_lcd = match preview.intent.kind {
            "CANCEL_PENDING_TRADE" => "Cannot verify the pending order without an LCD",
            "OPEN_TRADE" if bind_open => "Cannot verify the trade route without an LCD",
            _ => return Ok(None),
        };
        let lcd = self
            .lcd_endpoint
            .map(position::Lcd)
            .ok_or_else(|| actions::invalid(no_lcd))?;
        let route = self.position_route(&lcd, confirmation.is_some()).await?;
        if let Some(confirmation) = confirmation {
            // A replacement contract may not contain the target or market.
            // Route checks cannot issue a digest before those reads.
            confirmation.verify_route_digest(preview, account, &route)?;
        }
        if preview.intent.kind == "CANCEL_PENDING_TRADE" {
            self.check_pending_target(session, preview, &lcd, &route)
                .await?;
        }
        Ok(Some(route))
    }

    async fn prepare_close_submission(
        &self,
        session: &Session,
        preview: &TradePreview,
        confirmation: Option<&Confirmation<'_>>,
    ) -> Result<TradePreview, SaiError> {
        let account = session.addr();
        let id = preview.position_id()?;
        let confirmed_route = if let Some(confirmation) = confirmation {
            // Route drift can remove the position from Keeper's index.
            let route = position::PositionRoute::from_keeper(&self.keeper_position_route().await?)?;
            confirmation.verify_route_digest(preview, account, &route)?;
            Some(route)
        } else {
            None
        };
        let indexed = self.indexed_position(account, &id, keeper::TIMEOUT).await?;
        let lcd = self
            .lcd_endpoint
            .map(position::Lcd)
            .ok_or_else(|| actions::invalid("Cannot verify the position without an LCD"))?;
        let route = if let Some(route) = confirmed_route {
            route.verify_network(&lcd.network().await?, true)?;
            route
        } else {
            self.position_route(&lcd, false).await?
        };
        let verified = Self::verify_contract_owner(&lcd, account, &id, route.clone()).await?;
        let (owner_verified, estimates) = self
            .estimate_verified_close(&lcd, account, &id, indexed, verified)
            .await?;
        let mut prepared = preview.clone();
        prepared.position_route = Some(route);
        prepared.position_owner_verified = Some(owner_verified);
        prepared.estimates = Some(estimates);
        Ok(prepared)
    }

    /// Verify a confirmed preview, commit the reservation, then send once.
    /// The reservation stays unknown if Keeper's admission cannot be determined.
    pub async fn submit(
        &self,
        session: &Session,
        preview: &TradePreview,
        options: SubmitOptions<'_>,
    ) -> Result<AcceptedTrade, SaiError> {
        self.submit_with_reference_price(session, preview, options, pending())
            .await
            .map(|(accepted, _)| accepted)
    }

    async fn prepare_submission(
        &self,
        session: &Session,
        preview: &TradePreview,
        options: SubmitOptions<'_>,
    ) -> Result<(Option<TradePreview>, Option<Session>), SaiError> {
        let SubmitOptions {
            confirmation, mcp, ..
        } = options;
        let endpoint = self.keeper.endpoint();
        let account = session.addr();
        self.storage.check_active_trade(session, endpoint)?;
        let confirming = confirmation.is_some();
        let mcp_confirmation = confirmation.as_ref().is_some_and(Confirmation::is_mcp);
        let live_confirmation = confirmation.as_ref().filter(|confirmation| {
            (confirmation.is_cli() || confirmation.is_mcp())
                && (matches!(
                    preview.intent.kind,
                    "OPEN_TRADE" | "CLOSE_POSITION" | "CANCEL_PENDING_TRADE"
                ) || preview.is_standalone_position_update())
        });
        let confirmed_preview = if let Some(confirmation) = live_confirmation {
            Some(
                self.prepare_confirmation(session, preview, confirmation)
                    .await?,
            )
        } else {
            None
        };
        let close = if confirmed_preview.is_none() && preview.is_market_close() {
            Some(
                self.prepare_close_submission(session, preview, confirmation.as_ref())
                    .await?,
            )
        } else {
            None
        };
        let route = if confirmed_preview.is_none() && close.is_none() {
            self.basic_trade_route(session, preview, confirming, confirmation.as_ref())
                .await?
        } else {
            None
        };
        let checked_route = route.is_some() || confirmed_preview.is_some() || close.is_some();
        let open = preview.intent.kind == "OPEN_TRADE";
        let update = if confirmed_preview.is_none() && preview.is_standalone_position_update() {
            Some(
                self.preflight_position_update(account, preview, confirmation.is_some())
                    .await?,
            )
        } else {
            None
        };
        let mut prepared = confirmed_preview.or(close);
        if prepared.is_none() && (open || confirming && checked_route) {
            let mut current = preview.clone();
            current.position_route = route;
            if open {
                self.prepare_open_submission(session, &mut current, confirming, mcp)
                    .await?;
            }
            prepared = Some(current);
        }
        let preview = prepared
            .as_ref()
            .or_else(|| update.as_ref().map(|update| &update.preview))
            .unwrap_or(preview);
        // Live reads can outlast the session. Reload the pinned account
        // before confirmation and reserve with its current token.
        let reloaded = if checked_route || open || update.is_some() || confirming {
            Some(self.load_session(Some(account))?)
        } else {
            None
        };
        let session = reloaded.as_ref().unwrap_or(session);
        if let Some(confirmation) = confirmation
            && let Err(mut error) = confirmation.verify(preview, account)
        {
            if let Some(update) = update {
                return Err(self.update_refusal(account, update, error).await);
            }
            if !mcp_confirmation
                && let Some(fresh) = error
                    .details
                    .as_deref_mut()
                    .and_then(|details| details.get_mut("preview"))
            {
                let mut replacement = preview.clone();
                if replacement.estimates.is_none() {
                    self.estimate_preview(&mut replacement, Some(session), PreviewMode::Mcp, None)
                        .await?;
                }
                *fresh = replacement.confirmed_output(Some(account));
            }
            return Err(error);
        }
        preview.check_cli_execution(account, confirming)?;

        Ok((
            prepared.or_else(|| update.map(|update| update.preview)),
            reloaded,
        ))
    }

    /// Return the submitted market price and report an interruption during dispatch as unknown.
    pub async fn submit_with_reference_price(
        &self,
        session: &Session,
        preview: &TradePreview,
        options: SubmitOptions<'_>,
        interrupted: impl Future<Output = ()>,
    ) -> Result<(AcceptedTrade, Option<String>), SaiError> {
        let endpoint = self.keeper.endpoint();
        let account = session.addr();
        if self.require_preview && options.confirmation.is_none() {
            return Err(preview_required(options.mcp));
        }
        let (mcp, on_reserved) = (options.mcp, options.on_reserved);
        tokio::pin!(interrupted);
        let (prepared, reloaded) = tokio::select! {
            biased;
            () = &mut interrupted => return Err(SaiError::new(Code::InvalidRequest, "Aborted")),
            prepared = self.prepare_submission(session, preview, options) => prepared?,
        };
        let preview = prepared.as_ref().unwrap_or(preview);
        let session = reloaded.as_ref().unwrap_or(session);

        let (key, stamp) = intent_identity();
        let intent = &preview.intent;
        let kind = intent.kind;
        let entity = intent.target.as_ref().map_or("", |target| &target.trade_id);
        let status_hint = |key: &str| self.storage.intent_status_hint(endpoint, account, key);
        self.storage
            .pending(&key, endpoint, account, kind, entity)
            .map_err(|error| {
                if mcp {
                    error.mcp_trade_error()
                } else {
                    error.into()
                }
            })?;
        if let Some(on_reserved) = on_reserved {
            on_reserved(account, &key);
        }

        let mut semantic = json!({"intentSchemaVersion": "v0", "tsIntentInit": stamp});
        let fields = json!(intent);
        for (field, value) in fields
            .as_object()
            .expect("TradeIntent serializes to an object")
        {
            semantic[field] = value.clone();
        }
        let variables = Map::from_iter([(
            "input".into(),
            json!({
                "intentKey": key,
                "intent": semantic,
                "lifecycle": {"sequence": 1, "lifecycleStep": "jwt_pass", "tsLifecycleStep": stamp},
            }),
        )]);
        let unknown = |message: String| SaiError {
            intent_key: Some(key.clone()),
            hint: Some(status_hint(&key)),
            ..SaiError::new(Code::OutcomeUnknown, message)
        };
        let unknown_send = || {
            unknown(format!(
                "Outcome unknown for intent {key}. Check that key before sending the same trade again"
            ))
        };
        let response = tokio::select! {
            biased;
            () = &mut interrupted => return Err(unknown_send()),
            response = self.admit(variables, session.token(), &key, account) => response,
        };
        let ack = match response {
            Ok(ack) => ack,
            Err(mut error) if matches!(error.code, Code::AdmissionRejected | Code::NotSent) => {
                let status = if error.code == Code::AdmissionRejected {
                    IntentStatus::Rejected
                } else {
                    IntentStatus::NotSent
                };
                if !self.record_status(&key, account, status) {
                    error.hint = Some(status_hint(&key));
                }
                error.intent_key = Some(key);
                return Err(error);
            }
            _ => return Err(unknown_send()),
        };
        let (hash, invalid_hash) = keeper::request_hash(&ack["txHash"]);
        self.events.event(
            "intent.submitted",
            Level::Info,
            [
                ("intentKey", json!(key).into()),
                ("kind", json!(kind).into()),
                ("addr", json!(account).into()),
                ("endpoint", Field::Endpoint(endpoint.into())),
                ("endpointId", Field::endpoint_identity(endpoint)),
                ("txHash", json!(hash).into()),
                ("txHashInvalid", json!(invalid_hash.then_some(true)).into()),
            ],
        );
        if !self.record_status(&key, account, IntentStatus::Accepted) {
            return Err(unknown(format!(
                "Keeper accepted intent {key}, but the local ledger update failed. Check that key before sending the same trade again"
            )));
        }
        Ok((
            AcceptedTrade {
                intent_key: key,
                status: "accepted",
                message: "Accepted by Keeper; execution is not yet confirmed",
            },
            preview
                .requires_market_price_refresh()
                .then(|| preview.reference_price.clone())
                .flatten(),
        ))
    }

    /// Send an intent until Keeper gives a valid reply. Keeper keeps one intent
    /// per key, so sending the same request again cannot trade twice. Any error
    /// besides a rejection or a request that was never sent is an unknown outcome.
    async fn admit(
        &self,
        variables: Map<String, Value>,
        token: &str,
        key: &str,
        account: &str,
    ) -> Result<Value, SaiError> {
        let deadline = Instant::now() + SUBMIT_DEADLINE;
        let mut delays = RESEND_DELAYS.into_iter();
        let mut uncertain = false;
        loop {
            let error = match self.keeper.submit(variables.clone(), token, deadline).await {
                Ok(mut data) if valid_ack(data.get("recordUserIntent"), key, account) => {
                    return Ok(data["recordUserIntent"].take());
                }
                Ok(_) => SaiError::new(Code::OutcomeUnknown, "Keeper's reply has another intent"),
                Err(error) => error,
            };
            let rejected = error.code == Code::AdmissionRejected;
            uncertain |= !rejected && error.code != Code::NotSent;
            let next = delays
                .next()
                .filter(|delay| !rejected && Instant::now() + *delay < deadline);
            let Some(delay) = next else {
                // After an attempt without a valid reply, a later rejection
                // does not prove that Keeper has no intent.
                return Err(if uncertain {
                    SaiError::new(Code::OutcomeUnknown, "No valid reply from Keeper")
                } else {
                    error
                });
            };
            sleep(delay).await;
        }
    }

    fn record_status(&self, key: &str, account: &str, status: IntentStatus) -> bool {
        let endpoint = self.keeper.endpoint();
        let error_type = match self.storage.set_status(key, endpoint, account, status) {
            Ok(Some(_)) => return true,
            Ok(None) => "MissingIntent",
            Err(StorageError::Sqlite(_)) => "OperationalError",
            Err(StorageError::Io(_)) => "OSError",
            Err(_) => "ValueError",
        };
        self.events.event(
            "intent.status_write_failed",
            Level::Warn,
            [
                ("code", json!(Code::InternalError).into()),
                ("intentKey", json!(key).into()),
                ("addr", json!(account).into()),
                ("endpoint", Field::Endpoint(endpoint.into())),
                ("endpointId", Field::endpoint_identity(endpoint)),
                ("status", json!(status.as_str()).into()),
                ("errorType", json!(error_type).into()),
            ],
        );
        false
    }
}

fn preview_required(mcp: bool) -> SaiError {
    let next = if mcp {
        "Call preview with the same trade, show the user the result, and get their confirmation. Then call the trade tool again with preview_digest set to its previewDigest. Change the setting only if the user asks."
    } else {
        "Run the same command with --dry-run to review the trade, then pass its previewDigest as --preview-digest. To trade without a preview, set trade.require_preview to false."
    };
    actions::invalid(&format!(
        "The setting trade.require_preview is on, so a live trade needs a matching preview. Nothing was submitted. {next}"
    ))
}

fn intent_identity() -> (String, String) {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let now = Utc::now();
    let random = Uuid::new_v4().as_u128();
    let suffix: String = (0..16)
        .map(|index| char::from(ALPHABET[((random >> (5 * index)) & 31) as usize]))
        .collect();
    (
        format!("{}{suffix}", now.format("%Y%m%dT%H%M%S%3fZ_")),
        now.to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

fn valid_ack(ack: Option<&Value>, key: &str, account: &str) -> bool {
    ack.is_some_and(|ack| {
        ack["intentKey"] == key
            && ack["lifecycleStep"] == "jwt_pass"
            && ack["execActor"] == "server"
            && ack["evmAddress"]
                .as_str()
                .is_some_and(|address| address.eq_ignore_ascii_case(account))
    })
}
