"""The snapshot is written only when the contracts add up to Bricks' own total. Synthetic data."""

import copy
import unittest
from datetime import date
from decimal import Decimal

from portfolio_parser import PortfolioFormatError, parse_details, parse_operations, parse_snapshot

PROPERTIES = {
    "ongoing": [
        {"propertyId": "p-1", "propertyName": "Résidence A", "brickCount": 50, "brickPrice": 1000},
        {"propertyId": "p-2", "propertyName": "Immeuble B", "brickCount": 20, "brickPrice": 1000},
    ],
    "refunded": [
        {"propertyId": "p-3", "propertyName": "Maison C", "brickCount": 10, "brickPrice": 1000},
    ],
    "total": {"brickCount": 70, "value": 61_234},
}
DETAILS = {
    "p-1": {"investedCurrentValue": 45_000},
    "p-2": {"investedCurrentValue": 16_234},
}
METRICS = {"portfolioCurrentValue": 61_234, "balanceAvailable": 1_500, "giftBalance": 0}
BALANCES = {"totalBalance": 2_005, "availableWithdrawableBalance": 1_500}


def snapshot(**overrides):
    args = copy.deepcopy({"properties": PROPERTIES, "details": DETAILS, "metrics": METRICS, "balances": BALANCES})
    args.update(overrides)
    return parse_snapshot(args["properties"], args["details"], args["metrics"], args["balances"])


class ParseSnapshotTest(unittest.TestCase):
    def assert_refused(self, code, **overrides):
        with self.assertRaises(PortfolioFormatError) as caught:
            snapshot(**overrides)
        self.assertEqual(caught.exception.code, code)

    def test_cents_become_euros_and_a_refunded_contract_is_worth_zero(self):
        result = snapshot()
        self.assertEqual(result["contracts"], [
            {"propertyId": "p-1", "name": "Résidence A", "refunded": False, "valueEur": Decimal("450.00"), "details": None},
            {"propertyId": "p-2", "name": "Immeuble B", "refunded": False, "valueEur": Decimal("162.34"), "details": None},
            {"propertyId": "p-3", "name": "Maison C", "refunded": True, "valueEur": Decimal("0.00"), "details": None},
        ])
        self.assertEqual(result["contractsTotalEur"], Decimal("612.34"))
        self.assertEqual(result["walletEur"], Decimal("20.05"))
        self.assertTrue(result["snapshotComplete"])

    def test_contracts_that_miss_the_declared_total_by_a_cent_are_refused(self):
        # Both declared totals agree, so only the sum of the contract details can miss them.
        self.assert_refused(
            "PORTFOLIO_INCOMPLETE",
            metrics={**METRICS, "portfolioCurrentValue": 61_235},
            properties={**PROPERTIES, "total": {**PROPERTIES["total"], "value": 61_235}},
        )

    def test_a_list_total_that_disagrees_is_refused(self):
        self.assert_refused("PORTFOLIO_INCOMPLETE", properties={**PROPERTIES, "total": {"value": 61_000}})

    def test_an_ongoing_contract_without_its_detail_is_refused(self):
        self.assert_refused("PORTFOLIO_INCOMPLETE", details={"p-1": DETAILS["p-1"]})

    def test_the_same_contract_twice_is_refused(self):
        properties = copy.deepcopy(PROPERTIES)
        properties["refunded"][0]["propertyId"] = "p-1"
        self.assert_refused("UPSTREAM_FORMAT_CHANGED", properties=properties)

    def test_an_id_that_is_not_one_path_segment_is_refused(self):
        # `main` puts each id in a URL path: `.` and `..` would walk up it with the member's cookies.
        for property_id in ("", " ", ".", "..", " .. ", "x" * 101):
            with self.subTest(property_id=property_id):
                properties = copy.deepcopy(PROPERTIES)
                properties["ongoing"][0]["propertyId"] = property_id
                self.assert_refused("UPSTREAM_FORMAT_CHANGED", properties=properties)

    def test_a_missing_list_is_refused(self):
        self.assert_refused("UPSTREAM_FORMAT_CHANGED", properties={"ongoing": [], "total": {"value": 0}})

    def test_a_missing_list_total_is_refused_rather_than_skipped(self):
        properties = {key: value for key, value in PROPERTIES.items() if key != "total"}
        self.assert_refused("UPSTREAM_FORMAT_CHANGED", properties=properties)

    def test_a_long_name_is_capped_instead_of_failing_the_sync(self):
        properties = copy.deepcopy(PROPERTIES)
        properties["ongoing"][0]["propertyName"] = "x" * 230
        self.assertEqual(len(snapshot(properties=properties)["contracts"][0]["name"]), 200)

    def test_an_amount_that_is_not_whole_non_negative_cents_is_refused(self):
        for bad in (True, -1, 12.5, "45000", None):
            with self.subTest(value=bad):
                self.assert_refused("INVALID_DATA", details={**DETAILS, "p-1": {"investedCurrentValue": bad}})
        self.assert_refused("INVALID_DATA", balances={"totalBalance": None})

    def test_an_empty_portfolio_with_a_zero_total_is_complete(self):
        result = snapshot(
            properties={"ongoing": [], "refunded": [], "total": {"value": 0}},
            details={},
            metrics={"portfolioCurrentValue": 0},
        )
        self.assertEqual(result["contracts"], [])
        self.assertEqual(result["contractsTotalEur"], Decimal("0.00"))


ENTRY = {
    "cumulatedRevenues": 2_000, "contractOverrunMonths": 0, "financialStatus": "repayment-ongoing",
    # Bricks keeps it set once a contract pays again.
    "hasBeenInDelayOrDefaultOnce": True,
}
BOND = {
    "contractType": "obligation",
    "investedCurrentValue": 90_000,
    "investmentDate": "2030-01-15T10:00:00.000Z",
    "property": {"interestRate": 12},
    "pastRevenues": [
        {"date": "2030-03-10T08:00:00.000Z", "value": 1_000},
        {"date": "2030-02-10T08:00:00.000Z", "value": 1_000},
    ],
    "nextRevenue": {"month": "2030-05", "value": 900},
    "principalRepayments": [
        {"date": "2030-03", "isPast": True, "value": 5_000},
        {"date": "2030-04", "isPast": True, "value": 5_000},
        {"date": "2030-05", "isPast": False, "value": 10_000},
        {"date": "2032-02", "isPast": False, "value": 80_000},
    ],
}
ROYALTY = {
    "contractType": "royalty",
    "investedCurrentValue": 8_000,
    "investmentDate": "2030-01-15T10:00:00.000Z",
    "bricksOwned": 10,
    "resales": [],
    "transactions": [{"type": "primary_purchase", "value": -10_000, "brickCount": 10}],
    "pastRevenues": [{"date": "2030-02-10T08:00:00.000Z", "value": 2_000}],
}


def payment(day, paid, capital, interest):
    return {
        "date": date.fromisoformat(day), "paid": paid, "capitalEur": Decimal(capital),
        "interestEur": None if interest is None else Decimal(interest),
    }


class ParseDetailsTest(unittest.TestCase):
    def test_a_bond_gives_its_capital_its_interest_and_its_schedule(self):
        self.assertEqual(parse_details(ENTRY, BOND), {
            "kind": "BOND",
            "investedOn": date(2030, 1, 15),
            "investedEur": Decimal("1000.00"),
            "repaidEur": Decimal("100.00"),
            "ratePercent": Decimal("12"),
            "maturityOn": date(2032, 2, 29),
            "late": False,
            "payments": [
                payment("2030-02-10", True, "0.00", "10.00"),
                payment("2030-03-10", True, "50.00", "10.00"),
                payment("2030-04-30", True, "50.00", "0.00"),
                payment("2030-05-31", False, "100.00", "9.00"),
                payment("2032-02-29", False, "800.00", None),
            ],
            "worth": [],
        })

    def test_a_royalty_costs_its_purchases_whatever_its_bricks_are_worth(self):
        for value in (8_000, 12_000):
            details = parse_details(ENTRY, {**ROYALTY, "investedCurrentValue": value})
            self.assertEqual((details["kind"], details["investedEur"], details["repaidEur"]),
                             ("ROYALTY", Decimal("100.00"), Decimal("0.00")))
            self.assertEqual(details["payments"], [payment("2030-02-10", True, "0.00", "20.00")])

    def test_a_royalty_is_worth_its_bricks_at_each_months_price(self):
        chart = [{"month": "2030-04", "value": 800}, {"month": "2030-01", "value": 1_000},
                 {"month": "2030-02", "value": 1_100}, {"month": "2030-03", "value": 1_200}]
        bought = [{"type": "primary_purchase", "value": -6_000, "brickCount": 6, "date": "2030-01-15T10:00:00.000Z"},
                  {"type": "primary_purchase", "value": -4_000, "brickCount": 4, "date": "2030-02-15T10:00:00.000Z"}]

        def worth(price, transactions=bought):
            detail = {**ROYALTY, "transactions": transactions, "property": {"brickPrice": price, "brickPriceChart": chart}}
            return parse_details(ENTRY, detail)["worth"]

        self.assertEqual(worth(800), [
            {"date": date(2030, 2, 1), "valueEur": Decimal("66.00")},
            {"date": date(2030, 3, 1), "valueEur": Decimal("120.00")},
            {"date": date(2030, 4, 1), "valueEur": Decimal("80.00")},
        ])
        # A chart that does not end at today's price, or purchases without a date: no past price.
        self.assertEqual(worth(801), [])
        self.assertEqual(worth(800, ROYALTY["transactions"]), [])

    def test_a_payment_is_dated_by_its_day_in_paris(self):
        late = {**ROYALTY, "pastRevenues": [{"date": "2030-01-31T23:30:00.000Z", "value": 2_000}]}
        self.assertEqual(parse_details(ENTRY, late)["payments"][0]["date"], date(2030, 2, 1))

    def test_a_contract_past_its_term_or_in_default_is_late(self):
        for change in ({"contractOverrunMonths": 2}, {"financialStatus": "repayment-default"}):
            self.assertTrue(parse_details({**ENTRY, **change}, BOND)["late"])

    def test_figures_that_do_not_add_up_leave_the_details_out(self):
        cases = {
            "value": (ENTRY, {**BOND, "investedCurrentValue": 90_001}),
            "revenues": ({**ENTRY, "cumulatedRevenues": 2_001}, BOND),
            "no schedule": (ENTRY, {**BOND, "principalRepayments": []}),
            "month": (ENTRY, {**BOND, "nextRevenue": {"month": "2030-13", "value": 900}}),
            "contract": (ENTRY, {**BOND, "contractType": "share"}),
            "resale": (ENTRY, {**ROYALTY, "resales": [{}]}),
            "bricks": (ENTRY, {**ROYALTY, "bricksOwned": 9}),
            "missing": (ENTRY, {}),
            "not read": (ENTRY, None),
        }
        for name, (entry, detail) in cases.items():
            with self.subTest(name):
                self.assertIsNone(parse_details(entry, detail))

    def test_unreadable_details_leave_the_value(self):
        details = {**DETAILS, "p-1": {**BOND, "investedCurrentValue": 45_000}}
        self.assertEqual(snapshot(details=details)["contracts"][0]["valueEur"], Decimal("450.00"))


def operation(operation_id, kind, value, status="confirmed", **extra):
    return {"id": operation_id, "kind": kind, "value": value, "status": status,
            "createdAt": "2030-02-10T08:00:00.000Z", **extra}


class ParseOperationsTest(unittest.TestCase):
    ROWS = [
        operation("o-1", "topup_card", 10_000),
        operation("o-2", "topup_card", 5_000, "declined"),
        operation("o-3", "primary_purchase_with_refund", -8_000, "canceled", propertyName="Projet A"),
        operation("o-4", "primary_purchase_refund", 8_000, propertyName="Projet A"),
        operation("o-5", "recurring_revenue", 300, revenuesForProperties=[
            {"id": "p-1", "kind": "revenue_obligation_coupon", "value": 200, "propertyName": "Projet B"},
            {"id": "p-2", "kind": "revenue_royalty", "value": 100, "propertyName": "Projet C"},
        ]),
    ]

    def test_operations_that_add_up_to_the_wallet_are_kept_revenues_by_project(self):
        # The same row twice: an operation made during the read shifted the pages.
        operations = parse_operations([*self.ROWS, self.ROWS[0]], {"totalBalance": 10_300})
        self.assertEqual(
            [(o["id"], o["about"], o["amountEur"]) for o in operations],
            [
                ("o-1", None, Decimal("100.00")),
                ("o-3", "Projet A", Decimal("-80.00")),
                ("o-4", "Projet A", Decimal("80.00")),
                ("o-5:p-1:revenue_obligation_coupon", "Projet B", Decimal("2.00")),
                ("o-5:p-2:revenue_royalty", "Projet C", Decimal("1.00")),
            ],
        )

    def test_operations_that_miss_the_wallet_or_are_pending_are_left_out(self):
        self.assertIsNone(parse_operations(self.ROWS, {"totalBalance": 10_301}))
        pending = [*self.ROWS, operation("o-6", "withdrawal", 0, "pending")]
        self.assertIsNone(parse_operations(pending, {"totalBalance": 10_300}))


if __name__ == "__main__":
    unittest.main()
