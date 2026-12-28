//! Bienprêter (crowdlending), served in-process only: there is no Python sidecar.
//!
//! The site (www.bienpreter.com) is a Symfony application without a captcha: a login form, a JSON
//! API behind the session cookie for the loans, and HTML pages for the wallet.
//! - `GET /health`
//! - `POST /initiate` (`{email, password}`) → `{mfaRequired: false, sessionState}`, or
//!   `{processId, mfaRequired: true, mfaType: "CODE"}`
//! - `POST /complete` (`{processId, code}`) → `{sessionState}`
//! - `POST /portfolio` (`{sessionState}`) → `{sessionState, walletEur, contracts, operations}`
//!
//! The form's hidden tokens are sent back as served. "Rester connecté" is ticked, so the cookies
//! can outlive the 24 hours of the PHP session. The code page was never seen: its form is read as
//! served rather than guessed.
//!
//! Neither a credential, a code, a cookie, an upstream URL nor an amount is ever logged.

mod pages;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, NaiveDate};
use futures::{StreamExt, TryStreamExt, stream};
use http::header::{LOCATION, ORIGIN, REFERER};
use http::{Method, StatusCode};
use rust_decimal::Decimal;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use self::pages::Form;
use super::common::{
    MAX_RESPONSE_BYTES, MemoryCookieJar, PendingStore, build_http_client, normalize_base_url,
    read_capped_text, same_origin_url,
};
use super::{NativeError, NativeSidecar, method_not_allowed, not_found};
use crate::clock::Clock;

pub const DEFAULT_BASE_URL: &str = "https://www.bienpreter.com";
const LOGIN_PATH: &str = "/connexion";
const CODE_PATH: &str = "/2fa";
const HOME_PATH: &str = "/u/tableau-de-bord";
const OPERATIONS_PATH: &str = "/u/operations?selected-tab=1";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PENDING_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING: usize = 16;
const MAX_REDIRECTS: usize = 5;
/// Requests in flight at once: a read makes one per contract and one per ten operations.
const PARALLEL: usize = 4;
const PAGE_SIZE: usize = 200;
/// shortcut: every operation is read again on each sync, ten a page; past this many pages none is
/// imported. Read only the new ones if an account ever gets there.
const MAX_OPERATION_PAGES: usize = 500;
/// The site's words for a contract that lent nothing: "Prêt refusé" and "Prêt rétracté".
const VOID_STATUSES: [i64; 2] = [4, 6];
/// Far above any contract, and within every amount column.
const AMOUNT_LIMIT: Decimal = Decimal::from_parts(1_000_000_000, 0, 0, false, 0);

/// What `/portfolio` answers beside the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Portfolio {
    pub wallet_eur: Decimal,
    pub contracts: Vec<Contract>,
    /// Every wallet operation since the account opened; None when a page could not be read, or
    /// when they do not add up to the balance (one was booked between two pages).
    pub operations: Option<Vec<Operation>>,
}

/// One loan contract; a member can hold several on one project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Contract {
    pub id: u64,
    pub project: String,
    pub rate_percent: Option<Decimal>,
    pub signed_on: NaiveDate,
    pub amount_eur: Decimal,
    pub capital_left_eur: Decimal,
    /// In date order.
    pub dues: Vec<Due>,
}

/// An instalment, gross of tax but `net_interest_eur`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Due {
    pub date: NaiveDate,
    pub paid: bool,
    pub capital_eur: Decimal,
    pub interest_eur: Decimal,
    pub net_interest_eur: Option<Decimal>,
}

/// A line of the wallet; the site gives it no id and dates it to the day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Operation {
    pub date: NaiveDate,
    pub label: String,
    /// The projects' names, or what the site writes when the line has no project.
    pub about: String,
    pub projects: Vec<u64>,
    pub contract: Option<u64>,
    pub amount_eur: Decimal,
    /// What a repayment is made of, when the line says so.
    pub capital_eur: Option<Decimal>,
    pub interest_eur: Option<Decimal>,
    pub tax_eur: Option<Decimal>,
}

fn failure(status: StatusCode, code: &str) -> NativeError {
    NativeError::new(status, code)
}

fn format_changed(what: &str) -> NativeError {
    tracing::warn!("Bienprêter answered in an unknown form ({what})");
    failure(StatusCode::BAD_GATEWAY, "UPSTREAM_FORMAT_CHANGED")
}

fn incomplete(what: &str) -> NativeError {
    tracing::warn!("Bienprêter returned an incomplete list ({what})");
    failure(StatusCode::BAD_GATEWAY, "PORTFOLIO_INCOMPLETE")
}

fn expired() -> NativeError {
    failure(StatusCode::UNAUTHORIZED, "SESSION_EXPIRED")
}

fn unavailable() -> NativeError {
    failure(StatusCode::BAD_GATEWAY, "UPSTREAM_UNAVAILABLE")
}

fn invalid_request() -> NativeError {
    failure(StatusCode::BAD_REQUEST, "INVALID_DATA")
}

fn parse_body<T: DeserializeOwned>(body: Value) -> Result<T, NativeError> {
    serde_json::from_value(body).map_err(|_| invalid_request())
}

/// An answer once its redirects were followed.
struct Page {
    status: StatusCode,
    url: Url,
    text: String,
}

impl Page {
    fn is_at(&self, path: &str) -> bool {
        self.url.path().trim_end_matches('/') == path
    }

    fn is_signed_in(&self) -> bool {
        self.status == StatusCode::OK && self.url.path().starts_with("/u/")
    }
}

/// The site, and one member's cookies on it.
struct Browser {
    base: Url,
    client: reqwest::Client,
    jar: Arc<MemoryCookieJar>,
}

impl Browser {
    fn new(base: &Url) -> Result<Self, NativeError> {
        let jar = MemoryCookieJar::new();
        let client = build_http_client(
            jar.clone(),
            USER_AGENT,
            REQUEST_TIMEOUT,
            &[("Accept-Language", "fr-FR,fr;q=0.9")],
        )?;
        Ok(Self {
            base: base.clone(),
            client,
            jar,
        })
    }

    async fn get(&self, path: &str) -> Result<Page, NativeError> {
        let url = self.base.join(path).map_err(|_| unavailable())?;
        self.follow(self.client.get(url.clone()), url).await
    }

    /// Posts `form` from `page`, the address that served it.
    async fn submit(
        &self,
        page: &Url,
        form: &Form,
        fields: &[(String, String)],
    ) -> Result<Page, NativeError> {
        let url = same_origin_url(&self.base, page, &form.action).ok_or_else(unavailable)?;
        let request = self
            .client
            .post(url.clone())
            .header(ORIGIN, self.base.origin().ascii_serialization())
            .header(REFERER, page.as_str())
            .form(&[&form.hidden[..], fields].concat());
        self.follow(request, url).await
    }

    /// Sends the request, then follows its redirects on the same origin only: the cookies and
    /// what was typed go nowhere else.
    async fn follow(
        &self,
        request: reqwest::RequestBuilder,
        mut url: Url,
    ) -> Result<Page, NativeError> {
        let mut request = request;
        for _ in 0..=MAX_REDIRECTS {
            let response = request.send().await.map_err(|e| {
                tracing::warn!("Bienprêter upstream HTTP call failed");
                NativeError::request_failed(&e)
            })?;
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                return Err(failure(status, "RATE_LIMITED"));
            }
            if status.is_server_error() {
                return Err(NativeError::unavailable(status, response.headers()));
            }
            if status.is_redirection()
                && let Some(location) = response.headers().get(LOCATION)
            {
                url = location
                    .to_str()
                    .ok()
                    .and_then(|target| same_origin_url(&self.base, &url, target))
                    .ok_or_else(unavailable)?;
                request = self.client.get(url.clone());
                continue;
            }
            let text = read_capped_text(response, MAX_RESPONSE_BYTES)
                .await
                .map_err(|_| unavailable())?;
            return Ok(Page { status, url, text });
        }
        Err(unavailable())
    }

    async fn api<T: DeserializeOwned>(&self, path: &str) -> Result<T, NativeError> {
        let page = self.get(path).await?;
        if matches!(
            page.status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) || page.is_at(LOGIN_PATH)
        {
            return Err(expired());
        }
        // The decoder's error may quote the payload: it is not logged.
        serde_json::from_str(&page.text)
            .ok()
            .filter(|_| page.status == StatusCode::OK)
            .ok_or_else(|| format_changed("API"))
    }
}

// ─── The API's own shapes ───────────────────────────────────────────────────

#[derive(Deserialize)]
struct List<T> {
    total: usize,
    results: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiContract {
    id: u64,
    project: ApiProject,
    amount: Decimal,
    created_at: DateTime<FixedOffset>,
    capital_amount_left: Decimal,
    final_refund_rate: Option<Decimal>,
}

#[derive(Deserialize)]
struct ApiProject {
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiDue {
    /// Paris midnight, offset included: its own day is the due's.
    date: DateTime<FixedOffset>,
    status: String,
    capital_amount: Option<Decimal>,
    interest_amount: Option<Decimal>,
    interest_amount_net: Option<Decimal>,
}

#[derive(Deserialize)]
struct ApiDetail {
    status: ApiStatus,
}

#[derive(Deserialize)]
struct ApiStatus {
    status: i64,
}

/// An amount to the cent: the API writes binary floats.
fn cents(value: Decimal) -> Result<Decimal, NativeError> {
    let value = value.round_dp(2);
    if value.abs() >= AMOUNT_LIMIT {
        return Err(format_changed("amount"));
    }
    Ok(value)
}

async fn read_contracts(browser: &Browser) -> Result<Vec<Contract>, NativeError> {
    let mut listed: Vec<ApiContract> = Vec::new();
    for page in 1.. {
        let list: List<ApiContract> = browser
            .api(&format!("/api/v1/contracts?limit={PAGE_SIZE}&page={page}"))
            .await?;
        let empty = list.results.is_empty();
        listed.extend(list.results);
        if listed.len() == list.total {
            break;
        }
        if empty || listed.len() > list.total {
            return Err(incomplete("contracts"));
        }
    }
    let contracts: Vec<Option<Contract>> = stream::iter(listed)
        .map(|contract| read_contract(browser, contract))
        .buffered(PARALLEL)
        .try_collect()
        .await?;
    Ok(contracts.into_iter().flatten().collect())
}

/// The contract and its schedule, None for one that lent nothing.
async fn read_contract(
    browser: &Browser,
    contract: ApiContract,
) -> Result<Option<Contract>, NativeError> {
    let path = format!("/api/v1/contracts/{}", contract.id);
    let list: List<ApiDue> = browser
        .api(&format!(
            "{path}?group=v1.contracts.dues&page=1&limit={PAGE_SIZE}&orderBy=time&regroupBy="
        ))
        .await?;
    if list.results.len() != list.total {
        return Err(incomplete("dues"));
    }
    if list.results.is_empty() {
        // Only the contract's own page tells a refused loan from one whose schedule is to come.
        let detail: ApiDetail = browser.api(&path).await?;
        if VOID_STATUSES.contains(&detail.status.status) {
            return Ok(None);
        }
    }
    let mut dues = Vec::with_capacity(list.results.len());
    for due in list.results {
        dues.push(Due {
            date: due.date.date_naive(),
            paid: due.status == "Versée",
            capital_eur: cents(due.capital_amount.unwrap_or_default())?,
            interest_eur: cents(due.interest_amount.unwrap_or_default())?,
            net_interest_eur: due.interest_amount_net.map(cents).transpose()?,
        });
    }
    dues.sort_by_key(|due| due.date);
    Ok(Some(Contract {
        id: contract.id,
        project: contract.project.title,
        rate_percent: contract.final_refund_rate.map(cents).transpose()?,
        signed_on: contract.created_at.date_naive(),
        amount_eur: cents(contract.amount)?,
        capital_left_eur: cents(contract.capital_amount_left)?,
        dues,
    }))
}

/// Every operation, or None with a warning when they cannot be trusted: the loans and the balance
/// are still imported.
async fn read_operations(
    browser: &Browser,
    balance: Decimal,
) -> Result<Option<Vec<Operation>>, NativeError> {
    let page = |number: usize| async move {
        let page = browser
            .get(&format!("{OPERATIONS_PATH}&page={number}"))
            .await?;
        if !page.is_signed_in() {
            return Err(expired());
        }
        Ok(page.text)
    };
    let first = page(1).await?;
    let (Some(total), Some(mut operations)) =
        (pages::operation_total(&first), pages::operations(&first))
    else {
        tracing::warn!("Bienprêter operations could not be read: none imported");
        return Ok(None);
    };
    let last_page = total.div_ceil(operations.len().max(1));
    if last_page > MAX_OPERATION_PAGES {
        tracing::warn!("Bienprêter lists too many operations: none imported");
        return Ok(None);
    }
    let others: Vec<String> = stream::iter(2..=last_page)
        .map(page)
        .buffered(PARALLEL)
        .try_collect()
        .await?;
    for html in others {
        let Some(more) = pages::operations(&html) else {
            tracing::warn!("Bienprêter operations could not be read: none imported");
            return Ok(None);
        };
        operations.extend(more);
    }
    let sum: Decimal = operations.iter().map(|o| o.amount_eur).sum();
    if operations.len() != total || sum != balance {
        tracing::warn!("Bienprêter operations do not add up to the balance: none imported");
        return Ok(None);
    }
    Ok(Some(operations))
}

// ─── Sidecar ────────────────────────────────────────────────────────────────

/// A login waiting for its code, on the page that asked for it.
struct PendingLogin {
    browser: Browser,
    page: Url,
    form: Form,
    code_field: String,
}

/// In-process Bienprêter connector, registered as `bienpreter-auth`.
pub struct NativeBienpreter {
    base: Url,
    pending: PendingStore<PendingLogin>,
}

impl NativeBienpreter {
    pub fn with_base_url(base_url: &str) -> Self {
        Self::with_base_url_and_clock(base_url, Arc::new(crate::clock::SystemClock))
    }

    pub fn with_base_url_and_clock(base_url: &str, clock: Arc<dyn Clock>) -> Self {
        Self {
            base: Url::parse(&normalize_base_url(base_url)).expect("valid Bienprêter base URL"),
            pending: PendingStore::with_clock(PENDING_TTL, Some(MAX_PENDING), clock),
        }
    }

    async fn initiate(&self, body: Value) -> Result<Value, NativeError> {
        #[derive(Deserialize)]
        struct Request {
            email: String,
            password: String,
        }
        let request: Request = parse_body(body)?;
        let browser = Browser::new(&self.base)?;
        let page = browser.get(LOGIN_PATH).await?;
        let form = pages::find_form(&page.text, |form| {
            form.visible.iter().any(|(_, kind)| kind == "password")
        })
        .ok_or_else(|| format_changed("sign-in page"))?;
        let fields = [
            ("user_login[email]", request.email.trim()),
            ("user_login[password]", &request.password),
            ("user_login[remember_me]", "1"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let answer = browser.submit(&page.url, &form, &fields).await?;
        if answer.url.path().starts_with(CODE_PATH) {
            return self.wait_for_code(browser, answer).await;
        }
        if answer.is_at(LOGIN_PATH) {
            return Err(refusal(&answer.text));
        }
        let session = open_session(&browser).await?;
        Ok(json!({ "mfaRequired": false, "sessionState": session }))
    }

    async fn wait_for_code(&self, browser: Browser, page: Page) -> Result<Value, NativeError> {
        let (form, code_field) = code_form(&page.text).ok_or_else(|| {
            tracing::warn!("Bienprêter asked for a second factor other than a code");
            failure(StatusCode::CONFLICT, "MFA_TYPE_UNSUPPORTED")
        })?;
        let process_id = uuid::Uuid::new_v4().to_string();
        let login = PendingLogin {
            browser,
            page: page.url,
            form,
            code_field,
        };
        self.pending
            .put_or_err(process_id.clone(), login, "UPSTREAM_UNAVAILABLE")
            .await?;
        Ok(json!({ "processId": process_id, "mfaRequired": true, "mfaType": "CODE" }))
    }

    async fn complete(&self, body: Value) -> Result<Value, NativeError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            process_id: String,
            code: String,
        }
        let request: Request = parse_body(body)?;
        let mut lease = self
            .pending
            .take_lease(&request.process_id)
            .await
            .ok_or_else(|| failure(StatusCode::GONE, "AUTH_ATTEMPT_EXPIRED"))?;
        let login = &mut lease.value;
        let mut fields = vec![(login.code_field.clone(), request.code.trim().to_owned())];
        // "Trust this device", so that a later sign-in needs no code.
        fields.extend(
            login
                .form
                .visible
                .iter()
                .filter(|(name, kind)| kind == "checkbox" && name.contains("trusted"))
                .map(|(name, _)| (name.clone(), "1".to_owned())),
        );
        let answer = login
            .browser
            .submit(&login.page, &login.form, &fields)
            .await?;
        if answer.url.path().starts_with(CODE_PATH) {
            // Refused: the page may carry new tokens for the next try.
            if let Some((form, code_field)) = code_form(&answer.text) {
                login.page = answer.url;
                login.form = form;
                login.code_field = code_field;
            }
            self.pending
                .repark_or_err(request.process_id, lease, "UPSTREAM_UNAVAILABLE")
                .await?;
            return Err(failure(StatusCode::BAD_REQUEST, "INVALID_OTP"));
        }
        if answer.is_at(LOGIN_PATH) {
            return Err(failure(StatusCode::GONE, "AUTH_ATTEMPT_EXPIRED"));
        }
        Ok(json!({ "sessionState": open_session(&login.browser).await? }))
    }

    async fn portfolio(&self, body: Value) -> Result<Value, NativeError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            session_state: String,
        }
        let request: Request = parse_body(body)?;
        let browser = Browser::new(&self.base)?;
        browser
            .jar
            .restore_json(&request.session_state, "INVALID_SESSION_STATE")?;
        let read = read_portfolio(&browser).await;
        let session = browser.jar.serialize_json();
        match read {
            Ok(portfolio) => {
                let mut answer = serde_json::to_value(portfolio).expect("a portfolio serializes");
                answer["sessionState"] = json!(session);
                Ok(answer)
            }
            // The site may have replaced the cookies before the read failed: they are kept, else
            // the next sync would come with cookies it has retired.
            Err(e) if session != request.session_state && e.detail != "SESSION_EXPIRED" => {
                Ok(json!({ "sessionState": session, "collectionError": e.detail }))
            }
            Err(e) => Err(e),
        }
    }
}

async fn read_portfolio(browser: &Browser) -> Result<Portfolio, NativeError> {
    // A page first: it lets the "stay signed in" cookie open a new session before the API, which
    // only answers 403, is asked for anything.
    let home = browser.get(HOME_PATH).await?;
    if home.is_at(LOGIN_PATH) || home.url.path().starts_with(CODE_PATH) {
        return Err(expired());
    }
    let wallet_eur = Some(&home)
        .filter(|page| page.is_signed_in())
        .and_then(|page| pages::wallet_balance(&page.text))
        .ok_or_else(|| format_changed("wallet balance"))?;
    Ok(Portfolio {
        wallet_eur,
        contracts: read_contracts(browser).await?,
        operations: read_operations(browser, wallet_eur).await?,
    })
}

/// The cookies of a sign-in, once a signed-in page answered with them.
async fn open_session(browser: &Browser) -> Result<String, NativeError> {
    if browser.get(HOME_PATH).await?.is_signed_in() {
        Ok(browser.jar.serialize_json())
    } else {
        Err(format_changed("signed-in page"))
    }
}

/// The form of the code page and the field the code goes in, when it has exactly one to type in.
fn code_form(html: &str) -> Option<(Form, String)> {
    let typed = |form: &Form| -> Vec<String> {
        form.visible
            .iter()
            .filter(|(_, kind)| matches!(kind.as_str(), "text" | "number" | "tel"))
            .map(|(name, _)| name.clone())
            .collect()
    };
    let form = pages::find_form(html, |form| typed(form).len() == 1)?;
    let field = typed(&form).pop()?;
    Some((form, field))
}

/// Why the site came back to its sign-in page.
fn refusal(html: &str) -> NativeError {
    let text = pages::visible_text(html);
    if text.contains("csrf") {
        return format_changed("sign-in tokens");
    }
    if text.contains("tentatives") {
        return failure(StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED");
    }
    failure(StatusCode::UNAUTHORIZED, "INVALID_CREDENTIALS")
}

#[async_trait]
impl NativeSidecar for NativeBienpreter {
    async fn call(&self, method: Method, path: &str, body: Value) -> Result<Value, NativeError> {
        match (&method, path) {
            (&Method::GET, "/health") => Ok(json!({ "status": "ok" })),
            (&Method::POST, "/initiate") => self.initiate(body).await,
            (&Method::POST, "/complete") => self.complete(body).await,
            (&Method::POST, "/portfolio") => self.portfolio(body).await,
            (_, "/health" | "/initiate" | "/complete" | "/portfolio") => {
                let (status, detail) = method_not_allowed(&method);
                Err(NativeError::new(status, detail))
            }
            _ => {
                let (status, detail) = not_found();
                Err(NativeError::new(status, detail))
            }
        }
    }
}
