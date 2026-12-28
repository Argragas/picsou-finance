//! The Bricks.co connector over HTTP, the sidecar stubbed. Synthetic data only.

use picsou::ledger::sidecar::SidecarBank;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::support::{
    admin, answer, app_with_sidecar, check_kept_by_hand, count, d, fail, session_of, settle,
    sync_stored,
};

const URL: &str = "BRICKS_AUTH_URL";
const BANK: SidecarBank = SidecarBank::Bricks;
const BASE: &str = "/api/bricks";

fn contract(id: &str, refunded: bool, value: &str) -> Value {
    json!({ "propertyId": id, "name": format!("Projet {id}"), "refunded": refunded, "valueEur": value })
}

fn portfolio(contracts: Vec<Value>, total: &str, wallet: &str, state: &str) -> Value {
    json!({
        "currency": "EUR", "contracts": contracts, "contractsTotalEur": total, "walletEur": wallet,
        "snapshotComplete": true, "sessionState": state
    })
}

async fn balances(app: &picsou::testing::TestApp) -> Vec<(String, String, Decimal)> {
    picsou::db::query_as(
        "SELECT external_account_id, type::text, current_balance FROM account ORDER BY external_account_id",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn contracts_and_the_wallet_are_written_and_the_session_refreshed() {
    let sidecar = MockServer::start().await;
    answer(
        &sidecar,
        "/portfolio",
        portfolio(
            vec![
                contract("p-1", false, "450.00"),
                contract("p-2", true, "0.00"),
            ],
            "450.00",
            "20.05",
            "refreshed-state",
        ),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    let status = sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");
    assert_eq!(
        balances(&app).await,
        vec![
            (
                "bricks_property_p-1".into(),
                "CROWDFUNDING".into(),
                d("450.00")
            ),
            ("bricks_wallet".into(), "CHECKING".into(), d("20.05")),
        ],
        "a contract refunded before the first sync adds no empty account"
    );
    let (name, provider): (String, String) = picsou::db::query_as(
        "SELECT name, provider FROM account WHERE external_account_id = 'bricks_property_p-1'",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!((name.as_str(), provider.as_str()), ("Projet p-1", "Bricks"));
    assert_eq!(
        count(&app, "SELECT count(*) FROM balance_snapshot").await,
        2
    );
    let session = session_of(&app, BANK, member_id).await.unwrap();
    assert_eq!(
        app.state.crypto.decrypt(&session.session_state).unwrap(),
        "refreshed-state"
    );
}

#[tokio::test]
async fn a_contract_refunded_after_a_sync_drops_to_zero() {
    let sidecar = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/portfolio"))
        .respond_with(ResponseTemplate::new(200).set_body_json(portfolio(
            vec![contract("p-1", false, "100.00")],
            "100.00",
            "0",
            "s1",
        )))
        .up_to_n_times(1)
        .mount(&sidecar)
        .await;
    answer(
        &sidecar,
        "/portfolio",
        portfolio(vec![contract("p-1", true, "0.00")], "0.00", "100.00", "s2"),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(client.post("/api/bricks/sync").send().await.status, 202);
    settle(&app).await;

    assert_eq!(
        balances(&app).await,
        vec![
            (
                "bricks_property_p-1".into(),
                "CROWDFUNDING".into(),
                d("0.00")
            ),
            ("bricks_wallet".into(), "CHECKING".into(), d("100.00")),
        ]
    );
}

#[tokio::test]
async fn a_contract_bricks_no_longer_lists_drops_to_zero() {
    let sidecar = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/portfolio"))
        .respond_with(ResponseTemplate::new(200).set_body_json(portfolio(
            vec![
                contract("p-1", false, "100.00"),
                contract("p-2", false, "50.00"),
            ],
            "150.00",
            "0",
            "s1",
        )))
        .up_to_n_times(1)
        .mount(&sidecar)
        .await;
    answer(
        &sidecar,
        "/portfolio",
        portfolio(vec![contract("p-1", false, "100.00")], "100.00", "0", "s2"),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(client.post("/api/bricks/sync").send().await.status, 202);
    settle(&app).await;

    assert_eq!(
        balances(&app).await,
        vec![
            (
                "bricks_property_p-1".into(),
                "CROWDFUNDING".into(),
                d("100.00")
            ),
            ("bricks_property_p-2".into(), "CROWDFUNDING".into(), d("0")),
            ("bricks_wallet".into(), "CHECKING".into(), d("0")),
        ]
    );
}

#[tokio::test]
async fn a_relabelled_contract_bricks_no_longer_lists_drops_to_zero() {
    let sidecar = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/portfolio"))
        .respond_with(ResponseTemplate::new(200).set_body_json(portfolio(
            vec![contract("p-1", false, "100.00")],
            "100.00",
            "0",
            "s1",
        )))
        .up_to_n_times(1)
        .mount(&sidecar)
        .await;
    answer(&sidecar, "/portfolio", portfolio(vec![], "0.00", "0", "s2")).await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    sync_stored(&app, &client, BANK, member_id, BASE).await;
    let id: i64 = picsou::db::query_scalar(
        "SELECT id FROM account WHERE external_account_id = 'bricks_property_p-1'",
    )
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    let renamed = client
        .put(&format!("/api/accounts/{id}"))
        .json(&json!({
            "name": "Projet p-1", "type": "CROWDFUNDING", "provider": "Custom",
            "currency": "EUR", "isManual": false
        }))
        .send()
        .await;
    assert_eq!(renamed.status, 200);
    assert_eq!(renamed.json()["provider"], "Custom");

    assert_eq!(client.post("/api/bricks/sync").send().await.status, 202);
    settle(&app).await;

    assert_eq!(
        balances(&app).await,
        vec![
            ("bricks_property_p-1".into(), "CROWDFUNDING".into(), d("0")),
            ("bricks_wallet".into(), "CHECKING".into(), d("0")),
        ]
    );
}

#[tokio::test]
async fn closing_missing_contracts_spares_manual_accounts_and_other_members() {
    let sidecar = MockServer::start().await;
    answer(&sidecar, "/portfolio", portfolio(vec![], "0.00", "0", "s1")).await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    let other_id = app.create_managed_member("Other").await;
    for (member, external_id, manual) in [
        (member_id, "bricks_property_converted", true),
        (other_id, "bricks_property_other", false),
    ] {
        picsou::db::query(
            "INSERT INTO account (member_id, name, type, provider, currency, current_balance, \
             is_manual, color, external_account_id) \
             VALUES ($1, 'Projet', 'CROWDFUNDING', 'Bricks', 'EUR', 70, $2, '#000000', $3)",
        )
        .bind(member)
        .bind(manual)
        .bind(external_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    }

    sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(
        balances(&app).await,
        vec![
            (
                "bricks_property_converted".into(),
                "CROWDFUNDING".into(),
                d("70")
            ),
            (
                "bricks_property_other".into(),
                "CROWDFUNDING".into(),
                d("70")
            ),
            ("bricks_wallet".into(), "CHECKING".into(), d("0")),
        ]
    );
}

#[tokio::test]
async fn contracts_that_miss_the_total_write_nothing() {
    let sidecar = MockServer::start().await;
    answer(
        &sidecar,
        "/portfolio",
        portfolio(vec![contract("p-1", false, "450.00")], "450.01", "0", "s"),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    let status = sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(status["lastSyncError"], "PORTFOLIO_INCOMPLETE");
    assert_eq!(status["isActive"], true);
    assert_eq!(count(&app, "SELECT count(*) FROM account").await, 0);
}

#[tokio::test]
async fn an_expired_session_waits_for_the_member_to_reconnect() {
    let sidecar = MockServer::start().await;
    fail(
        &sidecar,
        "/portfolio",
        401,
        json!({ "detail": "SESSION_EXPIRED" }),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    let status = sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(status["lastSyncError"], "SESSION_EXPIRED");
    assert_eq!(status["isActive"], false);
}

#[tokio::test]
async fn the_login_sends_the_email_then_the_code_and_maps_a_wrong_code() {
    let sidecar = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/initiate"))
        .and(body_json(
            json!({ "email": "member@example.test", "password": "secret" }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "processId": "p-1", "mfaRequired": true, "mfaType": "OTP", "sessionState": null
        })))
        .expect(1)
        .mount(&sidecar)
        .await;
    Mock::given(method("POST"))
        .and(path("/complete"))
        .and(body_json(json!({ "processId": "p-1", "code": "000000" })))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({ "detail": "INVALID_OTP" })))
        .mount(&sidecar)
        .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    let initiated = client
        .post("/api/bricks/auth/initiate")
        .json(&json!({ "email": "member@example.test", "password": "secret" }))
        .send()
        .await;
    let wrong = client
        .post("/api/bricks/auth/complete")
        .json(&json!({ "processId": "p-1", "code": "000000" }))
        .send()
        .await;
    let malformed = client
        .post("/api/bricks/auth/complete")
        .json(&json!({ "processId": "p-1", "code": "12a" }))
        .send()
        .await;

    assert_eq!(initiated.status, 200, "{}", initiated.text());
    assert_eq!(initiated.json()["mfaType"], "OTP");
    assert_eq!(wrong.json()["code"], "INVALID_OTP");
    assert_eq!(malformed.status, 422);
    assert!(session_of(&app, BANK, member_id).await.is_none());
}

#[tokio::test]
async fn codes_have_their_own_rate_limit_apart_from_sign_ins() {
    let sidecar = MockServer::start().await;
    fail(
        &sidecar,
        "/initiate",
        401,
        json!({ "detail": "INVALID_CREDENTIALS" }),
    )
    .await;
    fail(
        &sidecar,
        "/complete",
        400,
        json!({ "detail": "INVALID_OTP" }),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, _) = admin(&app).await;
    let sign_in = json!({ "email": "member@example.test", "password": "secret" });
    for _ in 0..5 {
        client
            .post("/api/bricks/auth/initiate")
            .json(&sign_in)
            .send()
            .await;
    }
    let code = json!({ "processId": "p-1", "code": "000000" });

    let limited = client
        .post("/api/bricks/auth/initiate")
        .json(&sign_in)
        .send()
        .await;
    let wrong = client
        .post("/api/bricks/auth/complete")
        .json(&code)
        .send()
        .await;

    assert_eq!(limited.status, 429);
    assert_eq!(
        wrong.json()["code"],
        "INVALID_OTP",
        "a code is still checked after five sign-ins"
    );
}

#[tokio::test]
async fn an_account_the_member_keeps_by_hand_is_left_alone_while_still_listed() {
    let sidecar = MockServer::start().await;
    answer(
        &sidecar,
        "/portfolio",
        portfolio(
            vec![contract("p-1", false, "450.00")],
            "450.00",
            "20.05",
            "refreshed-state",
        ),
    )
    .await;
    check_kept_by_hand(BANK, URL, BASE, &sidecar, "bricks_property_p-1").await;
}

/// A bond of 1000 paying 12 % a year, 100 of it paid back, then a royalty bought 200.
fn bond_details(invested: &str) -> Value {
    json!({
        "kind": "BOND", "investedOn": "2020-01-15", "investedEur": invested, "repaidEur": "100.00",
        "ratePercent": "12", "maturityOn": "2099-02-28", "late": false,
        "payments": [
            { "date": "2020-02-10", "paid": true, "capitalEur": "0", "interestEur": "10.00" },
            { "date": "2020-03-10", "paid": true, "capitalEur": "100.00", "interestEur": "10.00" },
            { "date": "2099-01-31", "paid": false, "capitalEur": "0", "interestEur": "9.00" },
            { "date": "2099-02-28", "paid": false, "capitalEur": "900.00", "interestEur": null }
        ]
    })
}

fn royalty_details(payments: Value) -> Value {
    json!({
        "kind": "ROYALTY", "investedOn": "2020-01-15", "investedEur": "200.00", "repaidEur": "0",
        "ratePercent": null, "maturityOn": null, "late": false, "payments": payments
    })
}

fn detailed(id: &str, refunded: bool, value: &str, details: Value) -> Value {
    let mut contract = contract(id, refunded, value);
    contract["details"] = details;
    contract
}

/// Answers each portfolio in turn, the last one for good.
async fn answer_in_turn(sidecar: &MockServer, portfolios: Vec<Value>) {
    let last = portfolios.len() - 1;
    for (i, body) in portfolios.into_iter().enumerate() {
        let mock = Mock::given(method("POST"))
            .and(path("/portfolio"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body));
        if i < last {
            mock.up_to_n_times(1).mount(sidecar).await;
        } else {
            mock.mount(sidecar).await;
        }
    }
}

async fn loans(
    app: &picsou::testing::TestApp,
    client: &picsou::testing::Client,
    id: &str,
) -> Vec<Value> {
    let account = account_id(app, id).await;
    let response = client
        .get(&format!("/api/accounts/{account}/loans"))
        .send()
        .await;
    assert_eq!(response.status, 200, "{}", response.text());
    response.json().as_array().unwrap().clone()
}

async fn account_id(app: &picsou::testing::TestApp, external_id: &str) -> i64 {
    picsou::db::query_scalar("SELECT id FROM account WHERE external_account_id = $1")
        .bind(external_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

async fn invested(app: &picsou::testing::TestApp, external_id: &str) -> Decimal {
    picsou::db::query_scalar(
        "SELECT s.invested_amount FROM balance_snapshot s JOIN account a ON a.id = s.account_id \
         WHERE a.external_account_id = $1",
    )
    .bind(external_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap()
}

async fn sync_again(app: &picsou::testing::TestApp, client: &picsou::testing::Client) {
    // A loan is stale when its last read is older than the account's.
    app.clock.advance(std::time::Duration::from_secs(60));
    assert_eq!(client.post("/api/bricks/sync").send().await.status, 202);
    settle(app).await;
}

#[tokio::test]
async fn a_bond_shows_its_rate_its_interest_and_its_schedule() {
    let sidecar = MockServer::start().await;
    let bond = detailed("p-1", false, "900.00", bond_details("1000.00"));
    answer(
        &sidecar,
        "/portfolio",
        portfolio(vec![bond], "900.00", "0", "s"),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    sync_stored(&app, &client, BANK, member_id, BASE).await;

    let loan = loans(&app, &client, "bricks_property_p-1").await.remove(0);

    assert_eq!(loan["provider"], "BRICKS");
    assert_eq!(loan["product"], "OPERATION");
    assert_eq!(loan["state"], "ONGOING");
    for (field, expected) in [
        ("ratePercent", 12.0),
        ("investedEur", 1000.0),
        ("capitalRepaidEur", 100.0),
        ("remainingEur", 900.0),
        ("interestEur", 20.0),
        ("gainPercent", 2.0),
    ] {
        assert_eq!(loan[field].as_f64(), Some(expected), "{field}: {loan}");
    }
    assert_eq!(loan["nextDueOn"], "2099-01-31");
    assert!(loan.get("ticker").is_none() && loan.get("netInterestEur").is_none());
    let account = account_id(&app, "bricks_property_p-1").await;
    let detail = client
        .get(&format!("/api/accounts/{account}/loans/{}", loan["id"]))
        .send()
        .await
        .json();
    let last = &detail["instalments"][3];
    assert_eq!(last["capitalEur"].as_f64(), Some(900.0));
    assert!(
        last.get("interestEur").is_none() && last.get("amountEur").is_none(),
        "interest Bricks does not give is unknown, not 0: {last}"
    );
    // Capital paid back is no loss.
    assert_eq!(invested(&app, "bricks_property_p-1").await, d("900"));
}

#[tokio::test]
async fn a_royalty_costs_what_it_was_bought_for_whatever_it_is_worth() {
    let sidecar = MockServer::start().await;
    let paid =
        json!([{ "date": "2020-02-10", "paid": true, "capitalEur": "0", "interestEur": "3.00" }]);
    answer_in_turn(
        &sidecar,
        vec![
            portfolio(
                vec![detailed("p-1", false, "150.00", royalty_details(json!([])))],
                "150.00",
                "0",
                "s1",
            ),
            // Nothing paid yet, read again: up to date, not stale.
            portfolio(
                vec![detailed("p-1", false, "150.00", royalty_details(json!([])))],
                "150.00",
                "0",
                "s1b",
            ),
            portfolio(
                vec![detailed("p-1", false, "250.00", royalty_details(paid))],
                "250.00",
                "0",
                "s2",
            ),
            // Its details not read: the purchase price is still known.
            portfolio(
                vec![detailed("p-1", false, "260.00", Value::Null)],
                "260.00",
                "0",
                "s3",
            ),
        ],
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    sync_stored(&app, &client, BANK, member_id, BASE).await;
    let unpaid = loans(&app, &client, "bricks_property_p-1").await.remove(0);
    assert_eq!(unpaid["product"], "ROYALTY");
    assert_eq!(unpaid["remainingEur"].as_f64(), Some(0.0));
    assert_eq!(invested(&app, "bricks_property_p-1").await, d("200"));

    for (interest, stale) in [(0.0, false), (3.0, false), (3.0, true)] {
        sync_again(&app, &client).await;
        let loan = loans(&app, &client, "bricks_property_p-1").await.remove(0);
        assert_eq!(loan["interestEur"].as_f64(), Some(interest));
        assert_eq!(loan["stale"], stale);
        assert_eq!(loan["state"], "ONGOING");
        assert_eq!(invested(&app, "bricks_property_p-1").await, d("200"));
    }
    assert_eq!(balances(&app).await[0].2, d("260"));
}

#[tokio::test]
async fn details_that_do_not_fit_the_contract_leave_its_value_alone() {
    let sidecar = MockServer::start().await;
    answer(
        &sidecar,
        "/portfolio",
        portfolio(
            vec![
                detailed("p-1", false, "900.00", bond_details("1000.01")),
                detailed("p-2", false, "50.00", json!({ "kind": "SHARE" })),
            ],
            "950.00",
            "0",
            "s",
        ),
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    let status = sync_stored(&app, &client, BANK, member_id, BASE).await;

    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");
    assert_eq!(balances(&app).await[0].2, d("900"));
    for id in ["bricks_property_p-1", "bricks_property_p-2"] {
        assert!(loans(&app, &client, id).await.is_empty());
    }
}

#[tokio::test]
async fn a_contract_that_ends_keeps_its_interest_and_owes_nothing_more() {
    // Refunded with its details, refunded without them, and no longer listed.
    let mut refunded = bond_details("1000.00");
    refunded["repaidEur"] = json!("1000.00");
    refunded["payments"].as_array_mut().unwrap().truncate(2);
    let endings = [
        (vec![detailed("p-1", true, "0", refunded)], Some(20.0)),
        (vec![detailed("p-1", true, "0", Value::Null)], None),
        (vec![], None),
    ];
    for (contracts, realized) in endings {
        let sidecar = MockServer::start().await;
        let bond = detailed("p-1", false, "900.00", bond_details("1000.00"));
        answer_in_turn(
            &sidecar,
            vec![
                portfolio(vec![bond], "900.00", "0", "s1"),
                portfolio(contracts, "0", "0", "s2"),
            ],
        )
        .await;
        let app = app_with_sidecar(URL, &sidecar).await;
        let (client, member_id) = admin(&app).await;
        sync_stored(&app, &client, BANK, member_id, BASE).await;

        sync_again(&app, &client).await;

        let loan = loans(&app, &client, "bricks_property_p-1").await.remove(0);
        assert_eq!(loan["state"], "FINISHED", "{loan}");
        assert_eq!(loan["interestEur"].as_f64(), Some(20.0));
        assert_eq!(loan["stale"], false);
        assert!(loan.get("nextDueOn").is_none());
        assert_eq!(
            loan.get("realizedEur").and_then(Value::as_f64),
            realized,
            "what an unread ending gave back is unknown, not a loss"
        );
    }
}

fn operation(id: &str, kind: &str, about: Option<&str>, amount: &str) -> Value {
    json!({ "id": id, "date": "2020-02-10", "kind": kind, "about": about, "amountEur": amount })
}

#[tokio::test]
async fn the_wallets_operations_are_imported_once_when_they_add_up_to_it() {
    let sidecar = MockServer::start().await;
    let mut first = portfolio(vec![], "0", "63.00", "s1");
    first["operations"] = json!([
        operation("o-1", "topup_card", None, "100.00"),
        operation(
            "o-2",
            "primary_purchase_with_refund",
            Some("Projet A"),
            "-50.00"
        ),
        operation("o-3:p-1", "recurring_revenue", Some("Projet A"), "20.00"),
        operation("o-4", "withholding_tax", None, "-7.00"),
    ]);
    let mut second = first.clone();
    second["walletEur"] = json!("64.00");
    second["operations"]
        .as_array_mut()
        .unwrap()
        .push(operation("o-5", "a_new_kind", None, "1.00"));
    // It does not add up: nothing of it is imported, the balance is.
    let mut third = second.clone();
    third["walletEur"] = json!("70.00");
    third["operations"]
        .as_array_mut()
        .unwrap()
        .push(operation("o-6", "topup_card", None, "5.00"));
    answer_in_turn(&sidecar, vec![first, second, third]).await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    sync_stored(&app, &client, BANK, member_id, BASE).await;
    sync_again(&app, &client).await;
    sync_again(&app, &client).await;

    let rows: Vec<(String, Decimal, Option<String>)> = picsou::db::query_as(
        "SELECT t.description, t.amount, c.slug FROM transaction t \
         LEFT JOIN category c ON c.id = t.category_id ORDER BY t.external_id",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap();

    let labels: Vec<(&str, Decimal)> = rows.iter().map(|r| (r.0.as_str(), r.1)).collect();
    assert_eq!(
        labels,
        [
            ("Dépôt par carte", d("100")),
            ("Achat de briques : Projet A", d("-50")),
            ("Intérêts : Projet A", d("20")),
            ("Prélèvements fiscaux et sociaux", d("-7")),
            ("a new kind", d("1")),
        ]
    );
    assert_eq!(rows[2].2.as_deref(), Some("revenus-capital"));
    assert_eq!(balances(&app).await[0].2, d("70"));
}

#[tokio::test]
async fn the_curves_start_at_the_first_operation_and_not_at_the_connection() {
    let named = |id: &str, name: &str, value: &str, details: Value| {
        let mut contract = detailed(id, false, value, details);
        contract["name"] = json!(name);
        contract
    };
    let on = |day: &str, id: &str, kind: &str, about: Option<&str>, amount: &str| {
        let mut row = operation(id, kind, about, amount);
        row["date"] = json!(day);
        row
    };
    let mut royalty = royalty_details(json!([]));
    royalty["worth"] = json!([{ "date": "2020-03-01", "valueEur": "180.00" }]);
    let mut body = portfolio(
        vec![
            named("p-1", "Projet A", "900.00", bond_details("1000.00")),
            named("p-2", "Projet B", "150.00", royalty),
            // Its purchase is not among the operations.
            named("p-3", "Projet C", "900.00", bond_details("1000.00")),
        ],
        "1950.00",
        "410.00",
        "s",
    );
    let buy = "primary_purchase_with_refund";
    body["operations"] = json!([
        on("2020-01-10", "o-1", "topup_card", None, "1500.00"),
        on("2020-01-15", "o-2", buy, Some("Projet A"), "-1000.00"),
        on("2020-01-20", "o-3", buy, Some("Projet B"), "-200.00"),
        on(
            "2020-03-10",
            "o-4",
            "recurring_revenue",
            Some("Projet A"),
            "10.00"
        ),
        on(
            "2020-03-10",
            "o-5",
            "obligation_principal_repayment_partial",
            Some("Projet A"),
            "100.00"
        ),
    ]);
    let sidecar = MockServer::start().await;
    answer(&sidecar, "/portfolio", body).await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    sync_stored(&app, &client, BANK, member_id, BASE).await;
    let first = points(&app).await;
    sync_again(&app, &client).await;

    assert_eq!(points(&app).await, first, "a second sync moves no past day");
    let at = |id: &str, day: &str| {
        first
            .iter()
            .find(|p| p.0 == id && p.1.to_string() == day)
            .map(|p| (p.2, p.3))
    };
    let (bond, share) = ("bricks_property_p-1", "bricks_property_p-2");
    for (id, day, expected) in [
        (bond, "2020-01-14", None),
        (bond, "2020-01-15", Some(("1000", "1000"))),
        (bond, "2020-03-09", Some(("1000", "1000"))),
        (bond, "2020-03-10", Some(("900", "900"))),
        // The purchase price until a brick price is known, then its cost beside it.
        (share, "2020-02-29", Some(("200", "200"))),
        (share, "2020-03-01", Some(("180", "200"))),
        ("bricks_wallet", "2020-01-10", Some(("1500", "1500"))),
        ("bricks_wallet", "2020-01-20", Some(("300", "300"))),
        ("bricks_wallet", "2020-03-10", Some(("410", "410"))),
    ] {
        let expected = expected.map(|(value, cost)| (d(value), d(cost)));
        assert_eq!(at(id, day), expected, "{id} {day}");
    }
    let unexplained = first.iter().filter(|p| p.0 == "bricks_property_p-3");
    assert_eq!(unexplained.count(), 1, "today's point only");
}

#[tokio::test]
async fn a_brick_price_bricks_no_longer_gives_stays_in_the_curve() {
    let read = |details: Value, state: &str| {
        let mut body = portfolio(
            vec![detailed("p-1", false, "150.00", details)],
            "150.00",
            "0",
            state,
        );
        let mut bought = operation("o-1", "primary_purchase", Some("Projet p-1"), "-200.00");
        bought["date"] = json!("2020-01-20");
        body["operations"] = json!([operation("o-2", "topup_card", None, "200.00"), bought]);
        body
    };
    let priced = |months: Value| {
        let mut details = royalty_details(json!([]));
        details["worth"] = months;
        details
    };
    let february = json!({ "date": "2020-02-01", "valueEur": "180.00" });
    let march = |value: &str| json!({ "date": "2020-03-01", "valueEur": value });
    let sidecar = MockServer::start().await;
    answer_in_turn(
        &sidecar,
        vec![
            read(priced(json!([february, march("170.00")])), "s1"),
            // The first month left the chart, and the next one was corrected.
            read(priced(json!([march("160.00")])), "s2"),
            read(Value::Null, "s3"),
        ],
    )
    .await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;
    sync_stored(&app, &client, BANK, member_id, BASE).await;

    for _ in 0..2 {
        sync_again(&app, &client).await;
        let stored = points(&app).await;
        for (day, value) in [
            ("2020-01-31", "200"),
            ("2020-02-15", "180"),
            ("2020-03-15", "160"),
        ] {
            let point = stored
                .iter()
                .find(|p| p.0 == "bricks_property_p-1" && p.1.to_string() == day)
                .unwrap();
            assert_eq!((point.2, point.3), (d(value), d("200")), "{day}");
        }
    }
}

#[tokio::test]
async fn two_contracts_of_one_name_get_no_past_days() {
    let named = |id: &str| {
        let mut contract = detailed(id, false, "500.00", Value::Null);
        contract["name"] = json!("Projet A");
        contract
    };
    // One of the two was sold back: what is left adds up to the other's value.
    let mut gone = named("p-2");
    gone["refunded"] = json!(true);
    gone["valueEur"] = json!("0");
    let mut body = portfolio(vec![named("p-1"), gone], "500.00", "0", "s");
    body["operations"] = json!([
        operation("o-1", "topup_card", None, "500.00"),
        operation("o-2", "primary_purchase", Some("Projet A"), "-500.00"),
        operation("o-3", "primary_purchase", Some("Projet A"), "-500.00"),
        operation(
            "o-4",
            "obligation_principal_repayment_total",
            Some("Projet A"),
            "500.00"
        ),
    ]);
    let sidecar = MockServer::start().await;
    answer(&sidecar, "/portfolio", body).await;
    let app = app_with_sidecar(URL, &sidecar).await;
    let (client, member_id) = admin(&app).await;

    sync_stored(&app, &client, BANK, member_id, BASE).await;

    let stored = points(&app).await;
    let drawn = |id: &str| stored.iter().filter(|p| p.0 == id).count();
    assert_eq!(drawn("bricks_property_p-1"), 1, "today's point only");
    assert!(drawn("bricks_wallet") > 1);
}

async fn points(
    app: &picsou::testing::TestApp,
) -> Vec<(String, chrono::NaiveDate, Decimal, Decimal)> {
    picsou::db::query_as(
        "SELECT a.external_account_id, s.date, s.balance, s.invested_amount \
         FROM balance_snapshot s JOIN account a ON a.id = s.account_id ORDER BY 1, 2",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}
