//! Trading 212 public API (v0, beta), read only: account summary, open positions and the paged
//! history. Nothing here can place an order: every request is a GET on a path of this file.

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{RATE_LIMITED, SESSION_EXPIRED};
use crate::AppState;
use crate::error::{AppError, AppResult};
use crate::native_sidecars::common::read_capped_bytes;

const MAX_BODY: usize = 4 * 1024 * 1024;
/// The largest page the API serves.
const PAGE_SIZE: usize = 50;
/// 100,000 rows: a cursor that never ends stops there.
const MAX_PAGES: usize = 2_000;
/// Limits are per account and per endpoint, over 60 s at most: a request waits for the reset the
/// answer names, this many times, before it gives up.
const MAX_WAITS: u32 = 3;
const LONGEST_WAIT: i64 = 60;

/// The key of a member, as pasted. A key made before Trading 212 had secrets comes alone: its
/// secret is empty.
pub(super) struct Keys {
    pub key: String,
    pub secret: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Summary {
    pub id: i64,
    pub currency: String,
    pub cash: Cash,
    pub investments: Option<Investments>,
    pub total_value: Option<Decimal>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Cash {
    pub available_to_trade: Decimal,
    #[serde(default)]
    pub in_pies: Option<Decimal>,
    #[serde(default)]
    pub reserved_for_orders: Option<Decimal>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Investments {
    pub current_value: Option<Decimal>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Instrument {
    pub ticker: String,
    pub isin: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Position {
    pub instrument: Instrument,
    pub quantity: Decimal,
    pub wallet_impact: PositionImpact,
}

/// In the account's currency, unlike the prices of a position, which are in the instrument's.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PositionImpact {
    pub current_value: Decimal,
    pub total_cost: Option<Decimal>,
}

#[derive(Debug, Deserialize)]
pub(super) struct HistoricalOrder {
    pub order: Order,
    /// Absent on an order that was cancelled or rejected.
    pub fill: Option<Fill>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Order {
    pub side: Option<String>,
    pub instrument: Instrument,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Fill {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub filled_at: DateTime<Utc>,
    pub quantity: Decimal,
    /// A corporate action moves no cash: nothing of it is required, or one split would refuse
    /// the whole history.
    pub wallet_impact: Option<FillImpact>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FillImpact {
    pub currency: Option<String>,
    pub net_value: Option<Decimal>,
    #[serde(default)]
    pub taxes: Option<Vec<Tax>>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Tax {
    pub currency: String,
    /// The amount, despite its name.
    pub quantity: Decimal,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Dividend {
    pub reference: String,
    pub paid_on: DateTime<Utc>,
    pub amount: Decimal,
    pub currency: String,
    pub instrument: Option<Instrument>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Movement {
    pub reference: String,
    pub date_time: DateTime<Utc>,
    #[serde(rename = "type")]
    pub kind: String,
    pub amount: Decimal,
    pub currency: String,
}

/// What the key gives of the past. None: the key has no permission for that part.
pub(super) struct History {
    pub orders: Option<Vec<HistoricalOrder>>,
    pub dividends: Option<Vec<Dividend>>,
    pub movements: Option<Vec<Movement>>,
}

impl History {
    pub fn is_whole(&self) -> bool {
        self.orders.is_some() && self.dividends.is_some() && self.movements.is_some()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    items: Vec<T>,
    next_page_path: Option<String>,
}

pub(super) fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("Trading 212 HTTP client")
}

pub(super) async fn portfolio(
    state: &AppState,
    keys: &Keys,
) -> AppResult<(Summary, Vec<Position>)> {
    let missing = || {
        AppError::coded(
            http::StatusCode::UNPROCESSABLE_ENTITY,
            super::PERMISSION_MISSING,
            "The Trading 212 API key cannot read the account and its positions. \
             Create a key with the account data and portfolio permissions.",
        )
    };
    let summary = get(state, keys, "/equity/account/summary", "").await?;
    let positions = get(state, keys, "/equity/positions", "").await?;
    Ok((summary.ok_or_else(missing)?, positions.ok_or_else(missing)?))
}

pub(super) async fn history(state: &AppState, keys: &Keys) -> AppResult<History> {
    Ok(History {
        orders: pages(state, keys, "/equity/history/orders").await?,
        dividends: pages(state, keys, "/equity/history/dividends").await?,
        movements: pages(state, keys, "/equity/history/transactions").await?,
    })
}

/// Every page of a list, newest first as the API serves them.
async fn pages<T: DeserializeOwned>(
    state: &AppState,
    keys: &Keys,
    path: &str,
) -> AppResult<Option<Vec<T>>> {
    let mut items = Vec::new();
    let mut query = format!("?limit={PAGE_SIZE}");
    for _ in 0..MAX_PAGES {
        let Some(page) = get::<Page<T>>(state, keys, path, &query).await? else {
            return Ok(None);
        };
        items.extend(page.items);
        let Some(next) = page.next_page_path else {
            return Ok(Some(items));
        };
        // Its query alone goes on our own path: the credentials never follow a path or a host
        // that an answer names. An answer may also give the bare query.
        let next = next
            .split_once('?')
            .map_or(next.as_str(), |(_, query)| query);
        let next = format!("?{next}");
        if next == query {
            return Err(incomplete());
        }
        query = next;
    }
    tracing::warn!("Trading 212: {path} has more than {MAX_PAGES} pages");
    Err(incomplete())
}

/// None when the key lacks the permission this path needs.
async fn get<T: DeserializeOwned>(
    state: &AppState,
    keys: &Keys,
    path: &str,
    query: &str,
) -> AppResult<Option<T>> {
    let base = state.config.sync_url("trading212").trim_end_matches('/');
    let mut waits = 0;
    let reply = loop {
        let request = state
            .sync
            .trading212
            .http
            .get(format!("{base}{path}{query}"));
        // `legacyApiKeyHeader` in the API reference: the key itself is the header.
        let request = if keys.secret.is_empty() {
            request.header(AUTHORIZATION, &keys.key)
        } else {
            request.basic_auth(&keys.key, Some(&keys.secret))
        };
        let reply = request.send().await.map_err(|e| {
            tracing::warn!("Trading 212 {path} unreachable: {}", e.without_url());
            unavailable()
        })?;
        if reply.status() != StatusCode::TOO_MANY_REQUESTS {
            break reply;
        }
        if waits == MAX_WAITS {
            return Err(AppError::coded(
                http::StatusCode::UNPROCESSABLE_ENTITY,
                RATE_LIMITED,
                "Trading 212 is limiting requests right now. Try again in a few minutes.",
            ));
        }
        waits += 1;
        tokio::time::sleep(until_reset(&reply, state.clock.now())).await;
    };
    match reply.status() {
        StatusCode::UNAUTHORIZED => {
            return Err(AppError::coded(
                http::StatusCode::UNPROCESSABLE_ENTITY,
                SESSION_EXPIRED,
                "Trading 212 refused the API key. Create a new key and connect again.",
            ));
        }
        StatusCode::FORBIDDEN => return Ok(None),
        status if !status.is_success() => {
            tracing::warn!("Trading 212 {path} answered HTTP {}", status.as_u16());
            return Err(unavailable());
        }
        _ => {}
    }
    let body = read_capped_bytes(reply, MAX_BODY).await.map_err(|_| {
        tracing::warn!("Trading 212 {path}: body unreadable or too large");
        unavailable()
    })?;
    serde_json::from_slice(&body).map(Some).map_err(|e| {
        // The category and position only: the message may quote an amount.
        tracing::warn!(
            "Trading 212 {path}: unexpected answer ({:?} at line {} column {})",
            e.classify(),
            e.line(),
            e.column()
        );
        incomplete()
    })
}

/// How long the answer asks to wait: until `x-ratelimit-reset`, a Unix time.
fn until_reset(reply: &reqwest::Response, now: DateTime<Utc>) -> Duration {
    let reset = reply
        .headers()
        .get("x-ratelimit-reset")
        .and_then(|value| value.to_str().ok()?.trim().parse::<i64>().ok());
    let seconds = reset.map_or(5, |reset| reset.saturating_sub(now.timestamp()));
    Duration::from_secs(seconds.clamp(1, LONGEST_WAIT).unsigned_abs())
}

fn unavailable() -> AppError {
    AppError::status(
        http::StatusCode::UNPROCESSABLE_ENTITY,
        "Trading 212 could not complete the request. Try again in a moment.",
    )
}

pub(super) fn incomplete() -> AppError {
    AppError::coded(
        http::StatusCode::UNPROCESSABLE_ENTITY,
        super::PORTFOLIO_INCOMPLETE,
        "Trading 212 returned incomplete data. Nothing was changed.",
    )
}
