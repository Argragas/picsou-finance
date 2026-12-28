//! The Bienprêter login, the queued import and how its answer becomes two accounts.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde_json::json;

use super::{loans, wallet};
use crate::AppState;
use crate::connectors::past_days;
use crate::connectors::sidecar::flow::{self, Login};
use crate::connectors::sidecar::portfolio::{self, PortfolioAccount};
use crate::connectors::sidecar::template::error;
use crate::connectors::sidecar::web::{AuthInitResponse, SessionStatusResponse};
use crate::connectors::sidecar::{
    JobResult, SidecarClient, SidecarSession, SyncJob, SyncStrategy, SyncTemplate,
};
use crate::db::DbHandle;
use crate::error::{AppError, AppResult};
use crate::ledger::model::AccountType;
use crate::ledger::sidecar::{SidecarBank, SidecarErrorCode, SourceSyncResult};
use crate::ledger::sidecar_import::{self, SidecarProvider};
use crate::ledger::{
    accounts, categorize, crowdfunding_loans, members, providers, transactions, valuation,
};
use crate::native_sidecars::bienpreter::Portfolio;

const BANK: SidecarBank = SidecarBank::Bienpreter;
const PROVIDER: &str = providers::BIENPRETER;
const LOANS_ID: &str = "bienpreter_loans";
const LOANS_NAME: &str = "Bienprêter (prêts)";
const WALLET_ID: &str = "bienpreter_wallet";
const COLOR: &str = "#0f766e";
/// One request per contract and one per ten operations: about a minute on a large account.
const PORTFOLIO_TIMEOUT: Duration = Duration::from_secs(300);
/// The operations are only imported when they add up to the balance to the cent.
const PAST_DAYS_TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 2);
const LOGIN: Login = Login {
    timeout: Duration::from_secs(120),
    initiate_message: "Could not initiate Bienprêter authentication",
    complete_message: "Could not complete Bienprêter authentication",
    no_session: "Bienprêter did not return a session",
    complete_failure: Some(SidecarErrorCode::InvalidOtp),
};

fn client(state: &AppState) -> SidecarClient {
    SidecarClient::new(state, BANK, SidecarErrorCode::AuthAttemptExpired)
}

fn template() -> SyncTemplate<Strategy> {
    SyncTemplate::new(BANK, Strategy, false)
}

pub(super) async fn initiate(
    state: &AppState,
    email: &str,
    password: &str,
    member_id: i64,
) -> AppResult<AuthInitResponse> {
    let body = json!({ "email": email, "password": password });
    flow::initiate(state, &client(state), &template(), &LOGIN, &body, member_id).await
}

pub(super) async fn complete(
    state: &AppState,
    process_id: &str,
    code: &str,
    member_id: i64,
) -> AppResult<SessionStatusResponse> {
    let session = flow::complete(
        state,
        &client(state),
        &template(),
        &LOGIN,
        LOGIN.timeout,
        &json!({ "processId": process_id, "code": code }),
        member_id,
    )
    .await?;
    Ok(SessionStatusResponse::of(&session))
}

pub(super) async fn clear_session(state: &AppState, member_id: i64) -> AppResult<bool> {
    template().clear(state, member_id).await
}

pub async fn queue_sync(state: &AppState, member_id: i64) -> AppResult<SessionStatusResponse> {
    Ok(SessionStatusResponse::of(
        &template().queue(state, member_id, false).await?,
    ))
}

pub async fn get_status(state: &AppState, member_id: i64) -> AppResult<SessionStatusResponse> {
    Ok(template()
        .find(state, member_id)
        .await?
        .map_or_else(SessionStatusResponse::inactive, |s| {
            SessionStatusResponse::of(&s)
        }))
}

pub async fn recover_interrupted_syncs(state: &AppState) -> sqlx::Result<u64> {
    template().recover_interrupted(state).await
}

/// The scheduled sync: it reuses the stored session and never signs in.
pub async fn resync_reporting(state: &AppState, member_id: i64) -> SourceSyncResult {
    template().resync_reporting(state, member_id).await
}

/// Refuses an answer that cannot be written as it is.
fn validate(answer: &Portfolio) -> JobResult<()> {
    let mut seen = HashSet::new();
    for contract in &answer.contracts {
        if contract.capital_left_eur < Decimal::ZERO
            || contract.capital_left_eur > contract.amount_eur
            || !seen.insert(contract.id)
        {
            return Err(error(
                SidecarErrorCode::InvalidData,
                "Bienprêter returned an invalid loan",
            )
            .into());
        }
    }
    Ok(())
}

pub struct Strategy;

#[async_trait]
impl SyncStrategy for Strategy {
    type Prepared = Portfolio;

    /// The reader runs in this process and only answers this way once the site replaced a cookie.
    fn renewal_only_error(
        &self,
        original: &str,
        replacement: &str,
        code: &str,
    ) -> Option<SidecarErrorCode> {
        BANK.parse(Some(code))
            .filter(|code| !BANK.ends_session(*code) && original != replacement)
    }

    async fn fetch(&self, state: &AppState, job: &SyncJob) -> JobResult<Portfolio> {
        let message = "Could not read the Bienprêter portfolio";
        let answer: Portfolio = template()
            .read_rotating_snapshot(
                state,
                job,
                client(state),
                "/portfolio",
                PORTFOLIO_TIMEOUT,
                message,
            )
            .await?
            .ok_or_else(|| error(SidecarErrorCode::UpstreamUnavailable, message))?;
        validate(&answer)?;
        Ok(answer)
    }

    async fn commit(
        &self,
        state: &AppState,
        conn: &mut DbHandle<'_>,
        _session: &mut SidecarSession,
        job: &SyncJob,
        answer: &Portfolio,
        synced_at: DateTime<Utc>,
    ) -> JobResult<()> {
        if members::find_by_id(&mut *conn, job.member_id)
            .await?
            .is_none()
        {
            return Err(AppError::NotFound("Family member not found".to_owned()).into());
        }
        write_loans(state, conn, answer, job.member_id, synced_at).await?;
        write_wallet(state, conn, answer, job.member_id, synced_at).await
    }

    fn describe(&self, answer: &Portfolio) -> String {
        format!(
            "loans={}; operations={}",
            answer.contracts.len(),
            answer
                .operations
                .as_ref()
                .map_or_else(|| "not imported".to_owned(), |o| o.len().to_string())
        )
    }
}

/// The `CROWDFUNDING` account, a line per contract still owing capital, and every loan's figures
/// and schedule.
async fn write_loans(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    answer: &Portfolio,
    member_id: i64,
    synced_at: DateTime<Utc>,
) -> JobResult<()> {
    if answer.contracts.is_empty() {
        let existing =
            accounts::find_by_external_id_and_member(&mut *conn, LOANS_ID, member_id).await?;
        let Some(account) = existing.filter(|a| !a.is_kept_by_hand()) else {
            // Never lent: no account at 0 in the member's list.
            return Ok(());
        };
        // The list keeps repaid loans: an empty one for a member who has some is a wrong answer.
        if !crowdfunding_loans::find_by_account(&mut *conn, account.id)
            .await?
            .is_empty()
        {
            return Err(error(
                SidecarErrorCode::PortfolioIncomplete,
                "Bienprêter listed no loan for a member who has some",
            )
            .into());
        }
        return Ok(());
    }
    let lines = loans::lines(&answer.contracts, synced_at);
    let value: Decimal = lines.iter().filter_map(|l| l.provider_value_eur).sum();
    let account = PortfolioAccount {
        external_id: LOANS_ID,
        name: LOANS_NAME,
        account_type: AccountType::Crowdfunding,
        provider: PROVIDER,
        color: COLOR,
        balance_eur: value,
        cash_balance: None,
        invested_eur: value,
    };
    let saved = portfolio::write(state, conn, member_id, &account, &lines, synced_at).await?;
    if let Some(account) = saved {
        crowdfunding_loans::write(
            conn,
            account.id,
            crowdfunding_loans::Provider::Bienpreter,
            &loans::records(&answer.contracts, state.clock.today()),
            synced_at,
        )
        .await?;
        let operations = answer.operations.as_deref();
        if let Some(moves) = operations.and_then(|o| wallet::capital_moves(o, &answer.contracts)) {
            let closing =
                past_days::closing(moves, value, PAST_DAYS_TOLERANCE, state.clock.today());
            past_days::write(state, conn, &account, closing.as_ref()).await?;
        }
    }
    Ok(())
}

/// The wallet's balance, then the operations not stored yet.
async fn write_wallet(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    answer: &Portfolio,
    member_id: i64,
    synced_at: DateTime<Utc>,
) -> JobResult<()> {
    let data = PortfolioAccount {
        external_id: WALLET_ID,
        name: PROVIDER,
        account_type: AccountType::Checking,
        provider: PROVIDER,
        color: COLOR,
        balance_eur: answer.wallet_eur,
        cash_balance: None,
        invested_eur: answer.wallet_eur,
    };
    // Deleted or kept by hand: its operations are not written either.
    let Some(account) = portfolio::upsert_account(state, conn, member_id, &data, synced_at).await?
    else {
        return Ok(());
    };
    let now = state.clock.now();
    let today = state.clock.today();
    let ctx = valuation::SnapshotContext {
        prices: &*state.ledger.prices,
        today,
        now,
    };
    valuation::upsert_snapshot(&mut *conn, &ctx, &account, answer.wallet_eur, today).await?;
    let Some(operations) = &answer.operations else {
        return Ok(());
    };
    let stored: HashSet<String> = transactions::stored_external_ids(
        &mut *conn,
        member_id,
        &wallet::candidate_ids(operations),
    )
    .await?
    .into_iter()
    .filter(|t| t.account_id == account.id)
    .map(|t| t.external_id)
    .collect();
    let rows = wallet::transactions(operations, &answer.contracts, &stored);
    let knowledge_base = state.ledger.knowledge_base_on(&mut *conn).await?;
    let context = categorize::load_context_on(&mut *conn, knowledge_base, member_id, now).await?;
    let inserted = sidecar_import::import(
        conn,
        &account,
        &rows,
        &context,
        SidecarProvider::Bienpreter,
        now,
    )
    .await?;
    tracing::info!(
        "Bienprêter imported {inserted} wallet transactions (account={})",
        account.id
    );
    let moves = operations.iter().map(|o| (o.date, o.amount_eur));
    let today = state.clock.today();
    let closing = past_days::closing(moves, answer.wallet_eur, PAST_DAYS_TOLERANCE, today);
    past_days::write(state, conn, &account, closing.as_ref()).await
}
