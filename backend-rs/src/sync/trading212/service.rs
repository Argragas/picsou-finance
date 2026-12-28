//! Connect, sync, status and removal, and the history import that follows each sync.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Serialize;

use super::client::{self, Keys};
use super::mapping::Accounts;
use super::{EXTERNAL_ID_PREFIX, PROVIDER, SESSION_EXPIRED, SOURCE, mapping};
use crate::AppState;
use crate::connectors::past_days;
use crate::connectors::snapshot::{self, SnapshotAccount, SnapshotTransaction, Target};
use crate::db::{self, AsDbHandle, DbExec, DbFromRow, DbHandle};
use crate::error::{AppError, AppResult};
use crate::ledger::cash_history::{self, CashByDay};
use crate::ledger::model::Account;
use crate::ledger::sidecar::{SourceSyncResult, SyncStatus};
use crate::ledger::{accounts, members, reconstruct, transactions, transfers};
use crate::sync::trade_prices::{self, FirstTrades};

const STATUS_ERROR: &str = "ERROR";
const STATUS_REAUTH_REQUIRED: &str = "REAUTH_REQUIRED";
const HISTORY_COMPLETE: &str = "COMPLETE";
/// The key has no permission for a part of the history: the rest was imported.
const HISTORY_FORBIDDEN: &str = "FORBIDDEN";
const HISTORY_FAILED: &str = "FAILED";

/// The most operations one snapshot may carry.
const OPERATIONS_PER_WRITE: usize = 5_000;

/// Neither the key nor the secret is ever returned.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConnectionStatus {
    connected: bool,
    status: Option<String>,
    last_synced_at: Option<DateTime<Utc>>,
    history_status: Option<String>,
    history_running: bool,
}

#[derive(DbFromRow)]
struct Connection {
    api_key: String,
    api_secret: String,
    revision: String,
    status: String,
    history_status: Option<String>,
    last_synced_at: Option<DateTime<Utc>>,
}

async fn find(db: impl DbExec<'_>, member_id: i64) -> sqlx::Result<Option<Connection>> {
    db::query_as(
        "SELECT api_key, api_secret, revision, status, history_status, last_synced_at \
         FROM trading212_connection WHERE member_id = $1",
    )
    .bind(member_id)
    .fetch_optional(db)
    .await
}

/// Reads the account once to prove the key works, then stores it with what it read. A refused
/// key stores nothing, and neither does one whose connection was removed meanwhile.
pub(super) async fn connect(state: &AppState, keys: Keys, member_id: i64) -> AppResult<()> {
    let removals = &state.connectors.removals;
    let sign_in = removals.sign_in(SOURCE, member_id);
    let accounts = read_accounts(state, &keys, member_id).await?;
    let revision = uuid::Uuid::new_v4().to_string();
    let key = state.crypto.encrypt(&keys.key)?;
    let secret = state.crypto.encrypt(&keys.secret)?;
    let now = state.clock.now();
    let mut tx = state.db.begin().await?;
    members::lock_or_throw(&mut tx.as_handle(), member_id).await?;
    db::query(
        "INSERT INTO trading212_connection (member_id, api_key, api_secret, revision, \
         last_synced_at, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $5, $5) \
         ON CONFLICT (member_id) DO UPDATE SET api_key = EXCLUDED.api_key, \
         api_secret = EXCLUDED.api_secret, revision = EXCLUDED.revision, status = 'CONNECTED', \
         history_status = NULL, last_synced_at = EXCLUDED.last_synced_at, \
         updated_at = EXCLUDED.updated_at",
    )
    .bind(member_id)
    .bind(key)
    .bind(secret)
    .bind(&revision)
    .bind(now)
    .execute(&mut tx)
    .await?;
    write_all(state, &mut tx.as_handle(), member_id, accounts).await?;
    if !removals
        .commit_unless_removed(tx, sign_in, SOURCE, member_id)
        .await?
    {
        return Err(superseded());
    }
    tracing::info!("Trading 212 connected for member {member_id}");
    start_history(state, keys, member_id, revision);
    Ok(())
}

pub(super) async fn status(state: &AppState, member_id: i64) -> AppResult<ConnectionStatus> {
    let stored = find(&state.db, member_id).await?;
    Ok(ConnectionStatus {
        connected: stored.is_some(),
        history_running: history_running(state, member_id),
        status: stored.as_ref().map(|c| c.status.clone()),
        last_synced_at: stored.as_ref().and_then(|c| c.last_synced_at),
        history_status: stored.and_then(|c| c.history_status),
    })
}

/// Whether a connection was there to delete. A sign-in still running stores nothing after it.
/// Call it inside a transaction that holds the member lock.
pub async fn delete_connection(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    member_id: i64,
) -> sqlx::Result<bool> {
    state.connectors.removals.record(SOURCE, member_id).await;
    let deleted = db::query("DELETE FROM trading212_connection WHERE member_id = $1")
        .bind(member_id)
        .execute(conn)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

pub(super) async fn sync(state: &AppState, member_id: i64) -> AppResult<()> {
    let connection = find(&state.db, member_id).await?.ok_or_else(|| {
        AppError::NotFound("No Trading 212 connection. Connect with an API key first.".to_owned())
    })?;
    sync_with(state, &connection, member_id).await
}

/// Scheduler and Sync All entry point: reports failures instead of returning them.
pub async fn resync_reporting(state: &AppState, member_id: i64) -> SourceSyncResult {
    let result = |status, message: &str| SourceSyncResult {
        source: SOURCE.to_owned(),
        status,
        message: message.to_owned(),
    };
    let outcome = match find(&state.db, member_id).await {
        Ok(None) => return result(SyncStatus::SkippedNotConnected, "No connection"),
        Ok(Some(connection)) => sync_with(state, &connection, member_id).await,
        Err(error) => Err(error.into()),
    };
    match outcome {
        Ok(()) => result(SyncStatus::Synced, ""),
        Err(AppError::Coded { code, detail, .. }) => {
            SourceSyncResult::from_sync_exception(SOURCE, Some(&code), Some(&detail))
        }
        Err(_) => result(SyncStatus::Failed, "Sync failed"),
    }
}

/// A failure is recorded outside the import it rolled back, for the key it was tried with.
async fn sync_with(state: &AppState, connection: &Connection, member_id: i64) -> AppResult<()> {
    let synced = try_sync(state, connection, member_id).await;
    if let Err(error) = &synced {
        tracing::warn!("Trading 212 sync failed for member {member_id}: {error}");
        mark_failed(state, member_id, &connection.revision, error).await;
    }
    synced
}

async fn try_sync(state: &AppState, connection: &Connection, member_id: i64) -> AppResult<()> {
    let keys = state.crypto.decrypt(&connection.api_key).and_then(|key| {
        let secret = state.crypto.decrypt(&connection.api_secret)?;
        Ok(Keys { key, secret })
    });
    let keys = keys.map_err(|_| {
        AppError::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            SESSION_EXPIRED,
            "The stored Trading 212 key can no longer be read. Connect again with the key.",
        )
    })?;
    let accounts = read_accounts(state, &keys, member_id).await?;
    let mut tx = state.db.begin().await?;
    lock_connection(&mut tx.as_handle(), member_id, &connection.revision).await?;
    write_all(state, &mut tx.as_handle(), member_id, accounts).await?;
    db::query(
        "UPDATE trading212_connection SET status = 'CONNECTED', last_synced_at = $2, \
         updated_at = $2 WHERE member_id = $1",
    )
    .bind(member_id)
    .bind(state.clock.now())
    .execute(&mut tx)
    .await?;
    tx.commit().await?;
    start_history(state, keys, member_id, connection.revision.clone());
    Ok(())
}

async fn read_accounts(state: &AppState, keys: &Keys, member_id: i64) -> AppResult<Accounts> {
    let (summary, positions) = client::portfolio(state, keys).await?;
    let card = mapping::card_id(&summary);
    // One the member deleted still owns the cash movements: booked on the securities account, they
    // would count twice once it is restored. The sync that follows brings those it missed.
    let has_card = stored(&state.db, member_id, &card).await?.is_some()
        || accounts::exists_soft_deleted_by_external_id(&state.db, &external_id(&card), member_id)
            .await?;
    mapping::accounts(&summary, &positions, has_card)
}

fn external_id(id: &str) -> String {
    format!("{EXTERNAL_ID_PREFIX}{id}")
}

/// The account stored under an id of the snapshot.
async fn stored(db: impl DbExec<'_>, member_id: i64, id: &str) -> sqlx::Result<Option<Account>> {
    accounts::find_by_external_id_and_member(db, &external_id(id), member_id).await
}

/// The balances, without operations.
async fn write_all(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    member_id: i64,
    accounts: Accounts,
) -> AppResult<()> {
    for account in std::iter::once(accounts.securities).chain(accounts.card) {
        write(state, &mut *conn, member_id, account).await?;
    }
    Ok(())
}

/// The cash movements imported before the card had an account of its own go to it: a snapshot
/// never removes an operation, so they would count twice. They count as new, for the passes that
/// follow an import to look for the other leg of the old ones too.
async fn move_to_card(
    conn: &mut DbHandle<'_>,
    member_id: i64,
    accounts: &Accounts,
    now: DateTime<Utc>,
) -> sqlx::Result<()> {
    let Some(card) = &accounts.card else {
        return Ok(());
    };
    let from = stored(&mut *conn, member_id, &accounts.securities.id).await?;
    let to = stored(&mut *conn, member_id, &card.id).await?;
    let Some((from, to)) = from.zip(to) else {
        return Ok(());
    };
    db::query(
        "UPDATE transaction SET account_id = $1, created_at = $2 \
         WHERE account_id = $3 AND is_manual = false AND external_id LIKE $4 \
           AND external_id NOT IN (SELECT known.external_id FROM transaction known \
             WHERE known.account_id = $1 AND known.external_id IS NOT NULL)",
    )
    .bind(to.id)
    .bind(now)
    .bind(from.id)
    .bind(format!("{}-%", mapping::MOVEMENT))
    .execute(&mut *conn)
    .await?;
    // A fee paid from what is invested is no spending, one paid from a current account is.
    transactions::set_synced_charges_neutral(conn, to.id, to.account_type.is_investment()).await
}

/// The member, then the connection, as an account deletion takes them. Refused when the key was
/// replaced or removed since `revision` was read: what it brought is not this connection's.
async fn lock_connection(conn: &mut DbHandle<'_>, member_id: i64, revision: &str) -> AppResult<()> {
    members::lock_or_throw(&mut *conn, member_id).await?;
    let owned = db::query(
        "UPDATE trading212_connection SET updated_at = updated_at \
         WHERE member_id = $1 AND revision = $2",
    )
    .bind(member_id)
    .bind(revision)
    .execute(conn)
    .await?;
    if owned.rows_affected() == 0 {
        return Err(superseded());
    }
    Ok(())
}

/// Whether an operation was booked or corrected.
async fn write(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    member_id: i64,
    account: SnapshotAccount,
) -> AppResult<bool> {
    let snapshot = mapping::snapshot(account);
    let checked = snapshot::validate(&snapshot).map_err(|refusal| {
        // Which fields, never what they hold.
        let fields = match refusal {
            snapshot::Refusal::Invalid(errors) => errors.into_keys().take(5).collect::<Vec<_>>(),
            snapshot::Refusal::Incomplete(_) => vec!["the figures do not add up".to_owned()],
        };
        tracing::warn!("Trading 212: snapshot refused: {}", fields.join(", "));
        client::incomplete()
    })?;
    let target = Target {
        member_id,
        id_prefix: EXTERNAL_ID_PREFIX,
        provider: PROVIDER,
    };
    let written = snapshot::write(state, conn, target, &checked, state.clock.now()).await?;
    Ok(written
        .iter()
        .any(|account| account.transactions.as_ref().is_some_and(|t| t.changed())))
}

async fn mark_failed(state: &AppState, member_id: i64, revision: &str, error: &AppError) {
    let status = match error {
        AppError::Coded { code, .. } if code == SESSION_EXPIRED => STATUS_REAUTH_REQUIRED,
        _ => STATUS_ERROR,
    };
    let marked = db::query(
        // A later outage must not hide that the key was refused.
        "UPDATE trading212_connection SET status = $3, updated_at = $4 \
         WHERE member_id = $1 AND revision = $2 \
           AND (status <> 'REAUTH_REQUIRED' OR $3 = 'REAUTH_REQUIRED')",
    )
    .bind(member_id)
    .bind(revision)
    .bind(status)
    .bind(state.clock.now())
    .execute(&state.db)
    .await;
    if let Err(e) = marked {
        tracing::error!("Cannot mark the Trading 212 connection of member {member_id}: {e}");
    }
}

pub fn history_running(state: &AppState, member_id: i64) -> bool {
    let running = &state.sync.trading212.history_running;
    let running = running.lock().unwrap_or_else(PoisonError::into_inner);
    running.iter().any(|(id, _)| *id == member_id)
}

/// Clears the running flag however the import ends, a panic included.
struct HistoryRun(Arc<Mutex<HashSet<(i64, String)>>>, (i64, String));

impl Drop for HistoryRun {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.1);
    }
}

/// Imports the history in the background once the positions are committed: 20 requests a minute
/// and 50 rows a request make a long one last for minutes. One import per key at a time.
fn start_history(state: &AppState, keys: Keys, member_id: i64, revision: String) {
    let running = state.sync.trading212.history_running.clone();
    let run = (member_id, revision.clone());
    if !running
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(run.clone())
    {
        return;
    }
    let run = HistoryRun(running, run);
    let state = state.clone();
    tokio::spawn(async move {
        let _run = run;
        if let Err(error) = import_history(&state, &keys, member_id, &revision).await {
            tracing::warn!("Trading 212 history failed for member {member_id}: {error}");
            // Only a refused key says something about the positions just written.
            if matches!(&error, AppError::Coded { code, .. } if code == SESSION_EXPIRED) {
                mark_failed(&state, member_id, &revision, &error).await;
            }
            if let Err(e) =
                mark_history(&state.db, member_id, &revision, HISTORY_FAILED, &state).await
            {
                tracing::error!("Cannot mark the Trading 212 history of member {member_id}: {e}");
            }
        }
    });
}

async fn mark_history(
    db: impl DbExec<'_>,
    member_id: i64,
    revision: &str,
    outcome: &str,
    state: &AppState,
) -> sqlx::Result<()> {
    db::query(
        "UPDATE trading212_connection SET history_status = $3, updated_at = $4 \
         WHERE member_id = $1 AND revision = $2",
    )
    .bind(member_id)
    .bind(revision)
    .bind(outcome)
    .bind(state.clock.now())
    .execute(db)
    .await?;
    Ok(())
}

/// Reads the whole history each time: the rows already stored are known by their id.
async fn import_history(
    state: &AppState,
    keys: &Keys,
    member_id: i64,
    revision: &str,
) -> AppResult<()> {
    let started = state.clock.now();
    let history = client::history(state, keys).await?;
    let outcome = if history.is_whole() {
        HISTORY_COMPLETE
    } else {
        HISTORY_FORBIDDEN
    };
    // Read again: the positions must not be older than the last order.
    let accounts = read_accounts(state, keys, member_id).await?;
    let zone = state.clock.zone();
    let mut operations = mapping::operations(&history, zone);
    let mut movements = mapping::movements(&history, zone, accounts.card.is_some());
    if accounts.card.is_none() {
        operations.append(&mut movements);
    }
    let moves = cash_moves(operations.iter().chain(&movements));
    let count = operations.len() + movements.len();
    let mut changed = false;
    let mut tx = state.db.begin().await?;
    lock_connection(&mut tx.as_handle(), member_id, revision).await?;
    write_all(state, &mut tx.as_handle(), member_id, accounts.clone()).await?;
    move_to_card(&mut tx.as_handle(), member_id, &accounts, state.clock.now()).await?;
    let owners = std::iter::once((&accounts.securities, &operations))
        .chain(accounts.card.iter().map(|card| (card, &movements)));
    for (account, rows) in owners {
        for part in rows.chunks(OPERATIONS_PER_WRITE) {
            let account = SnapshotAccount {
                transactions: Some(part.to_vec()),
                ..account.clone()
            };
            changed |= write(state, &mut tx.as_handle(), member_id, account).await?;
        }
    }
    // A part the key may not read leaves operations out, and a split the units bought: no past day
    // can be worked out.
    let past = if history.is_whole() && !mapping::has_split(&history) {
        draw_card(state, &mut tx.as_handle(), member_id, &accounts, &moves).await?
    } else {
        None
    };
    mark_history(&mut tx, member_id, revision, outcome, state).await?;
    tx.commit().await?;
    tracing::info!("Trading 212 history of member {member_id}: {count} operation(s), {outcome}");
    if changed {
        transfers::after_import(
            &state.db,
            &*state.ledger.dividends,
            member_id,
            started,
            state.clock.today(),
            state.clock.now(),
        )
        .await;
    }
    if let Some((securities, cash)) = past {
        draw_securities(state, member_id, securities, cash).await;
    }
    Ok(())
}

/// Every operation moves cash. The securities bought say how far off the balance they may be.
struct CashMoves {
    by_day: Vec<(NaiveDate, Decimal)>,
    tolerance: Decimal,
}

/// The API does not say whether an order's amount counts its taxes (`mapping::unit_price`), which
/// stay under 1% of it.
fn cash_moves<'a>(operations: impl Iterator<Item = &'a SnapshotTransaction>) -> CashMoves {
    let (mut by_day, mut traded) = (Vec::new(), Decimal::ZERO);
    for operation in operations {
        by_day.push((operation.date, operation.amount.0));
        if operation.quantity.is_some() {
            traded += operation.amount.0.abs();
        }
    }
    CashMoves {
        by_day,
        tolerance: (traded / Decimal::ONE_HUNDRED).max(Decimal::ONE),
    }
}

/// Writes the past days of the card's account, and returns the cash the past days of the securities
/// account count, None when the operations do not lead to the cash of today.
///
/// The API never says how the cash was shared between the two. Before the securities account was
/// known, all of it is on the card when there is one. From then on, its syncs count the free cash,
/// each kept with its day, and the card has the rest.
async fn draw_card(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    member_id: i64,
    accounts: &Accounts,
    moves: &CashMoves,
) -> AppResult<Option<(i64, CashByDay)>> {
    let Some(securities) = stored(&mut *conn, member_id, &accounts.securities.id).await? else {
        return Ok(None);
    };
    let free = accounts.securities.cash.map_or(Decimal::ZERO, |c| c.0);
    let on_card = accounts.card.as_ref().map(|card| card.balance.0);
    let total = free + on_card.unwrap_or_default();
    let today = state.clock.today();
    let by_day = moves.by_day.iter().copied();
    let closing = past_days::closing(by_day, total, moves.tolerance, today);
    let Some(card) = &accounts.card else {
        return Ok(closing.map(|cash| (securities.id, cash)));
    };
    let since = past_days::created_on(securities.created_at, state.clock.zone());
    let known = cash_history::of_account(&mut *conn, securities.id).await?;
    let mut with_securities = CashByDay::from([(since, free)]);
    with_securities.extend(known.range(since..));
    with_securities.insert(today, free);
    let of_card = closing.as_ref().map(|all| {
        let mut cash = all.clone();
        let days: Vec<NaiveDate> = all.range(since..).map(|(day, _)| *day).collect();
        for day in days.iter().chain(with_securities.keys()) {
            let left = cash_history::on(all, *day) - cash_history::on(&with_securities, *day);
            cash.insert(*day, left.max(Decimal::ZERO));
        }
        cash
    });
    if let Some(card) = stored(&mut *conn, member_id, &card.id).await? {
        past_days::write(state, conn, &card, of_card.as_ref()).await?;
    }
    Ok(closing.and_then(|all| {
        let first = *all.keys().next()?;
        with_securities
            .entry(first.min(since))
            .or_insert(Decimal::ZERO);
        Some((securities.id, with_securities))
    }))
}

/// The past days of the securities account, replayed from its trades at the prices of then. Never
/// fatal: the import is stored.
async fn draw_securities(state: &AppState, member_id: i64, account_id: i64, cash: CashByDay) {
    trade_prices::backfill(
        state,
        PROVIDER,
        member_id,
        &[account_id],
        FirstTrades::default(),
    )
    .await;
    let read = HashMap::from([(account_id, Some(cash))]);
    match reconstruct::reconstruct_accounts_with_cash(state, member_id, &[account_id], &read).await
    {
        Ok(days) => tracing::info!("Trading 212: {days} past day(s) drawn (account={account_id})"),
        Err(e) => tracing::warn!("Trading 212 past days not drawn (account={account_id}): {e}"),
    }
}

fn superseded() -> AppError {
    AppError::status(
        StatusCode::CONFLICT,
        "The Trading 212 connection changed during the sync. Try again.",
    )
}
