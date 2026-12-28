//! The days of a cash or loans account before Picsou knew it, worked out from its operations.
//!
//! Only the days before the account was created are written. From then on each sync writes the
//! value it read, which is better evidence than a computation.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use rust_decimal::Decimal;

use super::sidecar::JobResult;
use super::snapshot::{Amount, SnapshotPoint, history};
use crate::AppState;
use crate::db::DbHandle;
use crate::ledger::cash_history::CashByDay;
use crate::ledger::model::Account;

/// The value at the end of each day something moved, never below zero. None when the moves miss
/// `value_today` by more than `tolerance`, or lead below zero by more than it: an operation is
/// unknown and the days around it would be wrong.
///
/// The value is counted up from the first operation, so what the account did not know yet today (a
/// payment on hold) moves no past day: a drift within the tolerance shows on the last one.
pub fn closing(
    moves: impl IntoIterator<Item = (NaiveDate, Decimal)>,
    value_today: Decimal,
    tolerance: Decimal,
    today: NaiveDate,
) -> Option<CashByDay> {
    let mut by_day: CashByDay = BTreeMap::new();
    for (day, amount) in moves.into_iter().filter(|(day, _)| *day <= today) {
        *by_day.entry(day).or_default() += amount;
    }
    let mut value = Decimal::ZERO;
    for closing in by_day.values_mut() {
        value += *closing;
        if value < -tolerance {
            return None;
        }
        *closing = value.max(Decimal::ZERO);
    }
    ((value - value_today).abs() <= tolerance).then_some(by_day)
}

/// The value at the end of each day something moved, walked back from `value_today`: for a bank that
/// gives its operations over a window only, so that what the account held before is not known. The
/// moves must have no gap up to today. None without a move, or when a balance that cannot be
/// negative (`overdraft` false) would be: an operation is unknown.
pub fn walked_back(
    moves: impl IntoIterator<Item = (NaiveDate, Decimal)>,
    value_today: Decimal,
    overdraft: bool,
    today: NaiveDate,
) -> Option<CashByDay> {
    let mut by_day: CashByDay = BTreeMap::new();
    for (day, amount) in moves.into_iter().filter(|(day, _)| *day <= today) {
        *by_day.entry(day).or_default() += amount;
    }
    let mut value = value_today;
    for closing in by_day.values_mut().rev() {
        value -= std::mem::replace(closing, value);
    }
    let possible = overdraft || by_day.values().all(|closing| *closing >= Decimal::ZERO);
    (possible && !by_day.is_empty()).then_some(by_day)
}

/// The day the account was created, in the application's zone.
pub fn created_on(created_at: DateTime<Utc>, zone: Tz) -> NaiveDate {
    created_at.with_timezone(&zone).date_naive()
}

/// Writes the days of `account` before it was created, from what [`closing`] found.
pub async fn write(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    account: &Account,
    closing: Option<&CashByDay>,
) -> JobResult<()> {
    let Some(closing) = closing else {
        tracing::warn!(
            "The past days of account {} are not drawn: its operations do not add up to its balance",
            account.id
        );
        return Ok(());
    };
    let until = created_on(account.created_at, state.clock.zone()).min(state.clock.today());
    let points = points(closing, until);
    let written = history::write(conn, account.id, &points, state.clock.now()).await?;
    if written.created + written.updated > 0 {
        tracing::info!(
            "Drew {} past day(s) of account {}, corrected {}",
            written.created,
            account.id,
            written.updated
        );
    }
    Ok(())
}

/// A point for every day from the first one to the day before `until`.
fn points(closing: &CashByDay, until: NaiveDate) -> Vec<SnapshotPoint> {
    let mut value = Decimal::ZERO;
    let first = closing.keys().next().copied();
    first
        .into_iter()
        .flat_map(|day| day.iter_days())
        .take_while(|day| *day < until)
        .map(|date| {
            value = closing.get(&date).copied().unwrap_or(value);
            SnapshotPoint {
                date,
                balance: Amount(value),
                invested: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(moves: &[(&str, i64)], value_today: i64, tolerance: i64) -> Option<Vec<i64>> {
        let day = |value: &str| value.parse::<NaiveDate>().unwrap();
        let moves = moves.iter().map(|(on, amount)| (day(on), (*amount).into()));
        let today = day("2026-01-06");
        let closing = closing(moves, value_today.into(), tolerance.into(), today)?;
        let points = points(&closing, day("2026-01-05"));
        assert!(
            points
                .iter()
                .zip(1..)
                .all(|(p, n)| p.date == day(&format!("2026-01-0{n}")))
        );
        let values = points.iter().map(|p| i64::try_from(p.balance.0).unwrap());
        Some(values.collect())
    }

    #[test]
    fn each_day_ends_at_what_moved_up_to_it() {
        let moves = [("2026-01-03", -40), ("2026-01-01", 100), ("2026-01-06", 5)];
        assert_eq!(drawn(&moves, 65, 0), Some(vec![100, 100, 60, 60]));
        // A move dated after today is not in today's value.
        let later = [("2026-01-01", 100), ("2026-01-07", 5)];
        assert_eq!(drawn(&later, 100, 0), Some(vec![100; 4]));
        assert_eq!(drawn(&[], 0, 0), Some(vec![]));
    }

    #[test]
    fn a_window_is_walked_back_from_today() {
        let day = |value: &str| value.parse::<NaiveDate>().unwrap();
        let walked = |moves: &[(&str, i64)], value_today: i64, overdraft| {
            let moves = moves.iter().map(|(on, amount)| (day(on), (*amount).into()));
            walked_back(moves, value_today.into(), overdraft, day("2026-01-06"))
                .map(|days| days.into_values().collect::<Vec<Decimal>>())
        };
        // The last move is after today: it is not in today's value.
        let moves = [
            ("2026-01-04", -40),
            ("2026-01-01", 100),
            ("2026-01-04", 5),
            ("2026-01-07", 9),
        ];
        assert_eq!(
            walked(&moves, 500, false),
            Some(vec![535.into(), 500.into()])
        );
        let credited = [("2026-01-01", 1), ("2026-01-04", 60)];
        assert_eq!(
            walked(&credited, 50, true),
            Some(vec![(-10).into(), 50.into()])
        );
        assert_eq!(walked(&credited, 50, false), None);
        assert_eq!(walked(&[], 50, true), None);
    }

    #[test]
    fn a_missing_operation_draws_nothing_and_a_small_drift_never_goes_below_zero() {
        let moves = [("2026-01-01", 100), ("2026-01-03", -100)];
        assert_eq!(drawn(&moves, 7, 5), None);
        assert_eq!(drawn(&moves, -3, 5), Some(vec![100, 100, 0, 0]));
        // A payment on hold today moves no past day.
        let paid = [("2026-01-01", 100)];
        assert_eq!(drawn(&paid, 96, 5), drawn(&paid, 100, 5));
        let sold_more = [("2026-01-01", 50), ("2026-01-02", -52), ("2026-01-04", 52)];
        assert_eq!(drawn(&sold_more, 50, 5), Some(vec![50, 0, 0, 50]));
        let below = [("2026-01-01", -50), ("2026-01-06", 50)];
        assert_eq!(drawn(&below, 0, 5), None);
    }
}
