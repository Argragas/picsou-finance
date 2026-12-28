//! The loans account's lines and each loan's own figures (`ledger::crowdfunding_loans`), one per
//! contract: a member can lend twice to one project, on two schedules.

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};

use crate::ledger::crowdfunding_loans::{InstalmentRecord, LoanRecord, Product};
use crate::ledger::model::HoldingDraft;
use crate::ledger::providers;
use crate::native_sidecars::bienpreter::Contract;

/// `account_holding.name` and `crowdfunding_loan.name` are VARCHAR(255).
const NAME_MAX: usize = 255;
/// The one word `InstalmentRecord::is_scheduled` reads as still owed; the site says "A venir".
const SCHEDULED: &str = "SCHEDULED";
/// `crowdfunding_loan.rate_percent` is a NUMERIC(9, 4); a rate this high is a misread one.
const RATE_LIMIT: Decimal = Decimal::from_parts(1_000, 0, 0, false, 0);

/// The ticker of the loans account's line for a contract, `BIENPRETER-<hash of its id>`.
pub fn line_ticker(project_key: &str) -> String {
    let digest = hex::encode(Sha256::digest(project_key.as_bytes()));
    format!(
        "{}{}",
        providers::BIENPRETER_LINE_PREFIX,
        digest[..16].to_uppercase()
    )
}

fn name(contract: &Contract) -> String {
    contract.project.trim().chars().take(NAME_MAX).collect()
}

/// A line per contract still owing capital, valued at that capital and costing the same: capital
/// already repaid is no loss, and the interest is in the wallet's transactions.
pub(super) fn lines(contracts: &[Contract], synced_at: DateTime<Utc>) -> Vec<HoldingDraft> {
    contracts
        .iter()
        .filter(|c| c.capital_left_eur > Decimal::ZERO)
        .map(|contract| {
            let value = contract.capital_left_eur;
            HoldingDraft {
                ticker: line_ticker(&contract.id.to_string()),
                name: Some(name(contract)),
                quantity: Decimal::ONE,
                average_buy_in: Some(value),
                current_price: Some(value),
                quote_currency: Some("EUR".to_owned()),
                provider_value_eur: Some(value),
                provider_price_date: None,
                provider_pnl_eur: Some(Decimal::ZERO),
                last_synced_at: Some(synced_at),
                provider_wealth_tier: None,
                isin: None,
            }
        })
        .collect()
}

/// Every contract, repaid ones included, with its schedule. A loan is late once an instalment is
/// unpaid past its date: the API carries no such flag, and no late loan was ever seen.
pub(super) fn records(contracts: &[Contract], today: NaiveDate) -> Vec<LoanRecord> {
    contracts
        .iter()
        .map(|contract| {
            // No capital left is not enough: interest may still be due, or the schedule not be there.
            let repaid = contract.capital_left_eur.is_zero()
                && !contract.dues.is_empty()
                && contract.dues.iter().all(|due| due.paid);
            LoanRecord {
                product: Product::Operation,
                project_key: contract.id.to_string(),
                name: name(contract),
                status: Some(
                    if repaid {
                        "Prêt remboursé"
                    } else {
                        "Prêt en cours"
                    }
                    .to_owned(),
                ),
                rate_percent: contract.rate_percent.filter(|r| r.abs() < RATE_LIMIT),
                collected_on: Some(contract.signed_on),
                maturity_on: contract.dues.last().map(|due| due.date),
                invested_eur: contract.amount_eur,
                capital_repaid_eur: contract.amount_eur - contract.capital_left_eur,
                repaid,
                late: !repaid
                    && contract
                        .dues
                        .iter()
                        .any(|due| !due.paid && due.date < today),
                instalments: (1..)
                    .zip(&contract.dues)
                    .map(|(number, due)| InstalmentRecord {
                        number: Some(number),
                        status: if due.paid { "Versée" } else { SCHEDULED }.to_owned(),
                        paid: due.paid,
                        due_on: Some(due.date),
                        paid_on: due.paid.then_some(due.date),
                        amount_eur: Some(due.capital_eur + due.interest_eur),
                        capital_eur: Some(due.capital_eur),
                        interest_eur: Some(due.interest_eur),
                        net_interest_eur: due.net_interest_eur,
                        ..Default::default()
                    })
                    .collect(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_sidecars::bienpreter::Due;

    #[test]
    fn a_loan_without_capital_left_is_repaid_only_once_its_whole_schedule_is_paid() {
        let due = |date: &str, paid, capital: i64| Due {
            date: date.parse().unwrap(),
            paid,
            capital_eur: Decimal::from(capital),
            interest_eur: Decimal::ONE,
            net_interest_eur: None,
        };
        let mut contract = Contract {
            id: 7,
            project: "Projet Alpha".to_owned(),
            rate_percent: None,
            signed_on: "2026-01-10".parse().unwrap(),
            amount_eur: Decimal::from(100),
            capital_left_eur: Decimal::ZERO,
            dues: vec![due("2026-02-10", true, 100), due("2026-03-10", true, 0)],
        };
        let state = |contract: &Contract| {
            let today = "2026-04-01".parse().unwrap();
            let record = records(std::slice::from_ref(contract), today).remove(0);
            (record.repaid, record.late)
        };
        assert_eq!(state(&contract), (true, false));
        contract.dues[1].paid = false;
        assert_eq!(state(&contract), (false, true));
        contract.dues.clear();
        assert_eq!(state(&contract), (false, false));
    }
}
