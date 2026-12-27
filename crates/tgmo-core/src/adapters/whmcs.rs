//! WHMCS listing parser.
//!
//! The M1 implementation targets the public product-block markup used by the
//! sample store: `.tt-single-product` containers with `.qty`, `.price`, and an
//! order-link anchor. Unknown markup is an explicit parse failure, never an
//! empty successful result.

use std::collections::HashSet;

use async_trait::async_trait;
use scraper::{ElementRef, Html, Selector};
use serde_json::{Map, Value};
use url::Url;

use super::{AdapterError, AdapterOutput, ParsedOffer, SourceAdapter};
use crate::{
    domain::StockState,
    http::{FetchedPage, PageFetcher},
};

pub struct WhmcsAdapter;

#[async_trait]
impl SourceAdapter for WhmcsAdapter {
    fn key(&self) -> &'static str {
        "whmcs"
    }

    async fn load(
        &self,
        url: &Url,
        fetcher: &dyn PageFetcher,
    ) -> Result<AdapterOutput, AdapterError> {
        let page = fetcher.fetch(url).await?;
        parse_whmcs_page(&page)
    }
}

pub fn parse_whmcs_page(page: &FetchedPage) -> Result<AdapterOutput, AdapterError> {
    let document = Html::parse_document(&page.body);
    let product_selector = selector(".tt-single-product")?;
    let blocks: Vec<_> = document.select(&product_selector).collect();
    if blocks.is_empty() {
        return Err(AdapterError::Parse(
            "no recognized product blocks found".to_owned(),
        ));
    }

    let name_selector = selector(".tt-product-name h5")?;
    let link_selector = selector("a.btn-order-now")?;
    let qty_selector = selector(".qty")?;
    let price_selector = selector(".price")?;

    let mut offers: Vec<ParsedOffer> = Vec::new();
    let mut warnings = Vec::new();
    let mut seen_ids = HashSet::new();

    for block in blocks {
        let Some(href) = block
            .select(&link_selector)
            .next()
            .and_then(|link| link.value().attr("href"))
        else {
            warnings.push("skipped product block without an order link".to_owned());
            continue;
        };

        let url = match page.final_url.join(href) {
            Ok(url)
                if matches!(url.scheme(), "http" | "https")
                    && url.host_str() == page.final_url.host_str() =>
            {
                url
            }
            Ok(_) => {
                warnings.push(
                    "skipped product block whose order link is not on the merchant host".to_owned(),
                );
                continue;
            }
            Err(_) => {
                warnings.push("skipped product block with an invalid order link".to_owned());
                continue;
            }
        };

        let external_id = product_external_id(block.value().attr("id"), &url);
        let Some(external_id) = external_id else {
            warnings.push("skipped product block without a stable identifier".to_owned());
            continue;
        };

        let name = block
            .select(&name_selector)
            .next()
            .map(normalized_text)
            .unwrap_or_default();
        if name.is_empty() {
            warnings.push(format!("skipped product {external_id} without a name"));
            continue;
        }

        let stock_text = block.select(&qty_selector).next().map(normalized_text);
        let (stock_state, stock_quantity) = match stock_text.as_deref() {
            Some(text) => match first_integer(text) {
                Some(quantity) => (
                    if quantity > 0 {
                        StockState::InStock
                    } else {
                        StockState::OutOfStock
                    },
                    Some(quantity),
                ),
                None => {
                    warnings.push(format!(
                        "product {external_id} has an unparseable stock field"
                    ));
                    (StockState::Unknown, None)
                }
            },
            None => {
                warnings.push(format!("product {external_id} is missing the stock field"));
                (StockState::Unknown, None)
            }
        };

        if !seen_ids.insert(external_id.clone()) {
            if let Some(existing) = offers
                .iter_mut()
                .find(|offer| offer.external_id == external_id)
            {
                // Conflicting or duplicate cards must not be guessed. Keep the
                // offer discoverable but do not let either card drive an event.
                existing.stock_state = StockState::Unknown;
                existing.stock_quantity = None;
            }
            warnings.push(format!(
                "product {external_id} appears more than once; marking stock unknown"
            ));
            continue;
        }

        let mut attributes = Map::new();
        if let Some(price) = block
            .select(&price_selector)
            .next()
            .map(normalized_text)
            .filter(|price| !price.is_empty())
        {
            attributes.insert("price_text".to_owned(), Value::String(price));
        }

        offers.push(ParsedOffer {
            external_id,
            name,
            url,
            stock_state,
            stock_quantity,
            attributes: Value::Object(attributes),
        });
    }

    if offers.is_empty() {
        return Err(AdapterError::Parse(
            "product blocks were found, but none could be normalized".to_owned(),
        ));
    }

    Ok(AdapterOutput { offers, warnings })
}

fn selector(css: &str) -> Result<Selector, AdapterError> {
    Selector::parse(css)
        .map_err(|err| AdapterError::Parse(format!("invalid selector {css}: {err:?}")))
}

fn normalized_text(element: ElementRef<'_>) -> String {
    element
        .text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn product_external_id(block_id: Option<&str>, url: &Url) -> Option<String> {
    if let Some(id) = block_id {
        if let Some(rest) = id.strip_prefix("product") {
            if !rest.is_empty() && rest.chars().all(|character| character.is_ascii_digit()) {
                return Some(rest.to_owned());
            }
        }
    }
    url.path_segments()?
        .rev()
        .find(|segment| !segment.is_empty())
        .map(ToOwned::to_owned)
}

fn first_integer(text: &str) -> Option<i32> {
    let digits: String = text
        .chars()
        .skip_while(|character| !character.is_ascii_digit())
        .take_while(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_page(body: &'static str) -> FetchedPage {
        FetchedPage {
            final_url: Url::parse("https://merchant.example/store/category").unwrap(),
            status: 200,
            content_type: Some("text/html; charset=utf-8".to_owned()),
            body: body.to_owned(),
        }
    }

    #[test]
    fn parses_explicit_stock_and_relative_links() {
        let page = fixture_page(include_str!("../../fixtures/whmcs_listing.html"));
        let output = parse_whmcs_page(&page).unwrap();
        assert_eq!(output.offers.len(), 2);
        assert!(output.warnings.is_empty());
        assert!(!output.is_degraded());

        let tokyo = &output.offers[0];
        assert_eq!(tokyo.external_id, "9001");
        assert_eq!(tokyo.name, "Example VPS Tokyo");
        assert_eq!(tokyo.stock_state, StockState::InStock);
        assert_eq!(tokyo.stock_quantity, Some(2));
        assert_eq!(
            tokyo.url.as_str(),
            "https://merchant.example/store/example/vps-tokyo"
        );
        assert_eq!(tokyo.attributes["price_text"], "$12.50 USD");

        let osaka = &output.offers[1];
        assert_eq!(osaka.stock_state, StockState::OutOfStock);
        assert_eq!(osaka.stock_quantity, Some(0));
    }

    #[test]
    fn missing_stock_field_is_unknown_not_out_of_stock() {
        let page = fixture_page(include_str!("../../fixtures/whmcs_missing_stock.html"));
        let output = parse_whmcs_page(&page).unwrap();
        assert_eq!(output.offers.len(), 1);
        assert_eq!(output.offers[0].stock_state, StockState::Unknown);
        assert_eq!(output.offers[0].stock_quantity, None);
        assert!(output.is_degraded());
        assert!(
            output
                .warnings
                .iter()
                .any(|warning| warning.contains("missing the stock field"))
        );
    }

    #[test]
    fn unrecognized_markup_is_a_parse_error_not_an_empty_success() {
        let page = fixture_page(include_str!("../../fixtures/whmcs_unrecognized.html"));
        let error = parse_whmcs_page(&page).unwrap_err();
        assert!(matches!(error, AdapterError::Parse(_)));
        assert!(error.to_string().contains("no recognized product blocks"));
    }

    #[test]
    fn challenge_markup_does_not_parse_as_products() {
        let page = fixture_page(include_str!("../../fixtures/cloudflare_challenge.html"));
        assert!(matches!(
            parse_whmcs_page(&page),
            Err(AdapterError::Parse(_))
        ));
    }

    #[test]
    fn quantity_parser_does_not_invent_missing_numbers() {
        assert_eq!(first_integer("0 available"), Some(0));
        assert_eq!(first_integer("12 available"), Some(12));
        assert_eq!(first_integer("unknown"), None);
        assert_eq!(first_integer("Out of stock"), None);
    }

    #[tokio::test]
    #[ignore = "live network smoke test; run manually before claiming a site still works"]
    async fn live_sample_store_page_still_parses() {
        use crate::config::FetchConfig;
        use crate::http::HttpFetcher;

        let fetcher = HttpFetcher::new(FetchConfig {
            timeout_seconds: 20,
            domain_interval_ms: 0,
            ..FetchConfig::default()
        })
        .unwrap();
        let url = Url::parse("https://cloud.boil.network/store/taiwan-home-broadband").unwrap();
        let output = WhmcsAdapter
            .load(&url, &fetcher)
            .await
            .expect("live sample store page should remain parseable");
        assert!(
            output.offers.len() >= 2,
            "expected product cards from live page, got {}",
            output.offers.len()
        );
        assert!(
            output.warnings.is_empty(),
            "live page produced warnings: {:?}",
            output.warnings
        );
    }
}
