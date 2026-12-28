//! Bienprêter end to end: the API, the in-process reader and the import, against a synthetic copy
//! of the site. Every name, id and amount is made up.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use picsou::ledger::sidecar::SidecarBank;
use picsou::testing::{Client, TestApp};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::support::{admin, count, d, member, n, session_of, settle};

const BANK: SidecarBank = SidecarBank::Bienpreter;
const EMAIL: &str = "member@example.com";
const PASSWORD: &str = "secret";
const REMEMBER: &str = "REMEMBERME=stay-1";

/// One line of the operations table.
#[derive(Clone)]
struct Line {
    label: &'static str,
    about: String,
    date: &'static str,
    amount: &'static str,
}

#[derive(Default)]
struct Site {
    sessions: HashSet<String>,
    opened: usize,
    /// Whether the "stay signed in" cookie still opens a session.
    remembers: bool,
    code: Option<&'static str>,
    code_page: Option<&'static str>,
    contracts: Vec<Value>,
    dues: HashMap<u64, Vec<Value>>,
    /// The status of the contracts that are not running (3).
    statuses: HashMap<u64, i64>,
    lines: Vec<Line>,
    /// Added to the balance the header shows, so that the operations do not add up to it.
    drift: Decimal,
    /// API answers with this status instead of its data.
    api_down: Option<u16>,
    requests: Vec<String>,
}

fn page(html: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(html.to_owned(), "text/html; charset=utf-8")
}

fn to(path: &str) -> ResponseTemplate {
    ResponseTemplate::new(302).insert_header("location", path)
}

impl Site {
    fn open(&mut self, answer: ResponseTemplate) -> ResponseTemplate {
        self.opened += 1;
        let id = format!("php-{}", self.opened);
        self.sessions.insert(id.clone());
        answer.append_header("set-cookie", format!("PHPSESSID={id}; path=/; httponly"))
    }

    fn balance(&self) -> Decimal {
        let amounts = self.lines.iter().map(|l| d(l.amount));
        amounts.sum::<Decimal>() + self.drift
    }

    fn answer(&mut self, request: &Request) -> ResponseTemplate {
        let path = request.url.path().to_owned();
        self.requests.push(path.clone());
        let query: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
        let cookies = request
            .headers
            .get("cookie")
            .map_or("", |c| c.to_str().unwrap())
            .to_owned();
        let body: HashMap<String, String> = url::form_urlencoded::parse(&request.body)
            .into_owned()
            .collect();
        let field = |name: &str| body.get(name).map(String::as_str);
        let signed_in = self
            .sessions
            .iter()
            .any(|id| cookies.split("; ").any(|c| c == format!("PHPSESSID={id}")));

        match (request.method.as_str(), path.as_str()) {
            ("GET", "/connexion") => page(&login_page("")),
            ("POST", "/connexion") => {
                if field("_csrf_token") != Some("tok&1")
                    || field("user_login[_token]") != Some("tok2")
                {
                    return page(&login_page("Jeton CSRF invalide."));
                }
                if field("user_login[email]") != Some(EMAIL)
                    || field("user_login[password]") != Some(PASSWORD)
                {
                    return page(&login_page("Identifiants invalides."));
                }
                assert_eq!(field("user_login[remember_me]"), Some("1"));
                if self.code.is_some() || self.code_page.is_some() {
                    return to("/2fa");
                }
                self.remembers = true;
                self.open(to("/u/tableau-de-bord"))
                    .append_header("set-cookie", format!("{REMEMBER}; path=/; httponly"))
            }
            ("GET", "/2fa") => page(self.code_page.unwrap_or(CODE_PAGE)),
            ("POST", "/2fa_check") => {
                assert_eq!(field("_csrf_token"), Some("tok3"));
                if field("_auth_code") != self.code {
                    return to("/2fa");
                }
                assert_eq!(field("_trusted"), Some("1"));
                self.open(to("/u/tableau-de-bord"))
            }
            (_, path) if path.starts_with("/api/") => {
                if !signed_in {
                    return ResponseTemplate::new(403).set_body_json(json!({ "error": "denied" }));
                }
                if let Some(status) = self.api_down {
                    return ResponseTemplate::new(status);
                }
                self.api(path, &query)
            }
            (_, path) if path.starts_with("/u/") => {
                if !signed_in {
                    if self.remembers && cookies.contains(REMEMBER) {
                        let html = self.signed_in_page(path, &query);
                        return self.open(page(&html));
                    }
                    return to("/connexion");
                }
                page(&self.signed_in_page(path, &query))
            }
            _ => ResponseTemplate::new(404),
        }
    }

    fn api(&self, path: &str, query: &HashMap<String, String>) -> ResponseTemplate {
        let answer = match path.strip_prefix("/api/v1/contracts/") {
            None => list(&self.contracts, query, 2),
            Some(id) => {
                let id: u64 = id.parse().unwrap();
                if query.contains_key("group") {
                    list(self.dues.get(&id).map_or(&[], Vec::as_slice), query, 200)
                } else {
                    json!({ "id": id, "status": {
                        "status": self.statuses.get(&id).copied().unwrap_or(3)
                    }})
                }
            }
        };
        ResponseTemplate::new(200).set_body_json(answer)
    }

    fn signed_in_page(&self, path: &str, query: &HashMap<String, String>) -> String {
        let props = json!({ "user": { "lastBalanceAmount": n(&self.balance().to_string()) } });
        let props = props.to_string().replace('"', "&quot;");
        let header = format!("<div data-svelte-props-value='{props}'></div>");
        if path != "/u/operations" {
            return header;
        }
        let page: usize = query.get("page").map_or(1, |p| p.parse().unwrap());
        let rows: String = self
            .lines
            .iter()
            .skip((page - 1) * 10)
            .take(10)
            .map(|l| {
                format!(
                    "<tr class=\"r\"><td><p class=\"transaction__name\"><i></i>{}</p></td>\
                     <td>{}</td><td>{}</td><td>{}&nbsp;€</td><td>-</td></tr>",
                    l.label,
                    l.about,
                    l.date,
                    l.amount.replace('.', ",")
                )
            })
            .collect();
        let rows = if rows.is_empty() {
            "<tr><td colspan=\"5\">Aucune opération pour le moment</td></tr>".to_owned()
        } else {
            rows
        };
        format!(
            "{header}<table><thead><tr><th>Opération</th></tr></thead><tbody>{rows}</tbody></table>\
             <p>{} résultats au total</p>",
            self.lines.len()
        )
    }
}

/// One page of `items`, never more than `cap` whatever the caller asks for.
fn list(items: &[Value], query: &HashMap<String, String>, cap: usize) -> Value {
    let page: usize = query.get("page").map_or(1, |p| p.parse().unwrap());
    let results: Vec<&Value> = items.iter().skip((page - 1) * cap).take(cap).collect();
    json!({ "results": results, "total": items.len(), "page": page, "limit": cap })
}

fn login_page(message: &str) -> String {
    format!(
        "<form action=\"/recherche\"><input name=\"q\"></form><p>{message}</p>\
         <form method=\"post\"><input type=\"hidden\" name=\"_csrf_token\" value=\"tok&amp;1\">\
         <input type=\"email\" name=\"user_login[email]\">\
         <input type=\"password\" name=\"user_login[password]\">\
         <input type=\"checkbox\" name=\"user_login[remember_me]\" value=\"1\">\
         <input type=\"hidden\" name=\"user_login[_token]\" value=\"tok2\"></form>"
    )
}

const CODE_PAGE: &str = "<form method=\"post\" action=\"/2fa_check\">\
    <input type=\"text\" name=\"_auth_code\"><input type=\"checkbox\" name=\"_trusted\">\
    <input type=\"hidden\" name=\"_csrf_token\" value=\"tok3\"></form>";

struct Fake(Arc<Mutex<Site>>);

impl Respond for Fake {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.0.lock().unwrap().answer(request)
    }
}

struct World {
    app: TestApp,
    client: Client,
    member_id: i64,
    site: Arc<Mutex<Site>>,
    _server: MockServer,
}

impl World {
    async fn new(site: Site) -> Self {
        let site = Arc::new(Mutex::new(site));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(Fake(site.clone()))
            .mount(&server)
            .await;
        let app = TestApp::builder()
            .with_admin()
            .env("BIENPRETER_BASE_URL", server.uri())
            .spawn()
            .await;
        let (client, member_id) = admin(&app).await;
        Self {
            app,
            client,
            member_id,
            site,
            _server: server,
        }
    }

    fn site(&self) -> std::sync::MutexGuard<'_, Site> {
        self.site.lock().unwrap()
    }

    async fn sign_in(&self) -> picsou::testing::Response {
        self.client
            .post("/api/bienpreter/auth/initiate")
            .json(&json!({ "email": EMAIL, "password": PASSWORD }))
            .send()
            .await
    }

    /// Signs in and waits for the first import.
    async fn connect(&self) -> Value {
        let answer = self.sign_in().await;
        assert_eq!(answer.status, 200, "{}", answer.text());
        settle(&self.app).await;
        self.status().await
    }

    async fn status(&self) -> Value {
        let status = self.client.get("/api/bienpreter/status").send().await;
        status.json()
    }

    async fn sync(&self) -> Value {
        let queued = self.client.post("/api/bienpreter/sync").send().await;
        assert_eq!(queued.status, 202, "{}", queued.text());
        settle(&self.app).await;
        self.status().await
    }

    async fn balance(&self, external_id: &str) -> Option<Decimal> {
        picsou::db::query_scalar(
            "SELECT current_balance FROM account WHERE member_id = $1 AND external_account_id = $2",
        )
        .bind(self.member_id)
        .bind(external_id)
        .fetch_optional(&self.app.state.db)
        .await
        .unwrap()
    }

    /// Description, amount, category and whether the budget leaves the row out.
    async fn transactions(&self) -> Vec<(String, Decimal, Option<String>, bool)> {
        picsou::db::query_as(
            "SELECT t.description, t.amount, c.slug, t.budget_neutral FROM transaction t \
             LEFT JOIN category c ON c.id = t.category_id \
             ORDER BY t.date, t.description, t.amount",
        )
        .fetch_all(&self.app.state.db)
        .await
        .unwrap()
    }

    async fn transaction_count(&self) -> i64 {
        count(&self.app, "SELECT COUNT(*) FROM transaction").await
    }
}

fn contract(id: u64, project: u64, amount: &str, left: &str) -> Value {
    json!({
        "id": id,
        "project": { "id": project, "title": format!("Projet {project}"), "status": 4 },
        "amount": n(amount),
        "createdAt": "2025-10-31T23:30:00+01:00",
        "capitalAmountLeft": n(left),
        "finalRefundRate": n("10.5"),
    })
}

fn due(date: &str, paid: bool, capital: &str, interest: &str) -> Value {
    json!({
        "date": format!("{date}T00:00:00+01:00"),
        "status": if paid { "Versée" } else { "A venir" },
        "capitalAmount": n(capital),
        "interestAmount": n(interest),
        "interestAmountNet": n(&(d(interest) * d("0.7")).round_dp(2).to_string()),
    })
}

fn line(label: &'static str, about: &str, date: &'static str, amount: &'static str) -> Line {
    Line {
        label,
        about: about.to_owned(),
        date,
        amount,
    }
}

fn project(id: u64) -> String {
    format!(
        "<div class=\"details-btn\">Emprunteur {id}</div>\
         <p class=\"transaction__project__name\"><a href=\"/projets/{id}\">Projet {id}</a></p>"
    )
}

/// Three loans, two of them on one project, and a refused one; twelve operations on two pages.
fn site() -> Site {
    let monthly = format!(
        "{}<div>Intérêts remboursés :<span>10,00&nbsp;€</span></div>",
        project(1)
    );
    let with_tax = format!(
        "{}<div>Capital remboursé :<span>100,00&nbsp;€</span></div>\
         <div>Intérêts remboursés :<span>10,00&nbsp;€</span></div>\
         <div>Prélèvements fiscaux et sociaux :<span>3,00&nbsp;€</span></div>",
        project(2)
    );
    let early = format!(
        "{}<a href=\"/u/mes-prets/13?listParams=x\">Gérer mon prêt</a>",
        project(3)
    );
    Site {
        contracts: vec![
            contract(11, 1, "1000", "1000"),
            contract(12, 1, "500", "400"),
            contract(13, 3, "300", "0"),
            contract(14, 4, "700", "700"),
        ],
        dues: HashMap::from([
            (
                11,
                vec![
                    due("2026-02-01", false, "1000", "8.75"),
                    due("2026-01-01", true, "0", "8.75"),
                ],
            ),
            (
                12,
                vec![
                    due("2026-01-05", true, "100", "10"),
                    due("2026-01-10", false, "400", "4"),
                ],
            ),
            (13, vec![due("2026-01-12", true, "300", "2.50")]),
        ]),
        statuses: HashMap::from([(14, 4)]),
        lines: vec![
            line("Remboursement anticipé total", &early, "12/01/26", "302.50"),
            line("Remboursement mensuel", &with_tax, "05/01/26", "107.00"),
            line(
                "Prélèvements fiscaux",
                "Prélèvements sociaux",
                "01/01/26",
                "-1.72",
            ),
            line(
                "Prélèvements fiscaux",
                "Prélèvements sociaux",
                "01/01/26",
                "-1.72",
            ),
            line(
                "Prélèvements fiscaux",
                "Impôts sur le revenu",
                "01/01/26",
                "-1.28",
            ),
            line("Remboursement mensuel", &monthly, "01/01/26", "10.00"),
            line("Bonus", "", "02/11/25", "20.00"),
            line(
                "Intention de prêt acceptée",
                &project(3),
                "01/11/25",
                "-300.00",
            ),
            line(
                "Intention de prêt acceptée",
                &project(1),
                "01/11/25",
                "-500.00",
            ),
            line(
                "Intention de prêt acceptée",
                &project(1),
                "01/11/25",
                "-1000.00",
            ),
            line("Dépôt de fonds", "", "30/10/25", "1500.00"),
            line("Dépôt de fonds", "", "29/10/25", "500.00"),
        ],
        ..Default::default()
    }
}

#[tokio::test]
async fn a_sign_in_imports_the_loans_the_wallet_and_its_operations_once() {
    let w = World::new(site()).await;
    let status = w.connect().await;
    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");

    assert_eq!(w.balance("bienpreter_loans").await, Some(d("1400")));
    assert_eq!(w.balance("bienpreter_wallet").await, Some(d("634.78")));
    // The repaid loan has no line, the refused one is no loan at all.
    let mut lines: Vec<(String, Decimal)> =
        picsou::db::query_as("SELECT name, provider_value_eur FROM account_holding")
            .fetch_all(&w.app.state.db)
            .await
            .unwrap();
    lines.sort();
    assert_eq!(
        lines,
        [
            ("Projet 1".to_owned(), d("400")),
            ("Projet 1".to_owned(), d("1000")),
        ]
    );

    let tax = Some("impots".to_owned());
    let income = Some("revenus-capital".to_owned());
    let rows = w.transactions().await;
    let total: Decimal = rows.iter().map(|r| r.1).sum();
    assert_eq!(total, d("634.78"));
    let found = |description: &str| {
        let rows = rows.iter().filter(|r| r.0 == description);
        rows.map(|r| (r.1, r.2.clone(), r.3)).collect::<Vec<_>>()
    };
    assert_eq!(found("Capital remboursé : Projet 2")[0].0, d("100"));
    assert!(
        found("Capital remboursé : Projet 2")[0].2,
        "a move from a loan"
    );
    assert_eq!(
        found("Intérêts : Projet 2"),
        [(d("10"), income.clone(), false)]
    );
    assert_eq!(
        found("Prélèvements fiscaux et sociaux : Projet 2"),
        [(d("-3"), tax.clone(), false)]
    );
    // Without details, the schedule splits it.
    assert_eq!(found("Capital remboursé : Projet 3")[0].0, d("300"));
    assert_eq!(found("Intérêts : Projet 3")[0].0, d("2.50"));
    assert_eq!(
        found("Prélèvements fiscaux : Prélèvements sociaux").len(),
        2,
        "two identical lines are two taxes"
    );
    assert_eq!(found("Bonus"), [(d("20"), income, false)]);
    assert_eq!(rows.len(), 15);

    let again = w.sync().await;
    assert_eq!(again["syncStatus"], "SUCCESS", "{again}");
    assert_eq!(w.transactions().await, rows);

    // A third identical tax is one more line.
    w.site().lines.insert(
        0,
        line(
            "Prélèvements fiscaux",
            "Prélèvements sociaux",
            "01/01/26",
            "-1.72",
        ),
    );
    w.sync().await;
    assert_eq!(w.transactions().await.len(), 16);
}

#[tokio::test]
async fn each_contract_is_a_loan_with_its_own_schedule() {
    let w = World::new(site()).await;
    w.connect().await;
    let loans: Vec<(
        String,
        Decimal,
        Decimal,
        bool,
        bool,
        Option<chrono::NaiveDate>,
    )> = picsou::db::query_as(
        "SELECT project_key, invested_eur, capital_repaid_eur, repaid, late, collected_on \
             FROM crowdfunding_loan ORDER BY project_key",
    )
    .fetch_all(&w.app.state.db)
    .await
    .unwrap();
    let signed = Some("2025-10-31".parse().unwrap());
    let key = str::to_owned;
    assert_eq!(
        loans,
        [
            (key("11"), d("1000"), d("0"), false, false, signed),
            // Its instalment of 10 January is still unpaid on the 15th.
            (key("12"), d("500"), d("100"), false, true, signed),
            (key("13"), d("300"), d("300"), true, false, signed),
        ]
    );
    let account_id = count(
        &w.app,
        "SELECT id FROM account WHERE external_account_id = 'bienpreter_loans'",
    )
    .await;
    let answer = w
        .client
        .get(&format!("/api/accounts/{account_id}/loans"))
        .send()
        .await;
    assert_eq!(answer.status, 200, "{}", answer.text());
    // What the site gives after tax, beside the gross amounts.
    let read = async |path: &str| {
        let url = format!("/api/accounts/{account_id}/{path}");
        w.client.get(&url).send().await.json()
    };
    let amount = |of: &Value, field: &str| d(&of[field].to_string());
    let loan = answer.json()[1].clone();
    assert_eq!(amount(&loan, "interestEur"), d("10"));
    assert_eq!(amount(&loan, "netInterestEur"), d("7"));
    let detail = read(&format!("loans/{}", loan["id"])).await;
    let instalments = detail["instalments"].as_array().unwrap();
    let nets = instalments.iter().map(|due| amount(due, "netInterestEur"));
    assert_eq!(nets.collect::<Vec<_>>(), [d("7"), d("2.8")]);
    let coming = read("instalments/upcoming?months=12").await;
    assert_eq!(amount(&coming[0], "netInterestEur"), d("2.8"));
    let months = read("loans/repayments").await;
    // 8.75, 10 and 2.50 gross.
    assert_eq!(amount(&months[0], "gainEur"), d("21.25"));
    assert_eq!(amount(&months[0], "netGainEur"), d("14.87"));
    let (other, _) = member(&w.app, "another").await;
    let refused = other
        .get(&format!("/api/accounts/{account_id}/loans"))
        .send()
        .await;
    assert_eq!(refused.status, 404, "{}", refused.text());
    let theirs = other.get("/api/bienpreter/status").send().await.json();
    assert_eq!(theirs["isActive"], false);
}

#[tokio::test]
async fn operations_that_do_not_add_up_are_left_out_and_the_rest_is_written() {
    let w = World::new(Site {
        drift: d("50"),
        ..site()
    })
    .await;
    let status = w.connect().await;
    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");
    assert_eq!(w.balance("bienpreter_loans").await, Some(d("1400")));
    assert_eq!(w.balance("bienpreter_wallet").await, Some(d("684.78")));
    assert_eq!(w.transaction_count().await, 0);

    w.site().drift = Decimal::ZERO;
    w.sync().await;
    assert_eq!(w.transaction_count().await, 15);
}

#[tokio::test]
async fn a_repayment_stored_whole_is_not_stored_again_once_it_can_be_split() {
    let mut start = site();
    let dues = start.dues.remove(&13).unwrap();
    start
        .dues
        .insert(13, vec![due("2026-03-12", false, "300", "2.50")]);
    let w = World::new(start).await;
    w.connect().await;
    let rows = w.transactions().await;
    let whole = "Remboursement anticipé total : Projet 3";
    assert!(rows.iter().any(|r| r.0 == whole && r.1 == d("302.50")));

    w.site().dues.insert(13, dues);
    w.sync().await;
    assert_eq!(w.transactions().await, rows);
}

#[tokio::test]
async fn the_stay_signed_in_cookie_opens_a_new_session_until_the_site_forgets_it() {
    let w = World::new(site()).await;
    w.connect().await;
    let first = session_of(&w.app, BANK, w.member_id).await.unwrap();
    w.site().sessions.clear();
    let status = w.sync().await;
    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");
    let renewed = session_of(&w.app, BANK, w.member_id).await.unwrap();
    let plain = |state: &str| w.app.state.crypto.decrypt(state).unwrap();
    assert!(plain(&first.session_state).contains("php-1"));
    assert!(plain(&renewed.session_state).contains("php-2"));

    // The cookies a failed read renewed are kept too.
    w.site().sessions.clear();
    w.site().api_down = Some(500);
    let status = w.sync().await;
    assert_eq!(status["lastSyncError"], "UPSTREAM_UNAVAILABLE", "{status}");
    assert_eq!(status["isActive"], true);
    let kept = session_of(&w.app, BANK, w.member_id).await.unwrap();
    assert!(plain(&kept.session_state).contains("php-3"));

    {
        let mut site = w.site();
        site.api_down = None;
        site.sessions.clear();
        site.remembers = false;
    }
    let status = w.sync().await;
    assert_eq!(status["lastSyncError"], "SESSION_EXPIRED", "{status}");
    assert_eq!(status["isActive"], false);
    assert_eq!(w.balance("bienpreter_loans").await, Some(d("1400")));
}

#[tokio::test]
async fn a_refused_password_stores_nothing() {
    let w = World::new(site()).await;
    let answer = w
        .client
        .post("/api/bienpreter/auth/initiate")
        .json(&json!({ "email": EMAIL, "password": "wrong" }))
        .send()
        .await;
    assert_eq!(answer.status, 422, "{}", answer.text());
    assert_eq!(answer.json()["code"], "INVALID_CREDENTIALS");
    assert!(session_of(&w.app, BANK, w.member_id).await.is_none());
}

#[tokio::test]
async fn a_code_is_asked_for_and_can_be_typed_again() {
    let w = World::new(Site {
        code: Some("123456"),
        ..site()
    })
    .await;
    let asked = w.sign_in().await.json();
    assert_eq!(asked["mfaRequired"], true, "{asked}");
    let complete = |code: &'static str| {
        w.client
            .post("/api/bienpreter/auth/complete")
            .json(&json!({ "processId": asked["processId"], "code": code }))
            .send()
    };
    let wrong = complete("000000").await;
    assert_eq!(wrong.json()["code"], "INVALID_OTP", "{}", wrong.text());
    let right = complete("123456").await;
    assert_eq!(right.status, 200, "{}", right.text());
    settle(&w.app).await;
    assert_eq!(w.status().await["syncStatus"], "SUCCESS");
    let replayed = complete("123456").await;
    assert_eq!(replayed.json()["code"], "AUTH_ATTEMPT_EXPIRED");
}

#[tokio::test]
async fn a_second_factor_without_a_code_is_refused_by_name() {
    let w = World::new(Site {
        code_page: Some("<p>Validez la connexion sur votre téléphone</p>"),
        ..site()
    })
    .await;
    let answer = w.sign_in().await;
    assert_eq!(answer.json()["code"], "MFA_TYPE_UNSUPPORTED");
}

#[tokio::test]
async fn an_empty_list_never_erases_the_loans_and_a_new_member_gets_a_wallet_only() {
    let w = World::new(site()).await;
    w.connect().await;
    w.site().contracts.clear();
    let status = w.sync().await;
    assert_eq!(status["lastSyncError"], "PORTFOLIO_INCOMPLETE", "{status}");
    assert_eq!(status["isActive"], true);
    assert_eq!(w.balance("bienpreter_loans").await, Some(d("1400")));

    let w = World::new(Site::default()).await;
    let status = w.connect().await;
    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");
    assert_eq!(w.balance("bienpreter_loans").await, None);
    assert_eq!(w.balance("bienpreter_wallet").await, Some(Decimal::ZERO));
}

#[tokio::test]
async fn an_account_kept_by_hand_is_left_alone() {
    let w = World::new(site()).await;
    w.connect().await;
    let rows = w.transaction_count().await;
    for external_id in ["bienpreter_loans", "bienpreter_wallet"] {
        super::support::keep_by_hand(&w.app, &w.client, external_id).await;
    }
    let status = w.sync().await;
    assert_eq!(status["syncStatus"], "SUCCESS", "{status}");
    for external_id in ["bienpreter_loans", "bienpreter_wallet"] {
        super::support::assert_left_alone(&w.app, external_id).await;
    }
    assert!(w.transaction_count().await <= rows);
}

#[tokio::test]
async fn disconnecting_keeps_the_accounts_and_reads_never_write_to_the_site() {
    let w = World::new(site()).await;
    w.connect().await;
    let removed = w.client.delete("/api/bienpreter/session").send().await;
    assert_eq!(removed.status, 204, "{}", removed.text());
    assert_eq!(w.status().await["isActive"], false);
    assert_eq!(w.balance("bienpreter_loans").await, Some(d("1400")));
    let requests = std::mem::take(&mut w.site().requests);
    assert!(requests.iter().all(|path| {
        ["/connexion", "/u/tableau-de-bord", "/u/operations"].contains(&path.as_str())
            || path.starts_with("/api/v1/contracts")
    }));
}

/// The stored points of an account, by day.
async fn curve(w: &World, external_id: &str) -> HashMap<String, Decimal> {
    let points: Vec<(chrono::NaiveDate, Decimal)> = picsou::db::query_as(
        "SELECT s.date, s.balance FROM balance_snapshot s JOIN account a ON a.id = s.account_id \
         WHERE a.member_id = $1 AND a.external_account_id = $2",
    )
    .bind(w.member_id)
    .bind(external_id)
    .fetch_all(&w.app.state.db)
    .await
    .unwrap();
    let days = points.into_iter();
    days.map(|(day, value)| (day.to_string(), value)).collect()
}

#[tokio::test]
async fn the_first_import_draws_the_days_before_it() {
    let w = World::new(site()).await;
    w.connect().await;
    let (loans, wallet) = (
        curve(&w, "bienpreter_loans").await,
        curve(&w, "bienpreter_wallet").await,
    );
    let on = |curve: &HashMap<String, Decimal>, day: &str| curve.get(day).copied();
    for (day, lent, cash) in [
        ("2025-10-28", None, None),
        ("2025-10-29", None, Some("500")),
        ("2025-10-31", None, Some("2000")),
        ("2025-11-01", Some("1800"), Some("200")),
        ("2025-12-25", Some("1800"), Some("220")),
        ("2026-01-05", Some("1700"), Some("332.28")),
        ("2026-01-14", Some("1400"), Some("634.78")),
        ("2026-01-15", Some("1400"), Some("634.78")),
    ] {
        assert_eq!(on(&loans, day), lent.map(d), "loans on {day}");
        assert_eq!(on(&wallet, day), cash.map(d), "wallet on {day}");
    }
    // The same operations again draw the same days.
    w.sync().await;
    assert_eq!(curve(&w, "bienpreter_loans").await, loans);
    assert_eq!(curve(&w, "bienpreter_wallet").await, wallet);
}

#[tokio::test]
async fn operations_that_miss_the_balance_draw_no_past_day() {
    let mut site = site();
    site.drift = d("5");
    let w = World::new(site).await;
    w.connect().await;
    assert_eq!(curve(&w, "bienpreter_loans").await.len(), 1);
    assert_eq!(curve(&w, "bienpreter_wallet").await.len(), 1);
}
