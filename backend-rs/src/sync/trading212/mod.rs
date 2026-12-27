//! Trading 212 (Invest and Stocks ISA): positions, cash, orders, dividends and cash movements,
//! read with the member's own API key. Written as a snapshot (`connectors::snapshot`).

mod client;
mod mapping;
mod service;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;

pub use service::{delete_connection, history_running, resync_reporting};

use crate::AppState;
use crate::auth::Auth;
use crate::db::AsDbHandle;
use crate::error::{AppError, AppResult, Problem};
use crate::http::client_ip::ClientIp;
use crate::http::json::{Errors, Json, Validate};
use crate::http::rate_limit::policies;
use crate::ledger::members;
use crate::routes::Routes;

pub const SOURCE: &str = "trading212";
/// Stamped on the imported account.
pub const PROVIDER: &str = "Trading 212";
pub const EXTERNAL_ID_PREFIX: &str = "t212_";

const SESSION_EXPIRED: &str = "SESSION_EXPIRED";
const PERMISSION_MISSING: &str = "PERMISSION_MISSING";
const RATE_LIMITED: &str = "RATE_LIMITED";
const UNSUPPORTED_CURRENCY: &str = "UNSUPPORTED_CURRENCY";
const PORTFOLIO_INCOMPLETE: &str = "PORTFOLIO_INCOMPLETE";

const MAX_KEY_CHARS: usize = 512;

/// The connector's state, held as `state.sync.trading212`.
pub struct Hooks {
    http: reqwest::Client,
    /// The history imports in progress, by member and key revision.
    history_running: Arc<Mutex<HashSet<(i64, String)>>>,
}

impl Hooks {
    pub fn new() -> Self {
        Self {
            http: client::http_client(),
            history_running: Arc::default(),
        }
    }
}

impl Default for Hooks {
    fn default() -> Self {
        Self::new()
    }
}

pub fn register(routes: &mut Routes) {
    routes
        .post("/api/trading212/connect", connect)
        .get("/api/trading212/status", status)
        .post("/api/trading212/sync", sync)
        .delete("/api/trading212/connection", disconnect);
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectRequest {
    api_key: Option<String>,
    api_secret: Option<String>,
}

impl Validate for ConnectRequest {
    fn validate(&self, errors: &mut Errors) {
        for (field, value) in [
            ("apiKey", self.api_key.as_deref()),
            ("apiSecret", self.api_secret.as_deref()),
        ] {
            errors
                .not_blank(field, value)
                .size(field, value, 0, MAX_KEY_CHARS);
        }
    }
}

/// Reads the account with the key, then stores the key and imports the positions.
async fn connect(
    State(state): State<AppState>,
    auth: Auth,
    ip: ClientIp,
    Json(request): Json<ConnectRequest>,
) -> AppResult<StatusCode> {
    check_rate_limit(&state, &ip)?;
    let keys = client::Keys {
        key: request.api_key.unwrap_or_default().trim().to_owned(),
        secret: request.api_secret.unwrap_or_default().trim().to_owned(),
    };
    service::connect(&state, keys, auth.member_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn status(
    State(state): State<AppState>,
    auth: Auth,
) -> AppResult<axum::Json<service::ConnectionStatus>> {
    Ok(axum::Json(service::status(&state, auth.member_id).await?))
}

async fn sync(State(state): State<AppState>, auth: Auth, ip: ClientIp) -> AppResult<StatusCode> {
    check_rate_limit(&state, &ip)?;
    service::sync(&state, auth.member_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Forgets the stored key; the imported account stays.
async fn disconnect(State(state): State<AppState>, auth: Auth) -> AppResult<StatusCode> {
    let mut tx = state.db.begin().await?;
    members::lock_or_throw(&mut tx.as_handle(), auth.member_id).await?;
    delete_connection(&state, &mut tx.as_handle(), auth.member_id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

fn check_rate_limit(state: &AppState, ip: &ClientIp) -> AppResult<()> {
    if state
        .limits
        .try_consume(&policies::TRADING212_REQUEST, &ip.as_java_string())
    {
        return Ok(());
    }
    Err(AppError::Problem(Problem::with_detail(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many Trading 212 requests. Please wait a moment before trying again.",
    )))
}
