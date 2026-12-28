//! Bienprêter (crowdlending): e-mail and password with an optional code, then a queued import of
//! the loans, their schedules, the wallet and its operations.
//!
//! Served in-process only ([`crate::native_sidecars::bienpreter`]). The password is never stored:
//! the session is the site's cookies, "stay signed in" ticked.

mod loans;
mod sync;
mod wallet;

use std::sync::LazyLock;

use axum::Json as AxumJson;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use regex::Regex;
use serde::Deserialize;

pub use loans::line_ticker;
pub use sync::{get_status, queue_sync, recover_interrupted_syncs, resync_reporting};

use super::sidecar::web::{AuthInitResponse, SessionStatusResponse, consume};
use crate::AppState;
use crate::auth::Auth;
use crate::error::AppResult;
use crate::http::client_ip::ClientIp;
use crate::http::json::{Errors, Json, Validate};
use crate::http::rate_limit::policies;
use crate::routes::Routes;

const AUTH_RATE_LIMITED: &str =
    "Too many Bienprêter authentication attempts. Please wait before retrying.";
const SYNC_RATE_LIMITED: &str =
    "Too many Bienprêter synchronization requests. Please wait before retrying.";
static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4,10}$").expect("regex"));

pub fn register(routes: &mut Routes) {
    routes
        .post("/api/bienpreter/auth/initiate", initiate)
        .post("/api/bienpreter/auth/complete", complete)
        .post("/api/bienpreter/sync", sync_now)
        .get("/api/bienpreter/status", status)
        .delete("/api/bienpreter/session", clear);
}

#[derive(Debug, Deserialize)]
struct InitiateRequest {
    email: Option<String>,
    password: Option<String>,
}

impl Validate for InitiateRequest {
    fn validate(&self, e: &mut Errors) {
        let (email, password) = (self.email.as_deref(), self.password.as_deref());
        e.not_blank("email", email).size("email", email, 3, 254);
        e.not_blank("password", password)
            .size("password", password, 0, 200);
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteRequest {
    process_id: Option<String>,
    code: Option<String>,
}

impl Validate for CompleteRequest {
    fn validate(&self, e: &mut Errors) {
        let (process_id, code) = (self.process_id.as_deref(), self.code.as_deref());
        e.not_blank("processId", process_id)
            .size("processId", process_id, 0, 100);
        e.not_blank("code", code)
            .pattern_default("code", code, &CODE, r"\d{4,10}");
    }
}

async fn initiate(
    State(state): State<AppState>,
    auth: Auth,
    ip: ClientIp,
    Json(req): Json<InitiateRequest>,
) -> AppResult<AxumJson<AuthInitResponse>> {
    consume(&state, &policies::BIENPRETER_AUTH, &ip, AUTH_RATE_LIMITED)?;
    let (email, password) = (
        req.email.unwrap_or_default(),
        req.password.unwrap_or_default(),
    );
    Ok(AxumJson(
        sync::initiate(&state, &email, &password, auth.member_id).await?,
    ))
}

async fn complete(
    State(state): State<AppState>,
    auth: Auth,
    ip: ClientIp,
    Json(req): Json<CompleteRequest>,
) -> AppResult<AxumJson<SessionStatusResponse>> {
    consume(
        &state,
        &policies::BIENPRETER_COMPLETE,
        &ip,
        AUTH_RATE_LIMITED,
    )?;
    let (process_id, code) = (
        req.process_id.unwrap_or_default(),
        req.code.unwrap_or_default(),
    );
    Ok(AxumJson(
        sync::complete(&state, &process_id, &code, auth.member_id).await?,
    ))
}

async fn sync_now(State(state): State<AppState>, auth: Auth, ip: ClientIp) -> AppResult<Response> {
    consume(&state, &policies::SYNC, &ip, SYNC_RATE_LIMITED)?;
    let status = queue_sync(&state, auth.member_id).await?;
    Ok((StatusCode::ACCEPTED, AxumJson(status)).into_response())
}

async fn status(
    State(state): State<AppState>,
    auth: Auth,
) -> AppResult<AxumJson<SessionStatusResponse>> {
    Ok(AxumJson(get_status(&state, auth.member_id).await?))
}

/// Deletes the session; the imported accounts and history stay.
async fn clear(State(state): State<AppState>, auth: Auth) -> AppResult<StatusCode> {
    sync::clear_session(&state, auth.member_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
