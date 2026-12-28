"""Bricks.co portfolio payloads to the snapshot the backend writes.

Pure functions, no browser: `main` fetches, this file checks and converts. Bricks
sends every amount as integer cents. Verified against a live account (2026-12-02):
`home-metrics.portfolioCurrentValue` equals the properties list's `total.value` and
the sum of `investedCurrentValue` over the ongoing contracts, to the cent, and a
refunded contract is worth 0. The wallet is separate from that total.

What a contract pays and the wallet's operations are read apart: one that does not add
up is left out (`None`) and never stops the balances. Checked on a live account
(2026-12-28): a bond's principal repayments still to come add up to what it is worth,
the revenues paid add up to the list's `cumulatedRevenues` (before tax), `interestRate`
is a yearly percentage, and the operations not declined add up to the wallet.
"""

import calendar
from collections.abc import Callable
from datetime import date, datetime
from decimal import Decimal
from typing import Any
from zoneinfo import ZoneInfo

PARIS = ZoneInfo("Europe/Paris")
NAME_MAX_LENGTH = 200
PROPERTY_ID_MAX_LENGTH = 100


class PortfolioFormatError(Exception):
    """A payload this parser cannot trust; `code` is the sidecar error detail."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _cents(value: Any) -> int:
    # bool is an int in Python, and a JSON `true` is no amount.
    if not isinstance(value, int) or isinstance(value, bool) or value < 0:
        raise PortfolioFormatError("INVALID_DATA")
    return value


def _eur(cents: int) -> Decimal:
    return Decimal(cents).scaleb(-2)


def _text(value: Any) -> str:
    if not isinstance(value, str) or not value.strip():
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    return value.strip()


def _name(value: Any) -> str:
    # One long project name must not fail every contract's sync: the payload caps it.
    return _text(value)[:NAME_MAX_LENGTH]


def _property_id(value: Any) -> str:
    """An id `main` puts in a URL path: a bare `.` or `..` survives encoding as a dot segment."""
    property_id = _text(value)
    if property_id in (".", "..") or len(property_id) > PROPERTY_ID_MAX_LENGTH:
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    return property_id


def contracts(properties: Any) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """The ongoing and refunded entries of `/investor/portfolio/properties`, each id once."""
    if not isinstance(properties, dict):
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    ongoing, refunded = properties.get("ongoing"), properties.get("refunded")
    if not isinstance(ongoing, list) or not isinstance(refunded, list):
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    seen: set[str] = set()
    for entry in ongoing + refunded:
        if not isinstance(entry, dict):
            raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
        property_id = _property_id(entry.get("propertyId"))
        if property_id in seen:
            # One account per contract: the same id twice would write it from two reads.
            raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
        seen.add(property_id)
    return ongoing, refunded


def _list(value: Any) -> list[dict[str, Any]]:
    if not isinstance(value, list) or not all(isinstance(item, dict) for item in value):
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    return value


def _day(value: Any) -> date:
    """The day in Paris, as the site shows it, of a timestamp Bricks gives in UTC."""
    moment = datetime.fromisoformat(_text(value))
    return (moment.astimezone(PARIS) if moment.tzinfo else moment).date()


def _month_end(value: Any) -> date:
    """Bricks gives a due date as `YYYY-MM`: its last day, so it is not past before the month is."""
    year, month = (int(part) for part in _text(value).split("-"))
    return date(year, month, calendar.monthrange(year, month)[1])


def _payment(day: date, paid: bool, capital: int, interest: int | None) -> dict[str, Any]:
    return {
        "date": day,
        "paid": paid,
        "capitalEur": _eur(capital),
        "interestEur": None if interest is None else _eur(interest),
    }


def _bond(detail: dict[str, Any], revenues: list[tuple[date, int]]) -> dict[str, Any]:
    """A bond or a loan: its principal's schedule, the interest paid and the next one due."""
    repaid: dict[date, int] = {}
    owed: dict[date, int] = {}
    for line in _list(detail["principalRepayments"]):
        if not isinstance(line["isPast"], bool):
            raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
        months = repaid if line["isPast"] else owed
        month = _month_end(line["date"])
        months[month] = months.get(month, 0) + _cents(line["value"])
    invested, returned = sum(repaid.values()) + sum(owed.values()), sum(repaid.values())
    if not invested or invested - returned != _cents(detail["investedCurrentValue"]):
        raise PortfolioFormatError("PORTFOLIO_INCOMPLETE")
    maturity = max([*repaid, *owed])

    payments = []
    for day, interest in revenues:
        # The principal of a month comes with its interest, once.
        payments.append(_payment(day, True, repaid.pop(_month_end(day.isoformat()[:7]), 0), interest))
    payments += [_payment(month, True, capital, 0) for month, capital in repaid.items()]
    coming = detail.get("nextRevenue")
    if coming is not None:
        month = _month_end(coming["month"])
        payments.append(_payment(month, False, owed.pop(month, 0), _cents(coming["value"])))
    # Bricks gives the interest of the next month only: that of a later one is unknown, not 0.
    payments += [_payment(month, False, capital, None) for month, capital in owed.items()]
    rate = detail["property"].get("interestRate")
    known = isinstance(rate, (int, float)) and not isinstance(rate, bool) and 0 < rate < 100
    return {
        "kind": "BOND",
        "investedEur": _eur(invested),
        "repaidEur": _eur(returned),
        "ratePercent": Decimal(str(rate)) if known else None,
        "maturityOn": maturity,
        "payments": payments,
        "worth": [],
    }


def _worth(detail: dict[str, Any]) -> list[dict[str, Any]]:
    """What the bricks held were worth from each month Bricks gives a price for, by month."""
    prices = {
        date.fromisoformat(f"{_text(point['month'])}-01"): _cents(point["value"])
        for point in _list(detail["property"]["brickPriceChart"])
    }
    # The chart must end at the price Bricks values the contract at: its unit is then the same.
    if not prices or prices[max(prices)] != _cents(detail["property"]["brickPrice"]):
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    bought = [(_day(line["date"]), _cents(line["brickCount"])) for line in detail["transactions"]]
    worth = [
        (month, price * sum(bricks for day, bricks in bought if day <= month))
        for month, price in sorted(prices.items())
    ]
    return [{"date": month, "valueEur": _eur(value)} for month, value in worth if value]


def _royalty(detail: dict[str, Any], revenues: list[tuple[date, int]]) -> dict[str, Any]:
    """A share of a project's revenue: no rate and no schedule, and a brick price that moves."""
    invested = bricks = 0
    for line in _list(detail["transactions"]):
        # Only purchases were ever seen: what a resale does to the cost is not known.
        if line["type"] != "primary_purchase":
            raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
        invested += _cents(-line["value"])
        bricks += _cents(line["brickCount"])
    if _list(detail["resales"]) or not invested or bricks != _cents(detail["bricksOwned"]):
        raise PortfolioFormatError("PORTFOLIO_INCOMPLETE")
    return {
        "kind": "ROYALTY",
        "investedEur": _eur(invested),
        "repaidEur": _eur(0),
        "ratePercent": None,
        "maturityOn": None,
        "payments": [_payment(day, True, 0, interest) for day, interest in revenues],
        # Without it, the past days show what the bricks cost.
        "worth": _read(lambda: _worth(detail)) or [],
    }


def _read(parse: Callable[[], Any]) -> Any:
    """`None` for a body that is not what `parse` expects: only this part is left out."""
    try:
        return parse()
    except (PortfolioFormatError, KeyError, TypeError, ValueError, AttributeError):
        return None


def parse_details(entry: dict[str, Any], detail: Any) -> dict[str, Any] | None:
    """What one contract cost, pays and still owes, or None when its figures do not add up."""

    def parse() -> dict[str, Any]:
        revenues = [(_day(line["date"]), _cents(line["value"])) for line in _list(detail["pastRevenues"])]
        if sum(value for _, value in revenues) != _cents(entry["cumulatedRevenues"]):
            raise PortfolioFormatError("PORTFOLIO_INCOMPLETE")
        kinds = {"obligation": _bond, "royalty": _royalty}
        parsed = kinds[detail["contractType"]](detail, revenues)
        parsed["payments"].sort(key=lambda payment: (not payment["paid"], payment["date"]))
        overrun = entry.get("contractOverrunMonths")
        return {
            **parsed,
            "investedOn": _day(detail["investmentDate"]),
            # Neither was seen live. `hasBeenInDelayOrDefaultOnce` stays set on a contract that
            # pays again: it says nothing of today.
            "late": entry.get("financialStatus") == "repayment-default"
            or (isinstance(overrun, int) and overrun > 0),
        }

    return _read(parse)


def parse_operations(rows: list[Any], balances: Any) -> list[dict[str, Any]] | None:
    """The wallet's operations, or None unless they add up to its balance."""

    def parse() -> list[dict[str, Any]]:
        operations = []
        seen: set[str] = set()
        for row in _list(rows):
            status, value, operation_id = _text(row["status"]), row["value"], _text(row["id"])
            # A new operation can shift the pages while they are read: the same row comes twice.
            if status == "declined" or operation_id in seen:
                continue
            # A cancelled purchase counts: its refund is an operation of its own.
            if status not in ("confirmed", "canceled") or not isinstance(value, int) or isinstance(value, bool):
                raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
            seen.add(operation_id)
            operation = {
                "date": _day(row["createdAt"]),
                "kind": _text(row["kind"]),
            }
            name = row.get("propertyName")
            shares = [
                {
                    **operation,
                    "id": f"{operation_id}:{_text(share['id'])}:{_text(share['kind'])}",
                    "about": _name(share["propertyName"]),
                    "amountEur": _eur(_cents(share["value"])),
                }
                for share in _list(row.get("revenuesForProperties") or [])
            ]
            if shares and sum(share["amountEur"] for share in shares) == _eur(value):
                operations += shares
            else:
                about = _name(name) if name else None
                operations.append({**operation, "id": operation_id, "about": about, "amountEur": _eur(value)})
        if sum(operation["amountEur"] for operation in operations) != _eur(_cents(balances["totalBalance"])):
            raise PortfolioFormatError("PORTFOLIO_INCOMPLETE")
        if len({operation["id"] for operation in operations}) != len(operations):
            raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
        return operations

    return _read(parse)


def parse_snapshot(
    properties: Any,
    details: dict[str, Any],
    metrics: Any,
    balances: Any,
) -> dict[str, Any]:
    """One snapshot, or PORTFOLIO_INCOMPLETE when the contracts miss Bricks' own total.

    `details` maps each ongoing contract's `propertyId` to its
    `/investor/portfolio/properties/{id}` body; a refunded one's is optional.
    """
    ongoing, refunded = contracts(properties)
    if not isinstance(metrics, dict) or not isinstance(balances, dict):
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    declared = _cents(metrics.get("portfolioCurrentValue"))
    total = properties.get("total")
    if not isinstance(total, dict):
        raise PortfolioFormatError("UPSTREAM_FORMAT_CHANGED")
    listed = _cents(total.get("value"))

    lines = []
    computed = 0
    for entry in ongoing:
        property_id = entry["propertyId"].strip()
        detail = details.get(property_id)
        if not isinstance(detail, dict):
            raise PortfolioFormatError("PORTFOLIO_INCOMPLETE")
        value = _cents(detail.get("investedCurrentValue"))
        computed += value
        lines.append({
            "propertyId": property_id,
            "name": _name(entry.get("propertyName")),
            "refunded": False,
            "valueEur": _eur(value),
            "details": parse_details(entry, detail),
        })
    for entry in refunded:
        lines.append({
            "propertyId": entry["propertyId"].strip(),
            "name": _name(entry.get("propertyName")),
            "refunded": True,
            "valueEur": Decimal("0.00"),
            "details": parse_details(entry, details.get(entry["propertyId"].strip())),
        })

    if computed != declared or listed != declared:
        raise PortfolioFormatError("PORTFOLIO_INCOMPLETE")
    return {
        "currency": "EUR",
        "contracts": lines,
        "contractsTotalEur": _eur(declared),
        "walletEur": _eur(_cents(balances.get("totalBalance"))),
        "snapshotComplete": True,
    }
