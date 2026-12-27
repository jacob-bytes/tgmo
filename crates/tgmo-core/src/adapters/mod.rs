//! Source adapters normalize merchant pages or APIs into offers. Adapters do
//! not know about subscriptions, Telegram, or delivery state.

use std::{collections::HashMap, sync::Arc};

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;
use url::Url;

use crate::{
    domain::StockState,
    http::{FetchError, PageFetcher},
};

pub mod whmcs;

#[derive(Debug, Clone)]
pub struct ParsedOffer {
    pub external_id: String,
    pub name: String,
    pub url: Url,
    pub stock_state: StockState,
    pub stock_quantity: Option<i32>,
    pub attributes: Value,
}

#[derive(Debug, Clone, Default)]
pub struct AdapterOutput {
    pub offers: Vec<ParsedOffer>,
    pub warnings: Vec<String>,
}

impl AdapterOutput {
    pub fn has_unknown_stock(&self) -> bool {
        self.offers
            .iter()
            .any(|offer| offer.stock_state == StockState::Unknown)
    }

    pub fn is_degraded(&self) -> bool {
        self.has_unknown_stock() || !self.warnings.is_empty()
    }
}

#[derive(Debug, Error)]
pub enum AdapterError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("adapter could not parse source page: {0}")]
    Parse(String),
}

#[async_trait]
pub trait SourceAdapter: Send + Sync {
    fn key(&self) -> &'static str;

    /// Fetch and normalize a source. Implementations must distinguish an
    /// explicit stock value from an unparseable one.
    async fn load(
        &self,
        url: &Url,
        fetcher: &dyn PageFetcher,
    ) -> Result<AdapterOutput, AdapterError>;
}

#[derive(Clone)]
pub struct AdapterRegistry {
    adapters: HashMap<&'static str, Arc<dyn SourceAdapter>>,
}

impl AdapterRegistry {
    pub fn builtin() -> Self {
        let mut registry = Self {
            adapters: HashMap::new(),
        };
        registry.register(Arc::new(whmcs::WhmcsAdapter));
        registry
    }

    pub fn register(&mut self, adapter: Arc<dyn SourceAdapter>) {
        self.adapters.insert(adapter.key(), adapter);
    }

    pub fn get(&self, key: &str) -> Option<Arc<dyn SourceAdapter>> {
        self.adapters.get(key).cloned()
    }

    pub fn is_supported(&self, key: &str) -> bool {
        self.adapters.contains_key(key)
    }
}
