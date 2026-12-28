//! What a contract cost, pays and still owes, as the one loan of its account
//! (`ledger::crowdfunding_loans`).

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;

use super::Contract;
use crate::db::DbHandle;
use crate::ledger::crowdfunding_loans::{self, InstalmentRecord, LoanRecord, Product, Provider};
use crate::ledger::model::Account;

/// The one word `InstalmentRecord::is_scheduled` reads as still owed.
const SCHEDULED: &str = "SCHEDULED";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Kind {
    /// A bond or a loan: a rate, a term and its capital paid back on a schedule.
    Bond,
    /// A share of a project's revenue, whose brick price moves.
    Royalty,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Payment {
    date: NaiveDate,
    paid: bool,
    capital_eur: Decimal,
    /// None for a payment to come whose interest Bricks does not give.
    interest_eur: Option<Decimal>,
}

/// What a royalty's bricks were worth from a day on.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Worth {
    pub date: NaiveDate,
    pub value_eur: Decimal,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Details {
    kind: Kind,
    invested_on: NaiveDate,
    invested_eur: Decimal,
    repaid_eur: Decimal,
    rate_percent: Option<Decimal>,
    maturity_on: Option<NaiveDate>,
    late: bool,
    payments: Vec<Payment>,
    /// By date; empty for a bond, worth the capital still owed.
    #[serde(default)]
    pub worth: Vec<Worth>,
}

/// The sidecar's details when they fit the contract's value, None (the value is written alone)
/// otherwise.
pub(super) fn accept(raw: serde_json::Value, refunded: bool, value: Decimal) -> Option<Details> {
    let details: Details = serde_json::from_value(raw).ok()?;
    let amounts = [details.invested_eur, details.repaid_eur]
        .into_iter()
        .chain(details.payments.iter().map(|p| p.capital_eur))
        .chain(details.payments.iter().filter_map(|p| p.interest_eur))
        .chain(details.worth.iter().map(|w| w.value_eur));
    let sound = amounts.into_iter().all(|a| a >= Decimal::ZERO)
        && match details.kind {
            Kind::Bond => details.invested_eur - details.repaid_eur == value,
            // What a royalty that ended gave back is not known: its loan is closed instead.
            Kind::Royalty => !refunded,
        };
    sound.then_some(details)
}

/// What the account's value is compared with. A bond is worth the capital still owed and costs
/// the same: capital paid back is no loss, and the interest goes to the wallet. A royalty costs
/// what its bricks were bought for, as last read when this sync has no details.
pub(super) async fn invested(
    conn: &mut DbHandle<'_>,
    contract: &Contract,
    existing: Option<&Account>,
) -> sqlx::Result<Decimal> {
    if contract.refunded {
        return Ok(contract.value_eur);
    }
    if let Some(details) = &contract.details {
        return Ok(match details.kind {
            Kind::Bond => contract.value_eur,
            Kind::Royalty => details.invested_eur,
        });
    }
    let Some(account) = existing else {
        return Ok(contract.value_eur);
    };
    Ok(crowdfunding_loans::find_by_account(&mut *conn, account.id)
        .await?
        .into_iter()
        .find(|loan| loan.product == Product::Royalty)
        .map_or(contract.value_eur, |loan| loan.invested_eur))
}

/// The contract's loan. Without details, the one stored stays as last read, or ends with a
/// refunded contract.
pub(super) async fn write(
    conn: &mut DbHandle<'_>,
    account_id: i64,
    contract: &Contract,
    synced_at: DateTime<Utc>,
) -> sqlx::Result<()> {
    let Some(details) = &contract.details else {
        if contract.refunded {
            crowdfunding_loans::close(conn, account_id, synced_at).await?;
        }
        return Ok(());
    };
    let loan = record(contract, details, synced_at.date_naive());
    crowdfunding_loans::write(conn, account_id, Provider::Bricks, &[loan], synced_at).await
}

fn record(contract: &Contract, details: &Details, today: NaiveDate) -> LoanRecord {
    LoanRecord {
        product: match details.kind {
            Kind::Bond => Product::Operation,
            Kind::Royalty => Product::Royalty,
        },
        project_key: contract.external_id.clone(),
        name: contract.name.clone(),
        status: None,
        rate_percent: details.rate_percent,
        collected_on: Some(details.invested_on),
        maturity_on: details.maturity_on,
        invested_eur: details.invested_eur,
        capital_repaid_eur: details.repaid_eur,
        repaid: contract.refunded,
        late: details.late && !contract.refunded,
        instalments: (1..)
            .zip(&details.payments)
            .map(|(number, payment)| InstalmentRecord {
                number: Some(number),
                status: if payment.paid { "PAID" } else { SCHEDULED }.to_owned(),
                paid: payment.paid,
                due_on: Some(payment.date),
                // Capital paid back is dated by the end of its month, which may be to come.
                paid_on: payment.paid.then(|| payment.date.min(today)),
                amount_eur: payment.interest_eur.map(|i| i + payment.capital_eur),
                capital_eur: Some(payment.capital_eur),
                interest_eur: payment.interest_eur,
                ..Default::default()
            })
            .collect(),
    }
}
