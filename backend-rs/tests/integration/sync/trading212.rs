//! Trading 212: /api/trading212 over HTTP, the API stubbed with wiremock (TRADING212_API_URL).

use std::time::Duration;

use picsou::ledger::model::{AccountHolding, Transaction, TransactionType};
use picsou::ledger::sidecar::SyncStatus;
use picsou::ledger::{holdings, transactions};
use picsou::sync::trading212;
use picsou::testing::{Client, Response, TestApp};
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use wiremock::matchers::{basic_auth, header, method, path, query_param};
use wiremock::{Mock, MockServer, Respond, ResponseTemplate};

use crate::writer_free::{Slow, stays_writable_while};

const KEY: &str = "synthetic-key";
const SECRET: &str = "synthetic-secret";
const PASSWORD: &str = "password-1234";
const SUMMARY: &str = "/equity/account/summary";
const POSITIONS: &str = "/equity/positions";
const ORDERS: &str = "/equity/history/orders";
const DIVIDENDS: &str = "/equity/history/dividends";
const MOVEMENTS: &str = "/equity/history/transactions";

fn d(value: &str) -> Decimal {
    value.parse().unwrap()
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn page(items: Value) -> ResponseTemplate {
    ok(json!({"items": items, "nextPagePath": null}))
}

fn summary(currency: &str, invested: i64) -> Value {
    json!({
        "id": 1000001, "currency": currency, "totalValue": 100 + invested,
        "cash": {"availableToTrade": 80, "inPies": 5, "reservedForOrders": 15},
        "investments": {"currentValue": invested, "totalCost": 800,
            "realizedProfitLoss": 0, "unrealizedProfitLoss": 100}
    })
}

/// A line quoted in pence, whose value in euros is the wallet's.
fn positions() -> Value {
    json!([{
        "instrument": {"ticker": "FAKEl_EQ", "name": "Fake plc", "isin": "GB00FAKE0011",
            "currency": "GBX"},
        "createdAt": "2026-01-05T10:00:00Z", "quantity": 10, "quantityInPies": 0,
        "averagePricePaid": 6800, "currentPrice": 7700,
        "walletImpact": {"currency": "EUR", "currentValue": 900, "totalCost": 800,
            "unrealizedProfitLoss": 100, "fxImpact": 0}
    }])
}

fn fill(id: i64, side: &str, isin: &str, net: i64) -> Value {
    json!({
        "order": {"id": id, "side": side, "status": "FILLED",
            "instrument": {"ticker": "FAKEl_EQ", "name": "Fake plc", "isin": isin}},
        "fill": {"id": id, "type": "TRADE", "filledAt": "2026-01-05T10:00:00Z", "price": 6800,
            "quantity": 10, "walletImpact": {"currency": "EUR", "netValue": net, "fxRate": 1,
                "taxes": [{"name": "STAMP_DUTY", "currency": "EUR", "quantity": 4,
                    "chargedAt": "2026-01-05T10:00:00Z"}]}}
    })
}

fn movement(reference: &str, kind: &str, amount: i64) -> Value {
    json!({"reference": reference, "type": kind, "amount": amount, "currency": "EUR",
        "dateTime": "2026-01-02T10:00:00Z"})
}

struct T212 {
    app: TestApp,
    server: MockServer,
    client: Client,
    member: i64,
}

impl T212 {
    async fn start() -> Self {
        let server = MockServer::start().await;
        let app = TestApp::builder()
            .env("TRADING212_API_URL", server.uri())
            .with_admin()
            .spawn()
            .await;
        let (_, member) = app.create_member("alice", PASSWORD).await;
        let client = app.login("alice", PASSWORD).await;
        Self {
            app,
            server,
            client,
            member,
        }
    }

    /// Answers a path, for the synthetic key alone. The first answer mounted wins.
    async fn on(&self, url_path: &str, answer: impl Respond + 'static) {
        Mock::given(method("GET"))
            .and(path(url_path))
            .and(basic_auth(KEY, SECRET))
            .respond_with(answer)
            .mount(&self.server)
            .await;
    }

    async fn portfolio(&self) {
        self.on(SUMMARY, ok(summary("EUR", 900))).await;
        self.on(POSITIONS, ok(positions())).await;
    }

    async fn history(&self) {
        self.on(ORDERS, page(json!([fill(1, "BUY", "GB00FAKE0011", 804)])))
            .await;
        self.on(
            DIVIDENDS,
            page(
                json!([{"reference": "d1", "paidOn": "2026-02-01T10:00:00Z", "amount": 7,
                "currency": "EUR", "ticker": "FAKEl_EQ", "type": "ORDINARY",
                "instrument": {"ticker": "FAKEl_EQ", "name": "Fake plc", "isin": "GB00FAKE0011"}}]),
            ),
        )
        .await;
        self.on(
            MOVEMENTS,
            page(json!([
                movement("m3", "INTEREST_ON_FREE_CASH", 1),
                movement("m2", "WITHDRAW", 50),
                movement("m1", "DEPOSIT", 1000)
            ])),
        )
        .await;
    }

    async fn connect(&self) -> Response {
        self.client
            .post("/api/trading212/connect")
            .json(&json!({"apiKey": KEY, "apiSecret": SECRET}))
            .send()
            .await
    }

    async fn sync(&self) -> Response {
        self.app.clock.advance(Duration::from_secs(61));
        self.client.post("/api/trading212/sync").send().await
    }

    async fn status(&self) -> Value {
        self.client
            .get("/api/trading212/status")
            .send()
            .await
            .json()
    }

    /// Waits for the background import to end.
    async fn settled(&self) -> Value {
        for _ in 0..200 {
            if !trading212::history_running(&self.app.state, self.member) {
                return self.status().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the history import never ended");
    }

    async fn account(&self) -> Option<(i64, Decimal, String)> {
        picsou::db::query_as(
            "SELECT id, current_balance, type::text FROM account WHERE member_id = $1 \
             AND external_account_id = 't212_1000001' AND deleted_at IS NULL",
        )
        .bind(self.member)
        .fetch_optional(&self.app.state.db)
        .await
        .unwrap()
    }

    async fn lines(&self) -> Vec<AccountHolding> {
        let (id, ..) = self.account().await.expect("an account");
        holdings::find_by_account(&self.app.state.db, id)
            .await
            .unwrap()
    }

    /// The operations, by external id.
    async fn operations(&self) -> Vec<Transaction> {
        let (id, ..) = self.account().await.expect("an account");
        let mut rows = transactions::find_synced_by_account(&self.app.state.db, id, None)
            .await
            .unwrap();
        rows.sort_by(|a, b| a.external_id.cmp(&b.external_id));
        rows
    }

    async fn ids(&self) -> Vec<String> {
        let rows = self.operations().await;
        rows.into_iter().filter_map(|r| r.external_id).collect()
    }

    async fn stored(&self) -> Option<(String, String)> {
        picsou::db::query_as(
            "SELECT api_key, api_secret FROM trading212_connection WHERE member_id = $1",
        )
        .bind(self.member)
        .fetch_optional(&self.app.state.db)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn connecting_imports_the_positions_the_cash_and_the_history() {
    let t = T212::start().await;
    t.portfolio().await;
    t.history().await;
    let connected = t.connect().await;
    assert_eq!(
        connected.status,
        StatusCode::NO_CONTENT,
        "{}",
        connected.text()
    );
    let status = t.settled().await;
    assert_eq!(status["connected"], true);
    assert_eq!(status["status"], "CONNECTED");
    assert_eq!(status["historyStatus"], "COMPLETE");
    assert!(!status.to_string().contains("synthetic"), "{status}");

    let (_, balance, kind) = t.account().await.expect("an account");
    assert_eq!((balance, kind.as_str()), (d("1000"), "COMPTE_TITRES"));
    let lines = t.lines().await;
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].isin.as_deref(), Some("GB00FAKE0011"));
    assert_eq!(lines[0].quantity, d("10"));
    assert_eq!(lines[0].provider_value_eur, Some(d("900")));
    assert_eq!(lines[0].provider_pnl_eur, Some(d("100")));

    let rows = t.operations().await;
    let figures: Vec<_> = rows
        .iter()
        .map(|r| (r.external_id.as_deref().unwrap(), r.amount, r.tx_type))
        .collect();
    let of = |id: &str| rows.iter().find(|r| r.external_id.as_deref() == Some(id));
    assert_eq!(
        figures.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>(),
        [
            ("div-d1", d("7")),
            ("fill-1", d("-804")),
            ("tx-m1", d("1000")),
            ("tx-m2", d("-50")),
            ("tx-m3", d("1")),
        ]
    );
    let buy = of("fill-1").unwrap();
    assert_eq!(buy.tx_type, Some(TransactionType::Buy));
    assert_eq!(buy.ticker.as_deref(), Some(lines[0].ticker.as_str()));
    assert_eq!(
        (buy.price_per_unit, buy.fees),
        (Some(d("80")), Some(d("4")))
    );

    // The key is encrypted at rest.
    let (key, secret) = t.stored().await.expect("a connection");
    assert!(!key.contains(KEY) && !secret.contains(SECRET));

    // The same answers again change nothing.
    assert_eq!(t.sync().await.status, StatusCode::NO_CONTENT);
    t.settled().await;
    assert_eq!(t.ids().await.len(), 5);
    assert_eq!(t.lines().await.len(), 1);
}

#[tokio::test]
async fn a_key_without_a_secret_is_sent_alone() {
    let t = T212::start().await;
    for (url_path, answer) in [
        (SUMMARY, ok(summary("EUR", 900))),
        (POSITIONS, ok(positions())),
        (ORDERS, page(json!([]))),
        (DIVIDENDS, page(json!([]))),
        (MOVEMENTS, page(json!([]))),
    ] {
        Mock::given(method("GET"))
            .and(path(url_path))
            .and(header("authorization", KEY))
            .respond_with(answer)
            .mount(&t.server)
            .await;
    }
    let connect = |body: Value| t.client.post("/api/trading212/connect").json(&body).send();
    let connected = connect(json!({"apiKey": KEY, "apiSecret": " "})).await;
    assert_eq!(connected.status, StatusCode::NO_CONTENT);
    assert_eq!(t.settled().await["historyStatus"], "COMPLETE");
    // The stored key, read back, is sent the same way.
    assert_eq!(t.sync().await.status, StatusCode::NO_CONTENT);
    t.settled().await;

    t.app.clock.advance(Duration::from_secs(61));
    let absent = connect(json!({"apiKey": KEY})).await;
    assert_eq!(absent.status, StatusCode::NO_CONTENT);
    let no_key = connect(json!({"apiSecret": SECRET})).await;
    assert_eq!(no_key.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(no_key.text().contains("apiKey"), "{}", no_key.text());
}

/// The balance, the type and the operations (id, kind) of the card's account.
async fn card(t: &T212) -> Option<(Decimal, String, Vec<(String, String)>)> {
    let (id, balance, kind): (i64, Decimal, String) = picsou::db::query_as(
        "SELECT id, current_balance, type::text FROM account WHERE member_id = $1 \
         AND external_account_id = 't212_1000001-card' AND deleted_at IS NULL",
    )
    .bind(t.member)
    .fetch_optional(&t.app.state.db)
    .await
    .unwrap()?;
    let rows = transactions::find_synced_by_account(&t.app.state.db, id, None)
        .await
        .unwrap();
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|r| (r.external_id.unwrap(), r.kind.unwrap()))
        .collect();
    rows.sort();
    Some((balance, kind, rows))
}

#[tokio::test]
async fn the_money_of_the_card_is_a_current_account_with_the_cash_movements() {
    let t = T212::start().await;
    t.portfolio().await;
    t.history().await;
    t.connect().await;
    t.settled().await;
    // The total counts no other cash: there is no card.
    assert!(card(&t).await.is_none());
    assert_eq!(t.ids().await.len(), 5);

    let with_total = |total: i64| {
        let mut answer = summary("EUR", 900);
        answer["totalValue"] = json!(total);
        ok(answer)
    };
    let movements = [
        ("tx-m1", "TRANSFER"),
        ("tx-m2", "OTHER"),
        ("tx-m3", "INTEREST"),
    ]
    .map(|(id, kind)| (id.to_owned(), kind.to_owned()));
    // Spent to the last cent, the card keeps its account.
    for (total, balance) in [(1060, "60"), (1000, "0")] {
        t.server.reset().await;
        t.on(SUMMARY, with_total(total)).await;
        t.on(POSITIONS, ok(positions())).await;
        t.history().await;
        assert_eq!(t.sync().await.status, StatusCode::NO_CONTENT);
        assert_eq!(t.settled().await["historyStatus"], "COMPLETE");
        let (stored, kind, rows) = card(&t).await.expect("the card's account");
        assert_eq!((stored, kind.as_str()), (d(balance), "CHECKING"));
        // Those imported before are moved, not booked twice.
        assert_eq!(rows, movements);
        assert_eq!(t.ids().await, ["div-d1", "fill-1"]);
        assert_eq!(t.account().await.expect("an account").1, d("1000"));
    }
}

/// The portfolio with a total of `total` euros, 1000 of them outside the card.
async fn total(t: &T212, total: i64) {
    let mut answer = summary("EUR", 900);
    answer["totalValue"] = json!(total);
    t.on(SUMMARY, ok(answer)).await;
    t.on(POSITIONS, ok(positions())).await;
}

#[tokio::test]
async fn a_deleted_card_account_keeps_its_movements() {
    let t = T212::start().await;
    total(&t, 1060).await;
    t.history().await;
    t.connect().await;
    t.settled().await;
    let (.., movements) = card(&t).await.expect("the card's account");
    assert_eq!(movements.len(), 3);
    let id: i64 = picsou::db::query_scalar(
        "SELECT id FROM account WHERE external_account_id = 't212_1000001-card'",
    )
    .fetch_one(&t.app.state.db)
    .await
    .unwrap();
    let deleted = t.client.delete(&format!("/api/accounts/{id}")).send().await;
    assert!(deleted.status.is_success(), "{}", deleted.text());

    // Whatever the card holds, its movements are not booked on the other account meanwhile.
    for left in [1060, 1000] {
        t.server.reset().await;
        total(&t, left).await;
        t.history().await;
        assert_eq!(t.sync().await.status, StatusCode::NO_CONTENT);
        assert_eq!(t.settled().await["historyStatus"], "COMPLETE");
        assert!(card(&t).await.is_none());
        assert_eq!(t.ids().await, ["div-d1", "fill-1"]);
    }

    let restored = t
        .client
        .post(&format!("/api/accounts/{id}/restore"))
        .send()
        .await;
    assert!(restored.status.is_success(), "{}", restored.text());
    // The next sync brings the movements missed while it was deleted.
    t.server.reset().await;
    total(&t, 1000).await;
    t.on(MOVEMENTS, page(json!([movement("m4", "DEPOSIT", 20)])))
        .await;
    t.history().await;
    assert_eq!(t.sync().await.status, StatusCode::NO_CONTENT);
    t.settled().await;
    let (.., rows) = card(&t).await.expect("the card's account");
    assert_eq!(rows.len(), 4);
    assert_eq!(t.ids().await, ["div-d1", "fill-1"]);
}

#[tokio::test]
async fn a_fee_moved_to_the_card_counts_in_the_budget() {
    let t = T212::start().await;
    let neutral = || async {
        picsou::db::query_scalar::<bool>(
            "SELECT budget_neutral FROM transaction WHERE external_id = 'tx-f1'",
        )
        .fetch_one(&t.app.state.db)
        .await
        .unwrap()
    };
    // Paid from what is invested while there is no card, from a current account after.
    for (left, expected) in [(1000, true), (1060, false)] {
        t.server.reset().await;
        total(&t, left).await;
        t.on(MOVEMENTS, page(json!([movement("f1", "FEE", 2)])))
            .await;
        t.history().await;
        if expected {
            t.connect().await;
        } else {
            assert_eq!(t.sync().await.status, StatusCode::NO_CONTENT);
        }
        assert_eq!(t.settled().await["historyStatus"], "COMPLETE");
        assert_eq!(neutral().await, expected);
    }
}

#[tokio::test]
async fn another_member_sees_neither_the_connection_nor_the_account() {
    let t = T212::start().await;
    t.portfolio().await;
    t.history().await;
    t.connect().await;
    t.settled().await;
    t.app.create_member("bob", PASSWORD).await;
    let bob = t.app.login("bob", PASSWORD).await;
    let status: Value = bob.get("/api/trading212/status").send().await.json();
    assert_eq!(status["connected"], false);
    assert_eq!(status["historyRunning"], false);
    let sync = bob.post("/api/trading212/sync").send().await;
    assert_eq!(sync.status, StatusCode::NOT_FOUND);
    let accounts: Value = bob.get("/api/accounts").send().await.json();
    assert_eq!(accounts, json!([]));
    let removed = bob.delete("/api/trading212/connection").send().await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    assert!(t.stored().await.is_some());
}

#[tokio::test]
async fn a_refused_key_stores_nothing_and_later_asks_to_connect_again() {
    let t = T212::start().await;
    let refused = t.connect().await;
    // No stub takes the key: wiremock answers 404, which is not a refusal of the key.
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(t.stored().await.is_none());

    t.portfolio().await;
    t.history().await;
    t.app.clock.advance(Duration::from_secs(61));
    assert_eq!(t.connect().await.status, StatusCode::NO_CONTENT);
    t.settled().await;

    t.server.reset().await;
    t.on(SUMMARY, ResponseTemplate::new(401)).await;
    let expired = t.sync().await;
    assert_eq!(expired.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(expired.json()["code"], "SESSION_EXPIRED");
    assert_eq!(t.status().await["status"], "REAUTH_REQUIRED");
    let reported = trading212::resync_reporting(&t.app.state, t.member).await;
    assert_eq!(reported.status, SyncStatus::NeedsReauth);
    // An outage afterwards does not hide that a new key is needed.
    t.server.reset().await;
    t.on(SUMMARY, ResponseTemplate::new(500)).await;
    t.sync().await;
    assert_eq!(t.status().await["status"], "REAUTH_REQUIRED");
    // What was imported stays.
    assert_eq!(t.account().await.expect("an account").1, d("1000"));
}

#[tokio::test]
async fn a_key_without_a_history_permission_still_imports_the_rest() {
    let t = T212::start().await;
    t.portfolio().await;
    t.on(ORDERS, ResponseTemplate::new(403)).await;
    t.history().await;
    assert_eq!(t.connect().await.status, StatusCode::NO_CONTENT);
    let status = t.settled().await;
    assert_eq!(status["status"], "CONNECTED");
    assert_eq!(status["historyStatus"], "FORBIDDEN");
    assert_eq!(t.ids().await, ["div-d1", "tx-m1", "tx-m2", "tx-m3"]);
}

#[tokio::test]
async fn a_key_that_cannot_read_the_positions_is_refused() {
    let t = T212::start().await;
    t.on(SUMMARY, ok(summary("EUR", 900))).await;
    t.on(POSITIONS, ResponseTemplate::new(403)).await;
    let refused = t.connect().await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.json()["code"], "PERMISSION_MISSING");
    assert!(t.stored().await.is_none());
}

#[tokio::test]
async fn an_account_in_another_currency_is_refused() {
    let t = T212::start().await;
    t.on(SUMMARY, ok(summary("GBP", 900))).await;
    t.on(POSITIONS, ok(positions())).await;
    let refused = t.connect().await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(refused.json()["code"], "UNSUPPORTED_CURRENCY");
    assert!(t.stored().await.is_none() && t.account().await.is_none());
}

#[tokio::test]
async fn an_answer_without_its_positions_keeps_the_stored_ones() {
    let t = T212::start().await;
    t.portfolio().await;
    t.history().await;
    t.connect().await;
    t.settled().await;
    t.server.reset().await;
    t.on(SUMMARY, ok(summary("EUR", 900))).await;
    t.on(POSITIONS, ok(json!([]))).await;
    let refused = t.sync().await;
    assert_eq!(refused.json()["code"], "PORTFOLIO_INCOMPLETE");
    assert_eq!(t.status().await["status"], "ERROR");
    assert_eq!(t.lines().await.len(), 1);
}

/// The next page's path is data: its query goes on our own path, never the key to its host.
#[tokio::test]
async fn the_history_is_read_page_by_page_on_the_configured_host() {
    let t = T212::start().await;
    let elsewhere = MockServer::start().await;
    t.portfolio().await;
    let next = format!("{}{ORDERS}?limit=50&cursor=7", elsewhere.uri());
    Mock::given(method("GET"))
        .and(path(ORDERS))
        .and(query_param("cursor", "7"))
        .respond_with(page(json!([fill(1, "BUY", "GB00FAKE0011", 804)])))
        .mount(&t.server)
        .await;
    t.on(
        ORDERS,
        ok(json!({"items": [fill(2, "SELL", "IE00FAKE0022", 96)], "nextPagePath": next})),
    )
    .await;
    t.history().await;
    t.connect().await;
    assert_eq!(t.settled().await["historyStatus"], "COMPLETE");
    let ids = t.ids().await;
    // Sold out: the second one is no longer among the positions.
    assert!(ids.contains(&"fill-1".to_owned()) && ids.contains(&"fill-2".to_owned()));
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_next_page_given_as_a_bare_query_is_followed() {
    let t = T212::start().await;
    t.portfolio().await;
    Mock::given(method("GET"))
        .and(path(MOVEMENTS))
        .and(query_param("cursor", "7"))
        .respond_with(page(json!([movement("m8", "DEPOSIT", 20)])))
        .mount(&t.server)
        .await;
    t.on(
        MOVEMENTS,
        ok(json!({"items": [movement("m9", "DEPOSIT", 10)],
            "nextPagePath": "limit=50&cursor=7"})),
    )
    .await;
    t.history().await;
    t.connect().await;
    assert_eq!(t.settled().await["historyStatus"], "COMPLETE");
    let ids = t.ids().await;
    assert!(ids.contains(&"tx-m8".to_owned()) && ids.contains(&"tx-m9".to_owned()));
}

#[tokio::test]
async fn a_rate_limited_request_waits_for_the_reset_and_goes_on() {
    let t = T212::start().await;
    let reset = t.app.state.clock.now().timestamp().to_string();
    Mock::given(method("GET"))
        .and(path(SUMMARY))
        .respond_with(ResponseTemplate::new(429).insert_header("x-ratelimit-reset", reset.as_str()))
        .up_to_n_times(1)
        .mount(&t.server)
        .await;
    t.portfolio().await;
    t.history().await;
    assert_eq!(t.connect().await.status, StatusCode::NO_CONTENT);
    t.settled().await;
}

#[tokio::test]
async fn a_failed_history_keeps_the_positions_and_says_so() {
    let t = T212::start().await;
    t.portfolio().await;
    t.on(DIVIDENDS, ResponseTemplate::new(500)).await;
    t.history().await;
    assert_eq!(t.connect().await.status, StatusCode::NO_CONTENT);
    let status = t.settled().await;
    assert_eq!(status["status"], "CONNECTED");
    assert_eq!(status["historyStatus"], "FAILED");
    assert_eq!(t.lines().await.len(), 1);
    assert!(t.ids().await.is_empty(), "all or nothing");
}

#[tokio::test]
async fn a_history_still_read_when_the_connection_goes_writes_nothing() {
    let t = T212::start().await;
    t.portfolio().await;
    let (slow, asked) = Slow::answering(page(json!([fill(1, "BUY", "GB00FAKE0011", 804)])));
    t.on(ORDERS, slow).await;
    t.history().await;
    t.connect().await;
    asked.notified().await;
    let gone = t.client.delete("/api/trading212/connection").send().await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT);
    assert_eq!(t.settled().await["connected"], false);
    assert!(t.ids().await.is_empty());
    assert_eq!(t.lines().await.len(), 1, "the imported account stays");
}

#[tokio::test]
async fn a_connection_removed_during_the_sign_in_is_not_stored() {
    let t = T212::start().await;
    let (slow, asked) = Slow::answering(ok(summary("EUR", 900)));
    t.on(SUMMARY, slow).await;
    t.on(POSITIONS, ok(positions())).await;
    let removing = async {
        asked.notified().await;
        t.client.delete("/api/trading212/connection").send().await
    };
    let (connected, _) = tokio::join!(t.connect(), removing);
    assert_eq!(connected.status, StatusCode::CONFLICT);
    assert!(t.stored().await.is_none() && t.account().await.is_none());
}

#[tokio::test]
async fn deleting_the_account_removes_the_connection() {
    let t = T212::start().await;
    t.portfolio().await;
    t.history().await;
    t.connect().await;
    t.settled().await;
    let (id, ..) = t.account().await.expect("an account");
    let impact: Value = t
        .client
        .get(&format!("/api/accounts/{id}/deletion-impact"))
        .send()
        .await
        .json();
    assert_eq!(impact["connectionLabel"], "Trading 212");
    let deleted = t.client.delete(&format!("/api/accounts/{id}")).send().await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert!(t.stored().await.is_none());
}

#[tokio::test]
async fn the_database_stays_writable_while_the_api_answers() {
    let t = T212::start().await;
    let (slow, asked) = Slow::answering(ok(summary("EUR", 900)));
    t.on(SUMMARY, slow).await;
    t.on(POSITIONS, ok(positions())).await;
    t.history().await;
    let connected = stays_writable_while(&t.app.state.db, &asked, t.connect()).await;
    assert_eq!(connected.status, StatusCode::NO_CONTENT);
}
