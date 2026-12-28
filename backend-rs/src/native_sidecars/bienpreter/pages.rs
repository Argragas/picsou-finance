//! What the Bienprêter pages say: the sign-in forms, the wallet balance and the operations table.

use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::{Captures, Regex};
use rust_decimal::Decimal;
use serde_json::Value;

use super::Operation;
use crate::native_sidecars::common::{html_text, unescape_html};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

static FORM: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<form\b([^>]*)>(.*?)</form>"));
static INPUT: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<input\b([^>]*)>"));
static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"([\w:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#));
static SCRIPT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?s)<script\b.*?</script>|<style\b.*?</style>"));
static PROPS: LazyLock<Regex> =
    LazyLock::new(|| re(r#"data-svelte-props-value=(?:"([^"]*)"|'([^']*)')"#));
static TBODY: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<tbody\b[^>]*>(.*?)</tbody>"));
static ROW: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<tr\b[^>]*>(.*?)</tr>"));
static CELL: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)<t[dh]\b[^>]*>(.*?)</t[dh]>"));
static PROJECT: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?s)<a\b[^>]*href="/projets/(\d+)[^"]*"[^>]*>(.*?)</a>"#));
static CONTRACT: LazyLock<Regex> = LazyLock::new(|| re(r#"href="/u/mes-prets/(\d+)"#));
static TOTAL: LazyLock<Regex> =
    LazyLock::new(|| re(r"(\d{1,3}(?: \d{3})+|\d+) résultats? au total"));
static AMOUNT: LazyLock<Regex> = LazyLock::new(|| re(r"^[-+]?\d+(?:\.\d{1,2})?$"));

const NO_OPERATION: &str = "Aucune opération";

/// An attribute's value: the group between double quotes, or the next one, between single quotes.
fn quoted<'a>(captures: &Captures<'a>, group: usize) -> &'a str {
    captures
        .get(group)
        .or_else(|| captures.get(group + 1))
        .map_or("", |m| m.as_str())
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    ATTRIBUTE
        .captures_iter(tag)
        .find(|c| c[1].eq_ignore_ascii_case(name))
        .map(|c| unescape_html(quoted(&c, 2)))
}

/// A form as it was served: where it posts, the hidden fields to send back, and the others.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Form {
    /// Empty when the form posts to its own page.
    pub action: String,
    pub hidden: Vec<(String, String)>,
    /// Name and type.
    pub visible: Vec<(String, String)>,
}

/// The first form of the page that `wanted` accepts.
pub(super) fn find_form(html: &str, wanted: impl Fn(&Form) -> bool) -> Option<Form> {
    FORM.captures_iter(html)
        .map(|form| {
            let (mut hidden, mut visible) = (Vec::new(), Vec::new());
            for input in INPUT.captures_iter(&form[2]) {
                let Some(name) = attribute(&input[1], "name") else {
                    continue;
                };
                let kind = attribute(&input[1], "type").unwrap_or_else(|| "text".to_owned());
                if kind == "hidden" {
                    let value = attribute(&input[1], "value").unwrap_or_default();
                    hidden.push((name, value));
                } else {
                    visible.push((name, kind));
                }
            }
            Form {
                action: attribute(&form[1], "action").unwrap_or_default(),
                hidden,
                visible,
            }
        })
        .find(wanted)
}

/// The page's visible text in lower case, for the few words the sign-in is judged on.
pub(super) fn visible_text(html: &str) -> String {
    html_text(&SCRIPT.replace_all(html, " ")).to_lowercase()
}

/// The wallet balance every signed-in page carries in its header's properties.
pub(super) fn wallet_balance(html: &str) -> Option<Decimal> {
    PROPS.captures_iter(html).find_map(|c| {
        let props: Value = serde_json::from_str(&unescape_html(quoted(&c, 1))).ok()?;
        match props.pointer("/user/lastBalanceAmount")? {
            // An account that never moved money.
            Value::Null => Some(Decimal::ZERO),
            amount => serde_json::from_value::<Decimal>(amount.clone())
                .ok()
                .map(|d| d.round_dp(2)),
        }
    })
}

/// `1 234,56 €`, whatever its spaces and minus sign.
fn amount(text: &str) -> Option<Decimal> {
    let plain: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '€')
        .map(|c| match c {
            '\u{2212}' => '-',
            ',' => '.',
            other => other,
        })
        .collect();
    AMOUNT.is_match(&plain).then(|| plain.parse().ok())?
}

/// The sum of the amounts `text` gives after `label`, None when it gives none.
fn labelled(text: &str, label: &str) -> Option<Decimal> {
    text.split(label)
        .skip(1)
        .map(|rest| {
            rest.trim_start_matches([' ', ':'])
                .split_once('€')
                .and_then(|(value, _)| amount(value))
        })
        .try_fold(None, |sum: Option<Decimal>, value| {
            value.map(|v| Some(sum.unwrap_or_default() + v))
        })?
}

/// How many operations the list says it holds in all, on every page.
pub(super) fn operation_total(html: &str) -> Option<usize> {
    let text = html_text(&SCRIPT.replace_all(html, " "));
    match TOTAL.captures(&text) {
        Some(c) => c[1].replace(' ', "").parse().ok(),
        None => text.contains(NO_OPERATION).then_some(0),
    }
}

/// The operations of one page, None when a row cannot be read.
pub(super) fn operations(html: &str) -> Option<Vec<Operation>> {
    TBODY
        .captures_iter(html)
        .flat_map(|body| {
            ROW.captures_iter(body.get(1).map_or("", |m| m.as_str()))
                .map(|row| row.get(1).map_or("", |m| m.as_str()))
        })
        .filter(|row| !html_text(row).contains(NO_OPERATION))
        .map(operation)
        .collect()
}

fn operation(row: &str) -> Option<Operation> {
    let cells: Vec<&str> = CELL
        .captures_iter(row)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();
    // The last cell is an indicative balance: it does not follow the rows' order, so it is unused.
    let [label, about, date, value, _] = cells[..] else {
        return None;
    };
    let label = html_text(label);
    let text = html_text(about);
    let mut projects: Vec<(u64, String)> = Vec::new();
    for c in PROJECT.captures_iter(about) {
        projects.push((c[1].parse().ok()?, html_text(&c[2])));
    }
    Some(Operation {
        date: NaiveDate::parse_from_str(&html_text(date), "%d/%m/%y").ok()?,
        about: if projects.is_empty() {
            text.clone()
        } else {
            let names: Vec<&str> = projects.iter().map(|(_, name)| name.as_str()).collect();
            names.join(", ")
        },
        projects: projects.into_iter().map(|(id, _)| id).collect(),
        contract: CONTRACT.captures(about).and_then(|c| c[1].parse().ok()),
        amount_eur: amount(&html_text(value))?,
        capital_eur: labelled(&text, "Capital remboursé"),
        interest_eur: labelled(&text, "Intérêts remboursés"),
        tax_eur: labelled(&text, "Prélèvements fiscaux et sociaux"),
        label: (!label.is_empty()).then_some(label)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(value: &str) -> Decimal {
        value.parse().unwrap()
    }

    #[test]
    fn amounts_are_read_whatever_their_spaces_and_minus_sign() {
        for (text, expected) in [
            ("1\u{a0}234,50\u{a0}€", "1234.50"),
            ("-1\u{202f}000 €", "-1000"),
            ("\u{2212}20,5 €", "-20.5"),
        ] {
            assert_eq!(amount(text), Some(d(expected)), "{text}");
        }
        for text in ["", "€", "n/a", "1,234,5 €"] {
            assert_eq!(amount(text), None, "{text}");
        }
    }

    #[test]
    fn attributes_are_read_between_either_quotes() {
        let props = "{&quot;user&quot;:{&quot;lastBalanceAmount&quot;:12.5}}";
        for quote in ['"', '\''] {
            let html = format!("<div data-svelte-props-value={quote}{props}{quote}></div>");
            assert_eq!(wallet_balance(&html), Some(d("12.5")), "{quote}");
            let tag = format!("name={quote}l&#039;e-mail{quote}");
            assert_eq!(
                attribute(&tag, "name").as_deref(),
                Some("l'e-mail"),
                "{quote}"
            );
        }
    }

    #[test]
    fn a_row_of_two_projects_adds_their_parts() {
        let about = "<p><a href=\"/projets/11\">Projet Alpha</a></p>\
            <div>Capital remboursé : <span>100,00&nbsp;€</span></div>\
            <div>Intérêts remboursés : <span>2,00&nbsp;€</span></div>\
            <p><a href=\"/projets/12\">Projet B&eacute;ta</a></p>\
            <div>Intérêts remboursés : <span>3,00&nbsp;€</span></div>";
        let html = format!(
            "<table><tbody><tr><td> <p>Remboursement mensuel</p></td><td>{about}</td>\
             <td>05/01/26</td><td>105,00&nbsp;€</td><td>-</td></tr></tbody></table>"
        );
        assert_eq!(
            operations(&html),
            Some(vec![Operation {
                date: "2026-01-05".parse().unwrap(),
                label: "Remboursement mensuel".to_owned(),
                about: "Projet Alpha, Projet Béta".to_owned(),
                projects: vec![11, 12],
                contract: None,
                amount_eur: d("105.00"),
                capital_eur: Some(d("100.00")),
                interest_eur: Some(d("5.00")),
                tax_eur: None,
            }])
        );
        assert_eq!(operations(&html.replace("05/01/26", "hier")), None);
        assert_eq!(operations(&html.replace("105,00&nbsp;€", "?")), None);
    }

    #[test]
    fn the_total_is_read_and_an_empty_list_holds_none() {
        assert_eq!(operation_total("<b>12</b>\n résultats au total"), Some(12));
        assert_eq!(operation_total("1&nbsp;204 résultats au total"), Some(1204));
        let empty = "<tbody><tr><td>Aucune opération pour le moment</td></tr></tbody>";
        assert_eq!(operation_total(empty), Some(0));
        assert_eq!(operations(empty), Some(vec![]));
        assert_eq!(operation_total("<p>autre page</p>"), None);
    }
}
