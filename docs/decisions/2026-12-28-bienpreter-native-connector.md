# ADR: Bienprêter through a native reader of its pages and its private API

> Date: 2026-12-28
> Status: 🟡 Proposed

## Context

Bienprêter publishes no API. Its site signs in with a plain form, without a captcha. The loans and their
schedules come from a JSON API behind the session cookie; the wallet's operations exist only as HTML
pages.

## Decision

1. The connector is `native_sidecars/bienpreter`, served in-process only: no container, no profile.
2. The session is the site's cookies, encrypted like any sidecar session. The password is never stored.
3. The loans are one `CROWDFUNDING` account with a line per contract, as La Première Brique's
   ([ADR](2026-12-14-premiere-brique-one-account.md)). The line is the contract, not the project: two
   contracts on one project have two schedules.
4. The operations are written only when their count and their sum match the site's. Otherwise the loans
   and the balance are imported alone.

## Alternatives considered

### A Python sidecar

- **Pros**: same shape as the older connectors
- **Cons**: a container to run for what is plain HTTPS

### Loans and balance without the operations

- **Pros**: no HTML to read, far fewer requests
- **Cons**: interest and withheld tax would be missing from the member's history

## Reasoning

Nothing on the site needs a browser, which is the case the native readers exist for. The check on the
operations makes a change in the HTML visible instead of silently writing wrong amounts.

## Trade-offs accepted

- The API is private and the pages are HTML: either can change without notice.
- Each sync reads every page of operations again.
- A member whose session ends signs in by hand.

## Consequences

- `SidecarBank::Bienpreter`, migrations V186 and SQLite V33, `/api/bienpreter`.
- `BIENPRETER-` tickers are never market priced.
- The connector ships as unverified until a member runs it on a real account.
