//! The past prices a replay of trades needs (`ledger::reconstruct`), asked before it runs.

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;

use crate::AppState;
use crate::ledger::model::TransactionType;
use crate::ledger::transactions;

/// The day each instrument was first traded.
#[derive(Default)]
pub struct FirstTrades(BTreeMap<String, NaiveDate>);

impl FirstTrades {
    pub fn note(&mut self, ticker: &str, day: NaiveDate) {
        self.0
            .entry(ticker.to_owned())
            .and_modify(|first| *first = (*first).min(day))
            .or_insert(day);
    }
}

/// Daily prices of every instrument the accounts traded, each from its own first trade, sold lines
/// included, so the reconstruction can value its days. `first` holds the trades not stored yet. The
/// stored ones count too: a backfill that failed when they were imported is asked again, while a
/// ticker whose prices are already complete is skipped by the backfill itself. Never fatal: the
/// prices draw the history, they are not the import. `source` names the caller in the logs.
pub async fn backfill(
    state: &AppState,
    source: &str,
    member_id: i64,
    account_ids: &[i64],
    mut first: FirstTrades,
) {
    let mut conn = state.db.pool_handle();
    match transactions::find_synced_by_accounts(&mut conn, account_ids).await {
        Ok(rows) => {
            for row in rows.iter().filter(|row| {
                matches!(
                    row.tx_type,
                    Some(TransactionType::Buy | TransactionType::Sell)
                )
            }) {
                if let Some(ticker) = row.ticker.as_deref() {
                    first.note(ticker, row.date);
                }
            }
        }
        Err(e) => tracing::warn!("{source}: stored trades not read for the price backfill: {e}"),
    }
    // A line that follows another instrument's price (#1034) needs that instrument's history from
    // the line's first trade, or the replay drops every day before it.
    match crate::accounts::price_alias::aliases_of(&mut conn, member_id).await {
        Ok(aliases) => {
            let followed: Vec<(String, NaiveDate)> = first
                .0
                .iter()
                .filter_map(|(ticker, day)| {
                    aliases
                        .get(&ticker.to_uppercase())
                        .map(|target| (target.clone(), *day))
                })
                .collect();
            for (target, day) in followed {
                first.note(&target, day);
            }
        }
        Err(e) => tracing::warn!("{source}: price aliases not read for the price backfill: {e}"),
    }
    // One backfill per first day: from one earlier start, a ticker first traded later would
    // never read as covered and would be fetched again on every sync.
    let mut by_start: BTreeMap<NaiveDate, BTreeSet<String>> = BTreeMap::new();
    for (ticker, day) in first.0 {
        by_start.entry(day).or_default().insert(ticker);
    }
    for (from, tickers) in by_start {
        match state
            .connectors
            .seams
            .price_backfill
            .backfill(&tickers, from)
            .await
        {
            Ok(saved) => tracing::info!(
                "{source} backfilled {saved} price(s) for {} instrument(s) from {from}",
                tickers.len()
            ),
            Err(e) => tracing::warn!(
                "{source} price backfill failed; the reconstructed history will be shorter: {e}"
            ),
        }
    }
}
