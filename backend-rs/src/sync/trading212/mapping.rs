//! What Trading 212 answers, as a snapshot of the contract (`connectors::snapshot`), which
//! checks it and writes it.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use rust_decimal::Decimal;

use super::client::{
    Dividend, Fill, HistoricalOrder, History, Instrument, Movement, Position, Summary, incomplete,
};
use super::{PROVIDER, UNSUPPORTED_CURRENCY};
use crate::connectors::snapshot::{
    Amount, CONTRACT_VERSION, OperationType, Snapshot, SnapshotAccount, SnapshotHolding,
    SnapshotTransaction,
};
use crate::error::{AppError, AppResult};
use crate::ledger::bank_import::clip;
use crate::ledger::model::{AccountType, normalize_isin};

const EUR: &str = "EUR";
const CARD_NAME: &str = "Trading 212 (carte)";
/// What the id of a cash movement starts with.
pub(super) const MOVEMENT: &str = "tx";
const NAME_MAX: usize = 100;
const ID_MAX: usize = 64;

/// What the summary and the positions become: the securities account, and the current account the
/// card spends from when there is one.
#[derive(Clone)]
pub(super) struct Accounts {
    pub securities: SnapshotAccount,
    pub card: Option<SnapshotAccount>,
}

/// The id of the card's account, beside the one of its securities account.
pub(super) fn card_id(summary: &Summary) -> String {
    format!("{}-card", summary.id)
}

/// The securities account is its positions and cash. Its balance is their sum: the total the
/// summary gives was read at another moment than the positions. `has_card` says the card's account
/// is already stored: it stays, even empty.
pub(super) fn accounts(
    summary: &Summary,
    positions: &[Position],
    has_card: bool,
) -> AppResult<Accounts> {
    if summary.currency != EUR {
        return Err(AppError::coded(
            http::StatusCode::UNPROCESSABLE_ENTITY,
            UNSUPPORTED_CURRENCY,
            "Only Trading 212 accounts in euros are supported.",
        ));
    }
    let holdings = holdings(positions);
    let invested = summary.investments.as_ref().and_then(|i| i.current_value);
    if holdings.is_empty() && invested.is_some_and(|value| value > Decimal::ZERO) {
        return Err(incomplete());
    }
    let cash = amount(
        summary.cash.available_to_trade
            + summary.cash.in_pies.unwrap_or_default()
            + summary.cash.reserved_for_orders.unwrap_or_default(),
    );
    // The money set aside for the card has no field: only the total counts it. The three figures
    // come from one answer, so no market move is in the difference.
    let set_aside = summary
        .total_value
        .zip(invested)
        .map(|(total, invested)| amount((total - invested - cash.0).max(Decimal::ZERO)).0);
    let card = match set_aside {
        // Without it the balance of the card is unknown, and its movements have no account.
        None if has_card => return Err(incomplete()),
        // Under a euro, a difference may be a rounding: it opens no account.
        Some(balance) if has_card || balance >= Decimal::ONE => Some(account(
            card_id(summary),
            CARD_NAME,
            AccountType::Checking,
            balance,
        )),
        _ => None,
    };
    let balance = holdings.iter().map(|h| h.value.0).sum::<Decimal>() + cash.0;
    let read = balance + set_aside.unwrap_or_default();
    // A market moves by less than this between two requests: more says a part was misread.
    if let Some(total) = summary.total_value
        && (total - read).abs() > total.abs() * Decimal::new(5, 2)
    {
        tracing::warn!("Trading 212: the positions and cash are over 5% away from the total");
    }
    Ok(Accounts {
        securities: SnapshotAccount {
            cash: Some(cash),
            holdings: Some(holdings),
            ..account(
                summary.id.to_string(),
                PROVIDER,
                AccountType::CompteTitres,
                balance,
            )
        },
        card,
    })
}

fn account(id: String, name: &str, kind: AccountType, balance: Decimal) -> SnapshotAccount {
    SnapshotAccount {
        id,
        name: name.to_owned(),
        account_type: kind.as_str().to_owned(),
        currency: EUR.to_owned(),
        balance: Amount(balance),
        cash: None,
        opened_at: None,
        holdings: None,
        transactions: None,
        history: None,
        loans: None,
    }
}

pub(super) fn snapshot(account: SnapshotAccount) -> Snapshot {
    Snapshot {
        contract_version: CONTRACT_VERSION,
        snapshot_complete: true,
        accounts: vec![account],
    }
}

/// One line per ISIN: Trading 212 lists the same fund on two exchanges as two instruments.
fn holdings(positions: &[Position]) -> Vec<SnapshotHolding> {
    let mut lines: BTreeMap<String, (&Instrument, Decimal, Decimal, Option<Decimal>)> =
        BTreeMap::new();
    for position in positions {
        let impact = &position.wallet_impact;
        lines
            .entry(line_id(&position.instrument))
            .and_modify(|(_, quantity, value, cost)| {
                *quantity += position.quantity;
                *value += impact.current_value;
                *cost = cost.zip(impact.total_cost).map(|(a, b)| a + b);
            })
            .or_insert((
                &position.instrument,
                position.quantity,
                impact.current_value,
                impact.total_cost,
            ));
    }
    lines
        .into_iter()
        .map(
            |(id, (instrument, quantity, value, cost))| SnapshotHolding {
                id,
                name: name(instrument),
                isin: normalize_isin(instrument.isin.as_deref()),
                ticker: None,
                quantity: amount(quantity),
                average_buy_in: None,
                unit_price: None,
                quote_currency: None,
                value: amount(value),
                pnl: cost.map(|cost| amount(amount(value).0 - amount(cost).0)),
                price_date: None,
                wealth_tier: None,
                sector: None,
                sectors: None,
                country: None,
                countries: None,
                logo: None,
                logo_dark: None,
            },
        )
        .collect()
}

/// The operations of the history, each under an id of its own.
#[derive(Default)]
struct Operations {
    rows: Vec<SnapshotTransaction>,
    by_id: HashMap<String, Vec<usize>>,
    skipped: BTreeMap<String, usize>,
}

impl Operations {
    /// A row served on two pages is one operation. Two different rows under one reference (the
    /// parts of a dividend) are two: the second gets a suffix.
    fn push(&mut self, mut row: SnapshotTransaction) {
        let same = self.by_id.entry(row.external_id.clone()).or_default();
        if same.iter().any(|&i| {
            let known = &self.rows[i];
            (
                known.date,
                known.amount,
                known.operation_type,
                &known.holding_id,
            ) == (row.date, row.amount, row.operation_type, &row.holding_id)
        }) {
            return;
        }
        same.push(self.rows.len());
        if same.len() > 1 {
            row.external_id = format!("{}~{}", row.external_id, same.len());
        }
        self.rows.push(row);
    }

    fn skip(&mut self, reason: impl Into<String>) {
        *self.skipped.entry(reason.into()).or_default() += 1;
    }

    fn finish(self) -> Vec<SnapshotTransaction> {
        for (reason, count) in &self.skipped {
            tracing::warn!("Trading 212: {count} row(s) not imported: {reason}");
        }
        self.rows
    }
}

/// The trades and the dividends. Oldest first, so a suffix given to a shared reference stays the same on the next import.
pub(super) fn operations(history: &History, zone: Tz) -> Vec<SnapshotTransaction> {
    let mut found = Operations::default();
    for order in history.orders.iter().flatten().rev() {
        trade(&mut found, order, zone);
    }
    for paid in history.dividends.iter().flatten().rev() {
        dividend(&mut found, paid, zone);
    }
    found.finish()
}

/// Whether a line was split: its trades then count other units than its prices, and no operation says
/// how many.
pub(super) fn has_split(history: &History) -> bool {
    let fills = history
        .orders
        .iter()
        .flatten()
        .filter_map(|o| o.fill.as_ref());
    fills.into_iter().any(|fill| fill.kind.contains("SPLIT"))
}

/// The cash movements, oldest first. `on_card` says they are the statement of the card's account.
pub(super) fn movements(history: &History, zone: Tz, on_card: bool) -> Vec<SnapshotTransaction> {
    let mut found = Operations::default();
    for moved in history.movements.iter().flatten().rev() {
        movement(&mut found, moved, zone, on_card);
    }
    found.finish()
}

fn trade(found: &mut Operations, order: &HistoricalOrder, zone: Tz) {
    // An order that was never executed moved nothing.
    let Some(fill) = &order.fill else { return };
    // A split, a spin-off or a stock dividend moves units without being bought: the position
    // already counts it, and the contract has no operation for it.
    if fill.kind != "TRADE" {
        return found.skip(format!("corporate action {}", log_safe(&fill.kind)));
    }
    let buy = match order.order.side.as_deref() {
        Some("BUY") => true,
        Some("SELL") => false,
        _ => return found.skip("order of an unknown side"),
    };
    let impact = fill.wallet_impact.as_ref();
    let in_euros = impact.filter(|i| i.currency.as_deref() == Some(EUR));
    let net = amount(in_euros.and_then(|i| i.net_value).unwrap_or_default().abs());
    let quantity = amount(fill.quantity.abs());
    if net.0.is_zero() || quantity.0.is_zero() {
        return found.skip("order without an amount in euros");
    }
    let fees = fees(fill);
    let Some(unit_price) = unit_price(net.0, fees, quantity.0, buy) else {
        return found.skip("order whose fees exceed its amount");
    };
    let instrument = &order.order.instrument;
    let (kind, verb) = if buy {
        (OperationType::Buy, "Buy")
    } else {
        (OperationType::Sell, "Sell")
    };
    let mut row = operation(
        format!("fill-{}", fill.id),
        fill.filled_at,
        zone,
        kind,
        if buy { -net.0 } else { net.0 },
        format!("{verb} {}", name(instrument)),
    );
    on_line(&mut row, instrument);
    row.quantity = Some(quantity);
    row.unit_price = Some(amount(unit_price));
    row.fees = fees.map(amount);
    found.push(row);
}

/// What the fill cost on top, None when a part is in another currency than the account's.
fn fees(fill: &Fill) -> Option<Decimal> {
    let impact = fill.wallet_impact.iter();
    impact
        .flat_map(|impact| impact.taxes.iter().flatten())
        .map(|tax| (tax.currency == EUR).then(|| tax.quantity.abs()))
        .sum()
}

/// The price of one unit in euros, fees left out. The price Trading 212 gives is in the
/// instrument's currency, so this one is worked out of the cash that moved.
///
/// The API does not say whether `netValue` counts the taxes. It is read as the cash that left or
/// reached the account, taxes included, as "net" says: only this function depends on it.
fn unit_price(
    net: Decimal,
    fees: Option<Decimal>,
    quantity: Decimal,
    buy: bool,
) -> Option<Decimal> {
    let fees = fees.unwrap_or_default();
    let gross = if buy { net - fees } else { net + fees };
    gross
        .checked_div(quantity)
        .filter(|price| !price.is_sign_negative())
}

fn dividend(found: &mut Operations, paid: &Dividend, zone: Tz) {
    let value = amount(paid.amount).0;
    if value.is_zero() || paid.currency != EUR {
        return found.skip("dividend without an amount in euros");
    }
    let mut row = operation(
        reference("div", &paid.reference),
        paid.paid_on,
        zone,
        OperationType::Dividend,
        value,
        match &paid.instrument {
            Some(instrument) => format!("Dividend {}", name(instrument)),
            None => "Dividend".to_owned(),
        },
    );
    if let Some(instrument) = &paid.instrument {
        on_line(&mut row, instrument);
    }
    found.push(row);
}

fn movement(found: &mut Operations, moved: &Movement, zone: Tz, on_card: bool) {
    let value = amount(moved.amount).0;
    let (kind, value, label) = match moved.kind.as_str() {
        "DEPOSIT" => (OperationType::Transfer, value.abs(), "Deposit"),
        // A payment by card is a withdrawal like any other: the member's rules file it, and one that
        // reached another account of theirs is paired as a transfer.
        "WITHDRAW" if on_card => (OperationType::Other, -value.abs(), "Withdrawal"),
        "WITHDRAW" => (OperationType::Transfer, -value.abs(), "Withdrawal"),
        "TRANSFER" => (OperationType::Transfer, value, "Transfer"),
        "FEE" => (OperationType::Fee, -value.abs(), "Fee"),
        "INTEREST_ON_FREE_CASH" => (OperationType::Interest, value, "Interest on cash"),
        "LENDING_INTEREST" => (OperationType::Interest, value, "Share lending interest"),
        other => return found.skip(format!("cash movement {}", log_safe(other))),
    };
    if value.is_zero() || moved.currency != EUR {
        return found.skip("cash movement without an amount in euros");
    }
    found.push(operation(
        reference(MOVEMENT, &moved.reference),
        moved.date_time,
        zone,
        kind,
        value,
        label.to_owned(),
    ));
}

fn operation(
    external_id: String,
    at: DateTime<Utc>,
    zone: Tz,
    operation_type: OperationType,
    value: Decimal,
    description: String,
) -> SnapshotTransaction {
    SnapshotTransaction {
        external_id,
        date: at.with_timezone(&zone).date_naive(),
        description,
        amount: Amount(value),
        operation_type,
        counterparty: None,
        holding_id: None,
        isin: None,
        ticker: None,
        name: None,
        quantity: None,
        unit_price: None,
        fees: None,
    }
}

fn on_line(row: &mut SnapshotTransaction, instrument: &Instrument) {
    row.holding_id = Some(line_id(instrument));
    row.isin = normalize_isin(instrument.isin.as_deref());
    row.name = Some(name(instrument));
}

/// The id of a line: its ISIN, else Trading 212's own ticker (`AAPL_US_EQ`).
fn line_id(instrument: &Instrument) -> String {
    normalize_isin(instrument.isin.as_deref()).unwrap_or_else(|| {
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
        let id = instrument.ticker.replace(|c| !plain(c), "-");
        clip(&id, ID_MAX)
    })
}

fn name(instrument: &Instrument) -> String {
    let given = instrument.name.as_deref().unwrap_or_default();
    let clean = given.replace(char::is_control, " ");
    match clean.trim() {
        "" => line_id(instrument),
        name => clip(name, NAME_MAX).trim().to_owned(),
    }
}

fn reference(kind: &str, reference: &str) -> String {
    let plain = reference.replace(|c: char| !c.is_ascii_graphic(), "-");
    format!("{kind}-{}", clip(&plain, 80))
}

/// NUMERIC(20, 8).
fn amount(value: Decimal) -> Amount {
    Amount(value.round_dp(8))
}

fn log_safe(value: &str) -> String {
    clip(&crate::identity::common::log_safe(value).to_string(), 60)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    /// Through text, as an answer is read: a number keeps its digits.
    fn read<T: serde::de::DeserializeOwned>(value: Value) -> T {
        serde_json::from_str(&value.to_string()).unwrap()
    }

    fn order(id: i64, side: &str, kind: &str, net: &str, taxes: Value) -> HistoricalOrder {
        let net: Value = serde_json::from_str(net).unwrap();
        read(json!({
            "order": {"side": side, "instrument": {"ticker": "FAKEl_EQ", "isin": "GB00FAKE0011",
                "name": "Fake plc"}},
            "fill": {"id": id, "type": kind, "filledAt": "2026-01-05T23:30:00Z", "quantity": 10,
                "walletImpact": {"currency": "EUR", "netValue": net, "taxes": taxes}},
        }))
    }

    fn fee(quantity: i64) -> Value {
        json!([{"name": "CURRENCY_CONVERSION_FEE", "currency": "EUR", "quantity": quantity}])
    }

    fn rows(orders: Vec<HistoricalOrder>, dividends: Vec<Dividend>) -> Vec<SnapshotTransaction> {
        let history = History {
            orders: Some(orders),
            dividends: Some(dividends),
            movements: None,
        };
        operations(&history, chrono_tz::Europe::Paris)
    }

    #[test]
    fn a_price_leaves_the_fees_out_on_both_sides() {
        let orders = vec![
            order(2, "SELL", "TRADE", "98", fee(-2)),
            order(1, "BUY", "TRADE", "-102", fee(2)),
        ];
        let rows = rows(orders, vec![]);
        let figures: Vec<_> = rows
            .iter()
            .map(|r| (r.amount.0, r.unit_price.unwrap().0, r.fees.unwrap().0))
            .collect();
        assert_eq!(
            figures,
            [(d("-102"), d("10"), d("2")), (d("98"), d("10"), d("2"))]
        );
        // The day of the member's time zone, not of UTC.
        assert_eq!(rows[0].date.to_string(), "2026-01-06");
    }

    #[test]
    fn a_corporate_action_and_an_unfilled_order_are_not_trades() {
        let mut unfilled = order(3, "BUY", "TRADE", "10", json!(null));
        unfilled.fill = None;
        let mut split = order(4, "BUY", "STOCK_SPLIT", "10", json!(null));
        split.fill.as_mut().unwrap().wallet_impact = None;
        let cashless = order(5, "BUY", "TRADE", "null", json!(null));
        assert!(rows(vec![unfilled, split, cashless], vec![]).is_empty());
    }

    #[test]
    fn a_number_in_scientific_notation_is_read() {
        let rows = rows(vec![order(1, "BUY", "TRADE", "1.5E+2", json!([]))], vec![]);
        assert_eq!(rows[0].amount.0, d("-150"));
    }

    #[test]
    fn one_reference_is_one_operation_unless_its_rows_differ() {
        let paid = |amount: &str| -> Dividend {
            let amount: Value = serde_json::from_str(amount).unwrap();
            read(
                json!({"reference": "ref 1", "paidOn": "2026-02-01T08:00:00Z", "amount": amount,
                "currency": "EUR", "instrument": {"ticker": "FAKEl_EQ", "isin": "GB00FAKE0011"}}),
            )
        };
        // The same row twice (it moved to the next page meanwhile), then another part of it.
        let rows = rows(vec![], vec![paid("3"), paid("1"), paid("1")]);
        let ids: Vec<_> = rows
            .iter()
            .map(|r| (r.external_id.as_str(), r.amount.0))
            .collect();
        assert_eq!(ids, [("div-ref-1", d("1")), ("div-ref-1~2", d("3"))]);
    }
}
