# Feature: Bienprêter connector

> Last updated: 2026-12-28

> **Unverified.** The pages and answers it reads were checked against the live site, but the
> connector itself has never signed in to a real account. The panel says so (`unverified`).

## Context

Bienprêter is a French crowdlending platform: members lend to companies and are repaid every month.
It has no public API. This connector imports the loans, their schedules, the wallet balance and the
wallet's operations.

## How it works

The site is a Symfony application without a captcha, so the reader is plain HTTPS inside the app:
there is no sidecar container
([ADR](../decisions/2026-12-28-bienpreter-native-connector.md)).

| What | Where it is read | Written as |
|---|---|---|
| Loans and schedules | JSON, `/api/v1/contracts` and `/api/v1/contracts/{id}` | `bienpreter_loans`, one `CROWDFUNDING` account, a line per contract still owing capital |
| Interest net of tax | `interestAmountNet` of each instalment | `crowdfunding_instalment.net_interest_eur`, beside the gross amount |
| Wallet balance | the account pages, `user.lastBalanceAmount` | `bienpreter_wallet`, a `CHECKING` account |
| Operations | HTML, `/u/operations`, ten per page | the wallet's transactions |

### Key files

- `backend-rs/src/native_sidecars/bienpreter/mod.rs` — sign-in, session cookies, API reads
- `backend-rs/src/native_sidecars/bienpreter/pages.rs` — forms, balance and operations table
- `backend-rs/src/connectors/bienpreter/` — routes, import, lines and schedules, wallet transactions
- `backend-rs/migrations/V186__bienpreter_sidecar_session.sql` and SQLite `V33`
- `backend-rs/migrations/V187__crowdfunding_net_interest.sql` and SQLite `V34`
- `frontend/src/components/crowdfunding/net-interest.ts` — the loans read net of tax
- `frontend/src/components/sync/BienpreterPanel.tsx` — the shared sidecar panel, marked unverified

### Flow

```
e-mail + password -> /connexion -> (code, when turned on) -> cookies, encrypted
queued import     -> contracts -> each schedule -> balance -> operations -> one transaction
```

A sync reuses the cookies and never signs in. "Stay signed in" is ticked at sign-in, so the cookies may
outlive the site's own session. A cookie the site replaced is stored before the import is written, and
also when the read then fails.

## Technical choices

| Choice | Why | Rejected alternative |
|--------|-----|----------------------|
| Native reader | No captcha, no browser needed | A Python sidecar and its container |
| One line per contract | A member can lend twice to one project, on two schedules | One line per project |
| Password never stored | A session that ends asks for a new sign-in | Signing in again on its own |
| Operations only when they reconcile | Their count and their sum must equal the site's count and the balance; else the loans and balance are imported without them | Writing a partial history |

## Gross or net interest

The account page offers a Gross / Net choice (gross by default, remembered on the device) when every loan
that paid interest has a net amount. It applies to the loans, the instalments to come, the charts and the
loan's sheet, which shows both. La Première Brique and loans entered by hand give the gross amount only: no
choice, always gross. The net amounts are the site's own, never computed by Picsou.

## Gotchas / Pitfalls

- Loans imported before `V187` have no net amount until the next sync; the choice appears then.

- An operation has no id. Its key hashes its day, label, projects and amount, numbered when several are
  identical.
- A repayment is split into capital, interest and tax only when the parts add up to it. One already
  stored whole is never split later.
- The API gives no late flag: a loan is late once an unpaid instalment's date is past. No late loan was
  available to compare with.
- An empty list of contracts for a member who has loans is refused (`PORTFOLIO_INCOMPLETE`).
- Both accounts' curves go back to the first operation. The days before the account was created are worked
  out from the operations (`connectors::past_days`): the wallet from all of them, the loans from the capital
  lent, repaid and sold. Nothing is drawn when they miss today's value by more than a cent, or when a
  repayment could not be split. From the first import on, each sync writes the value it read.
- The page asking for a code, a withdrawal and a late loan were never seen. The code form is read as
  served.
- The operations are read again in full at every sync, one request per ten: up to 500 pages.

## Tests

- `backend-rs/tests/integration/connectors/bienpreter.rs` — sign-in, import, renewal and failures against a fake site
- `backend-rs/src/native_sidecars/bienpreter/pages.rs` (unit) — pages with synthetic content
- `backend-rs/src/connectors/bienpreter/wallet.rs` (unit) — splitting a repayment, kinds
- `frontend/src/components/crowdfunding/{loan-display,platform-line}.test.ts` — the platform's name and lines
- `frontend/src/components/crowdfunding/net-interest.test.ts` — the net figures

## Links

- Related ADR: [Bienprêter through a native reader](../decisions/2026-12-28-bienpreter-native-connector.md)
