//! A contract's days before Picsou knew it, from the wallet's operations about it. The days from
//! then on hold what each sync read (`past_days`).

use std::collections::HashSet;

use chrono::NaiveDate;
use rust_decimal::Decimal;

use super::details::Worth;
use super::wallet::Operation;
use crate::AppState;
use crate::connectors::past_days;
use crate::connectors::sidecar::JobResult;
use crate::connectors::snapshot::{Amount, SnapshotPoint, history};
use crate::db::DbHandle;
use crate::ledger::cash_history::CashByDay;
use crate::ledger::model::Account;
use crate::ledger::snapshots;

/// The operations are only imported when they add up to the balance to the cent.
pub(super) const TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 2);

/// What the contract was worth and what it cost, at the end of each day either moved. None when
/// the operations miss what it costs today: one is unknown.
fn curves(
    name: &str,
    operations: &[Operation],
    worth: &[Worth],
    cost_today: Decimal,
    value_today: Decimal,
    today: NaiveDate,
) -> Option<(CashByDay, CashByDay)> {
    let mut moves: Vec<(NaiveDate, Decimal)> = operations
        .iter()
        .filter(|operation| operation.is_capital_of(name))
        .map(|operation| (operation.date, -operation.amount_eur))
        .collect();
    let cost = past_days::closing(moves.iter().copied(), cost_today, TOLERANCE, today)?;
    // A brick price replaces the cost from its month on; today's value ends the curve.
    let known = worth.iter().map(|w| (w.date, w.value_eur));
    for (day, value) in known.chain([(today, value_today)]) {
        let held: Decimal = moves.iter().filter(|m| m.0 <= day).map(|m| m.1).sum();
        moves.push((day, value - held));
    }
    let value = past_days::closing(moves, value_today, TOLERANCE, today)?;
    Some((value, cost))
}

/// Writes the days of `account` before it was created, when the operations explain its cost.
/// Bricks gives twelve months of brick prices, and none when they cannot be read: a day already
/// stored before the first of them holds a price given earlier, and stays.
pub(super) async fn write(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    account: &Account,
    operations: &[Operation],
    contract: &super::Contract,
    cost_today: Decimal,
) -> JobResult<()> {
    let today = state.clock.today();
    let worth = contract.details.as_ref().map_or(&[][..], |d| &d.worth);
    let curves = curves(
        &contract.name,
        operations,
        worth,
        cost_today,
        contract.value_eur,
        today,
    );
    let Some((value, cost)) = curves else {
        tracing::warn!(
            "The past days of account {} are not drawn: Bricks' operations do not add up to its cost",
            account.id
        );
        return Ok(());
    };
    let until = past_days::created_on(account.created_at, state.clock.zone()).min(today);
    let at = |curve: &CashByDay, day| curve.range(..=day).next_back().map(|(_, v)| *v);
    let priced_from = worth.iter().map(|w| w.date).min();
    let stored: HashSet<NaiveDate> = snapshots::find_by_account(&mut *conn, account.id)
        .await?
        .into_iter()
        .map(|point| point.date)
        .collect();
    let points: Vec<SnapshotPoint> = cost
        .keys()
        .next()
        .into_iter()
        .flat_map(|first| first.iter_days())
        .take_while(|day| *day < until)
        .filter(|day| priced_from.is_some_and(|from| *day >= from) || !stored.contains(day))
        .map(|date| SnapshotPoint {
            date,
            balance: Amount(at(&value, date).unwrap_or_default()),
            invested: at(&cost, date).map(Amount),
        })
        .collect();
    let written = history::write(conn, account.id, &points, state.clock.now()).await?;
    if written.created + written.updated > 0 {
        tracing::info!(
            "Bricks drew {} past day(s) of account {}, corrected {}",
            written.created,
            account.id,
            written.updated
        );
    }
    Ok(())
}
