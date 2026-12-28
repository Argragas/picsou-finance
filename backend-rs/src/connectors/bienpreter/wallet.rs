//! The wallet's operations as transactions, which add up to its balance.
//!
//! A repayment mixes the member's own capital coming back, gross interest and sometimes the tax
//! withheld: each part is a transaction when the parts are known and add up to the operation, from
//! its own details or else from the contract's schedule. One that cannot be split is a single move
//! from the loan, mostly capital.
//!
//! The site gives an operation no id. Its key hashes its day, label, projects and amount, numbered
//! when several are identical: which of them comes first does not matter.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};

use crate::ledger::sidecar::SidecarTransaction;
use crate::native_sidecars::bienpreter::{Contract, Operation};

/// The parts of a repayment: the key's suffix, the label and the kind `sidecar_import` reads.
const CAPITAL: (&str, &str, &str) = (":capital", "Capital remboursé", "LOAN");
const INTEREST: (&str, &str, &str) = (":interest", "Intérêts", "INCOME");
const TAX: (&str, &str, &str) = (":tax", "Prélèvements fiscaux et sociaux", "TAX");

/// Each operation's key, in the same order.
fn keys(operations: &[Operation]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    operations
        .iter()
        .map(|operation| {
            // A project keeps its id when it is renamed; a line without one is told by its text.
            let about = if operation.projects.is_empty() {
                operation.about.clone()
            } else {
                format!("{:?}", operation.projects)
            };
            let content = format!(
                "{}|{}|{about}|{:.2}",
                operation.date, operation.label, operation.amount_eur
            );
            let occurrence = seen.entry(content.clone()).or_default();
            let key = Sha256::digest(format!("{content}|{occurrence}").as_bytes());
            *occurrence += 1;
            hex::encode(key)[..32].to_owned()
        })
        .collect()
}

/// Every external id the operations may be stored under, whole or split.
pub(super) fn candidate_ids(operations: &[Operation]) -> Vec<String> {
    keys(operations)
        .into_iter()
        .flat_map(|key| [CAPITAL.0, INTEREST.0, TAX.0, ""].map(|suffix| format!("{key}{suffix}")))
        .collect()
}

/// The operations not in `stored` yet. One stored whole is not split later, nor the reverse.
pub(super) fn transactions(
    operations: &[Operation],
    contracts: &[Contract],
    stored: &HashSet<String>,
) -> Vec<SidecarTransaction> {
    let mut rows = Vec::new();
    for (operation, key) in operations.iter().zip(keys(operations)) {
        if [CAPITAL.0, INTEREST.0, TAX.0, ""]
            .iter()
            .any(|suffix| stored.contains(&format!("{key}{suffix}")))
        {
            continue;
        }
        let mut push = |suffix: &str, label: &str, amount: Decimal, kind: Option<&str>| {
            let description = match operation.about.as_str() {
                "" => label.to_owned(),
                about => format!("{label} : {about}"),
            };
            rows.push(SidecarTransaction {
                external_id: Some(format!("{key}{suffix}")),
                date: Some(operation.date),
                description: Some(description),
                amount: Some(amount),
                kind: kind.map(str::to_owned),
                ..Default::default()
            });
        };
        match parts(operation, contracts) {
            Some(parts) => {
                for ((suffix, label, kind), amount) in parts {
                    if !amount.is_zero() {
                        push(suffix, label, amount, Some(kind));
                    }
                }
            }
            None => push("", &operation.label, operation.amount_eur, kind(operation)),
        }
    }
    rows
}

/// What each operation adds to the capital lent, None when a repayment cannot be split: how much
/// of it was capital is then unknown.
pub(super) fn capital_moves(
    operations: &[Operation],
    contracts: &[Contract],
) -> Option<Vec<(NaiveDate, Decimal)>> {
    operations
        .iter()
        .filter(|operation| kind(operation) == Some("LOAN"))
        .map(|operation| {
            let back = if operation.label.starts_with("Remboursement") {
                let [(_, capital), ..] = parts(operation, contracts)?;
                capital
            } else {
                operation.amount_eur
            };
            Some((operation.date, -back))
        })
        .collect()
}

type Parts = [((&'static str, &'static str, &'static str), Decimal); 3];

/// What a repayment is made of, None for another operation or when its parts do not add up.
fn parts(operation: &Operation, contracts: &[Contract]) -> Option<Parts> {
    if !operation.label.starts_with("Remboursement") {
        return None;
    }
    let split = |capital: Decimal, interest: Decimal, tax: Decimal| {
        (capital + interest - tax == operation.amount_eur).then_some([
            (CAPITAL, capital),
            (INTEREST, interest),
            (TAX, -tax),
        ])
    };
    if operation.capital_eur.is_some() || operation.interest_eur.is_some() {
        let capital = operation.capital_eur.unwrap_or_default();
        let interest = operation.interest_eur.unwrap_or_default();
        // Some lines name a tax that the site takes in lines of their own instead.
        return split(capital, interest, operation.tax_eur.unwrap_or_default())
            .or_else(|| split(capital, interest, Decimal::ZERO));
    }
    let contract = contracts
        .iter()
        .find(|c| Some(c.id) == operation.contract)?;
    let (capital, interest) = contract
        .dues
        .iter()
        .filter(|due| due.paid && due.date == operation.date)
        .fold((Decimal::ZERO, Decimal::ZERO), |(c, i), due| {
            (c + due.capital_eur, i + due.interest_eur)
        });
    split(capital, interest, Decimal::ZERO)
}

/// What `sidecar_import` makes of an operation written whole; None leaves it to the member's rules.
fn kind(operation: &Operation) -> Option<&'static str> {
    let label = operation.label.to_lowercase();
    if label.starts_with("prélèvement") {
        Some("TAX")
    } else if label.starts_with("bonus") {
        Some("INCOME")
    } else if !operation.projects.is_empty() || label.contains("prêt") {
        Some("LOAN")
    } else if ["dépôt", "retrait", "virement"]
        .iter()
        .any(|word| label.contains(word))
    {
        Some("TRANSFER")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_sidecars::bienpreter::Due;

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    fn operation(label: &str, projects: &[u64], amount: &str) -> Operation {
        Operation {
            date: "2026-02-10".parse().unwrap(),
            label: label.to_owned(),
            about: "Projet Alpha".to_owned(),
            projects: projects.to_vec(),
            contract: None,
            amount_eur: d(amount),
            capital_eur: None,
            interest_eur: None,
            tax_eur: None,
        }
    }

    /// Suffix, amount and kind of each row.
    fn rows(operation: &Operation, contracts: &[Contract]) -> Vec<(String, Decimal, String)> {
        transactions(std::slice::from_ref(operation), contracts, &HashSet::new())
            .into_iter()
            .map(|row| {
                let id = row.external_id.unwrap();
                (
                    id[32..].to_owned(),
                    row.amount.unwrap(),
                    row.kind.unwrap_or_default(),
                )
            })
            .collect()
    }

    fn expected(rows: &[(&str, &str, &str)]) -> Vec<(String, Decimal, String)> {
        rows.iter()
            .map(|(suffix, amount, kind)| ((*suffix).to_owned(), d(amount), (*kind).to_owned()))
            .collect()
    }

    #[test]
    fn a_repayment_is_split_only_when_its_parts_add_up() {
        let mut repayment = operation("Remboursement mensuel", &[1], "107.00");
        repayment.capital_eur = Some(d("100.00"));
        repayment.interest_eur = Some(d("10.00"));
        repayment.tax_eur = Some(d("3.00"));
        assert_eq!(
            rows(&repayment, &[]),
            expected(&[
                (":capital", "100.00", "LOAN"),
                (":interest", "10.00", "INCOME"),
                (":tax", "-3.00", "TAX"),
            ])
        );
        // The tax it names is taken by other lines.
        repayment.amount_eur = d("110.00");
        assert_eq!(
            rows(&repayment, &[]),
            expected(&[
                (":capital", "100.00", "LOAN"),
                (":interest", "10.00", "INCOME"),
            ])
        );
        repayment.amount_eur = d("120.00");
        assert_eq!(rows(&repayment, &[]), expected(&[("", "120.00", "LOAN")]));
    }

    #[test]
    fn a_repayment_that_cannot_be_split_leaves_the_capital_unknown() {
        let lent = operation("Intention de prêt acceptée", &[1], "-500.00");
        let deposit = operation("Dépôt de fonds", &[], "500.00");
        let mut repayment = operation("Remboursement mensuel", &[1], "110.00");
        repayment.capital_eur = Some(d("100.00"));
        repayment.interest_eur = Some(d("10.00"));
        let mut operations = vec![repayment, lent, deposit];
        let day = operations[0].date;
        assert_eq!(
            capital_moves(&operations, &[]),
            Some(vec![(day, d("-100")), (day, d("500"))])
        );
        operations[0].amount_eur = d("120.00");
        assert_eq!(capital_moves(&operations, &[]), None);
    }

    #[test]
    fn an_early_repayment_without_details_is_read_from_the_schedule() {
        let mut repayment = operation("Remboursement anticipé total", &[1], "505.00");
        repayment.contract = Some(7);
        let due = |date: &str, paid, capital: &str, interest: &str| Due {
            date: date.parse().unwrap(),
            paid,
            capital_eur: d(capital),
            interest_eur: d(interest),
            net_interest_eur: None,
        };
        let mut contract = Contract {
            id: 7,
            project: "Projet Alpha".to_owned(),
            rate_percent: None,
            signed_on: "2026-01-10".parse().unwrap(),
            amount_eur: d("500"),
            capital_left_eur: Decimal::ZERO,
            dues: vec![
                due("2026-02-10", true, "0", "5"),
                due("2026-02-10", true, "500", "0"),
            ],
        };
        assert_eq!(
            rows(&repayment, std::slice::from_ref(&contract)),
            expected(&[(":capital", "500", "LOAN"), (":interest", "5", "INCOME"),])
        );
        contract.dues[1].paid = false;
        assert_eq!(
            rows(&repayment, &[contract]),
            expected(&[("", "505.00", "LOAN")])
        );
    }

    #[test]
    fn each_label_has_its_kind() {
        for (label, projects, kind) in [
            ("Dépôt de fonds", &[][..], "TRANSFER"),
            ("Retrait de fonds", &[], "TRANSFER"),
            ("Bonus", &[], "INCOME"),
            ("Prélèvements fiscaux", &[], "TAX"),
            ("Intention de prêt acceptée", &[1], "LOAN"),
            ("Rétractation de l'intention de prêt", &[1], "LOAN"),
            ("Vente de prêt", &[1], "LOAN"),
            ("Libellé inconnu", &[], ""),
        ] {
            assert_eq!(
                rows(&operation(label, projects, "10"), &[]),
                expected(&[("", "10", kind)]),
                "{label}"
            );
        }
    }
}
