# ADR: Trading 212 is read in the backend and written through the snapshot contract

> Date: 2026-12-27
> Status: ✅ Active

## Context

Trading 212 has an official HTTP API (v0, beta) that a member opens with a key of their own. It gives the
account's value, its positions, and the history of its orders, dividends and cash movements, for Invest and
Stocks ISA accounts. There is no login to automate, no browser and no second factor.

## Decision

1. **The connector lives in the backend** (`sync/trading212`), beside Interactive Brokers and Wise. A sidecar
   exists to isolate a scraped login; an HTTP client with a key needs none.
2. **It builds a `Snapshot` and calls `snapshot::validate` and `snapshot::write`.** The checks, the holdings,
   the operations and their categories, and the day's balance point are the ones of the push hook. The
   connector holds only the HTTP client, the mapping and its connection.
3. **It sends GET requests alone.** No code in Picsou can place an order, whatever the key allows.
4. **The history is read whole on each sync, in the background.** Operations have stable ids, so a row already
   stored is known. Fifty rows a request and twenty requests a minute make a thousand operations a minute.
5. **The past curve is not drawn.** The API has no past balance, and corporate actions are not in the ledger
   Picsou could replay.

## Alternatives considered

### Its own upsert, as Interactive Brokers has

- **Pros**: free of the contract's limits.
- **Cons**: a second copy of rules the contract already checks, in a module that would be several times larger.

### Stop at the first operation already stored

- **Pros**: one or two requests a day.
- **Cons**: needs a flag for an import cut halfway, and misses a row corrected or added late. Worth it only if
  a very long history proves slow.

### The CSV export the API can produce

- **Pros**: one file for the whole history.
- **Cons**: asynchronous, limited to a few requests a minute, and in a format the API reference does not describe.

## Consequences

- The connector follows the contract: an account that holds positions must be in euros.
- A change of the contract reaches this connector at compile time.
