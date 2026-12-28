//! The wallet's operations as transactions, which add up to its balance.

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::Deserialize;

use super::MAX_NAME_LENGTH;
use crate::AppState;
use crate::db::DbHandle;
use crate::ledger::categorize;
use crate::ledger::model::Account;
use crate::ledger::sidecar::SidecarTransaction;
use crate::ledger::sidecar_import::{self, SidecarProvider};

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Operation {
    /// Bricks' id, with the contract's for a revenue shared between several.
    id: String,
    pub date: NaiveDate,
    kind: String,
    /// The project it is about, when there is one.
    about: Option<String>,
    pub amount_eur: Decimal,
}

impl Operation {
    /// Money put in the project of that name, or its capital paid back.
    pub(super) fn is_capital_of(&self, project: &str) -> bool {
        // A contract's name is cut shorter than the operation's.
        let about = self.about.as_deref();
        about.is_some_and(|a| a.chars().take(MAX_NAME_LENGTH).eq(project.chars()))
            && describe(&self.kind).1 == Some("LOAN")
    }
}

/// The operations when they add up to the wallet, None (no transaction is written) otherwise.
pub(super) fn accept(raw: serde_json::Value, wallet_eur: Decimal) -> Option<Vec<Operation>> {
    let operations: Vec<Operation> = serde_json::from_value(raw).ok()?;
    (operations.iter().map(|o| o.amount_eur).sum::<Decimal>() == wallet_eur).then_some(operations)
}

/// The label of an operation's kind, and what `sidecar_import` makes of it; one never seen keeps
/// Bricks' word and is left to the member's rules.
fn describe(kind: &str) -> (String, Option<&'static str>) {
    let (label, hint) = match kind {
        "recurring_revenue" => ("Intérêts", "INCOME"),
        "refer_legacy" => ("Parrainage", "INCOME"),
        "withholding_tax" => ("Prélèvements fiscaux et sociaux", "TAX"),
        "topup_card" => ("Dépôt par carte", "TRANSFER"),
        "withdrawal" => ("Retrait", "TRANSFER"),
        "primary_purchase_with_refund" => ("Achat de briques", "LOAN"),
        "primary_purchase_refund" => ("Achat de briques annulé", "LOAN"),
        "obligation_principal_repayment_partial" => ("Capital remboursé", "LOAN"),
        "company_investment" => ("Investissement dans Bricks", "LOAN"),
        "refund_partial_company_investment" => {
            ("Investissement dans Bricks, remboursement partiel", "LOAN")
        }
        "adjustment" => return ("Ajustement".to_owned(), None),
        // The other kinds of a family seen: a whole repayment, another way to top up.
        k if k.starts_with("obligation_principal_repayment") => ("Capital remboursé", "LOAN"),
        k if k.starts_with("primary_purchase") => ("Achat de briques", "LOAN"),
        k if k.starts_with("topup") => ("Dépôt", "TRANSFER"),
        other => return (other.replace('_', " "), None),
    };
    (label.to_owned(), Some(hint))
}

fn transaction(operation: &Operation) -> SidecarTransaction {
    let (label, kind) = describe(&operation.kind);
    SidecarTransaction {
        external_id: Some(operation.id.clone()),
        date: Some(operation.date),
        description: Some(match &operation.about {
            Some(about) => format!("{label} : {about}"),
            None => label,
        }),
        amount: Some(operation.amount_eur),
        kind: kind.map(str::to_owned),
        ..Default::default()
    }
}

/// The operations not stored yet, as transactions of the wallet.
pub(super) async fn import(
    state: &AppState,
    conn: &mut DbHandle<'_>,
    account: &Account,
    operations: &[Operation],
) -> sqlx::Result<()> {
    let rows: Vec<SidecarTransaction> = operations
        .iter()
        .filter(|o| !o.amount_eur.is_zero())
        .map(transaction)
        .collect();
    let now = state.clock.now();
    let knowledge_base = state.ledger.knowledge_base_on(&mut *conn).await?;
    let context =
        categorize::load_context_on(&mut *conn, knowledge_base, account.member_id, now).await?;
    let inserted =
        sidecar_import::import(conn, account, &rows, &context, SidecarProvider::Bricks, now)
            .await?;
    tracing::info!(
        "Bricks imported {inserted} wallet transactions (account={})",
        account.id
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MAX_NAME_LENGTH, Operation, describe};

    #[test]
    fn a_kind_never_seen_takes_its_familys_meaning_or_none() {
        for (kind, label, hint) in [
            (
                "obligation_principal_repayment_partial",
                "Capital remboursé",
                Some("LOAN"),
            ),
            (
                "obligation_principal_repayment_total",
                "Capital remboursé",
                Some("LOAN"),
            ),
            ("primary_purchase", "Achat de briques", Some("LOAN")),
            ("topup_transfer", "Dépôt", Some("TRANSFER")),
            ("a_new_kind", "a new kind", None),
        ] {
            assert_eq!(describe(kind), (label.to_owned(), hint), "{kind}");
        }
    }

    #[test]
    fn a_long_project_name_is_compared_as_the_contract_keeps_it() {
        let name = "é".repeat(150);
        let bought: Operation = serde_json::from_value(serde_json::json!({
            "id": "o-1", "date": "2030-01-15", "kind": "primary_purchase", "about": name,
            "amountEur": "-10.00",
        }))
        .unwrap();
        let kept: String = name.chars().take(MAX_NAME_LENGTH).collect();
        assert!(bought.is_capital_of(&kept));
        assert!(!bought.is_capital_of("é"));
    }
}
