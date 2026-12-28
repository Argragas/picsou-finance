# Feature: Trading 212

> Last updated: 2026-12-28

> **Unverified.** Written from the [official API reference](https://docs.trading212.com/api), and tested on
> synthetic answers alone. Nobody has run it on a real account yet: compare the balance, a purchase and a sale
> with the ones Trading 212 shows.

## Context

Imports a Trading 212 Invest or Stocks ISA account: positions, cash, orders, dividends, deposits, withdrawals,
fees and interest. Trading 212 has no API for CFD accounts. The API is in beta (v0).

## How it works

1. In the Trading 212 app: **Settings → API (Beta) → Generate API key**. The key needs the account data,
   portfolio and history (orders, dividends, transactions) permissions, and never the one that places orders.
   The secret is shown once; an older key has none, and the field stays empty. If the key is restricted to trusted IP addresses, the address of the server that
   runs Picsou must be among them.
2. **Connections → Trading 212**: the key is tried by reading the account, then stored encrypted
   (`trading212_connection`, one row per member) with the positions it gave.
3. The history follows in the background. The panel shows it while it runs, and says when the key lacks a
   permission (`FORBIDDEN`, the other parts are imported) or when it failed (`FAILED`, nothing of it is
   written).

Each sync (the button, Sync All, the daily job, MCP) does the same. The account is a `COMPTE_TITRES` whose
external id is `t212_<account id>`; the money of the card is a second account (see Gotchas).

### Mapping

| Trading 212 | Picsou |
|---|---|
| position, `walletImpact.currentValue` and `totalCost` | line under its ISIN, value in euros, gain = value − cost |
| `cash.availableToTrade + inPies + reservedForOrders` | cash |
| `totalValue − investments.currentValue − the cash above` | balance of the card's `CHECKING` account |
| order with a `TRADE` fill | `BUY` / `SELL`, id `fill-<fill id>` |
| dividend | `DIVIDEND`, id `div-<reference>` |
| `DEPOSIT`, `WITHDRAW`, `TRANSFER` | `TRANSFER`, id `tx-<reference>`; a `WITHDRAW` is `OTHER` on the card's account |
| `FEE` | `FEE` |
| `INTEREST_ON_FREE_CASH`, `LENDING_INTEREST` | `INTEREST` |

### Key files

- `backend-rs/src/sync/trading212/client.rs`: the GET requests, the pages, the rate limit
- `backend-rs/src/sync/trading212/mapping.rs`: answers to a snapshot
- `backend-rs/src/sync/trading212/service.rs`: connect, sync, status, the history import
- `frontend/src/components/sync/Trading212Panel.tsx`

## Technical choices

| Choice | Why |
|---|---|
| Written through the snapshot contract | [ADR](../decisions/2026-12-27-trading-212-through-the-snapshot-contract.md) |
| Values from `walletImpact` | `currentPrice` is in the instrument's currency, which is pence for London |
| Balance = positions + cash | `totalValue` was read at another moment, and the contract checks the sum |
| A key without a secret goes alone in `Authorization` | `legacyApiKeyHeader` in the reference, which does not give its format: untested on a real key |
| Only the query of `nextPagePath` is used | the key must never follow a host or a path an answer names |
| A 429 waits for `x-ratelimit-reset` (60 s at most, 3 times) | limits are per account and per endpoint |

## Gotchas

- **`netValue` is read as the cash that moved, taxes included.** The reference does not say so. If it is net of
  them, `mapping::unit_price` and the amount of a trade are off by the fees. Check it first on a real account.
- **Corporate actions are skipped** (splits, spin-offs, stock dividends): the position counts them, no operation
  shows them. The log gives their number.
- **An account in another currency than the euro is refused** (`UNSUPPORTED_CURRENCY`).
- **The money set aside for the card has no field of its own**: only the total counts it. From one euro up it opens
  a `CHECKING` account, `t212_<account id>-card`, which then stays, even empty. All the cash movements (`tx-…`)
  are its operations, those imported before are moved to it, and the securities account keeps the orders and the
  dividends. The API lists no transfer between the two. Deleted by the member, it still owns the movements:
  none is stored meanwhile, and the sync after its restoration brings them.
- **A payment by card is a `WITHDRAW`**: a date and an amount, without the merchant. A real withdrawal looks the
  same; it is paired as a transfer when it reached another account of the member.
- **The days before the connection are worked out** once the whole history is read: the securities from the
  trades at the prices of then (`ledger::reconstruct`), the cash from every operation
  (`connectors::past_days`). The API never says how the cash was shared between the card and the account:
  before the connection all of it is drawn on the card when there is one, else with the securities, whose
  days start at the first trade. The
  operations may miss the cash by up to 1% of the amounts traded, which covers taxes left out of `netValue`;
  further off, or when the key cannot read a part of the history, no past cash or securities day is drawn.
  A day on which a line held has no price is left out, and no past day is drawn after a split: its
  trades count other units than its prices. Other corporate actions leave the curve short of the units they gave.
- Positions missing from an answer while the summary says money is invested: `PORTFOLIO_INCOMPLETE`, nothing
  is written.
- A key replaced or removed during an import: `revision` no longer matches, and the import writes nothing.
- Pies are not told apart: their positions are in the account's.

## Tests

- `backend-rs/tests/integration/sync/trading212.rs`, and the unit tests of `mapping.rs`
- `frontend/src/pages/sync/Trading212Tab.test.tsx`

## Links

- [Snapshot contract](./snapshot-contract.md)
- [Bank sync](./bank-sync.md)
