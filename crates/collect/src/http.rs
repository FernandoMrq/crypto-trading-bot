//! Transport port plus a `reqwest` adapter with timeout, retries and rate limit.

use std::future::Future;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::{CollectError, Result};

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Returns the response for any HTTP status; `Err` means the request never completed.
pub trait HttpGet {
    fn get(&self, url: &str) -> impl Future<Output = Result<HttpResponse>> + Send;
}

pub struct ReqwestHttp {
    client: reqwest::Client,
    retries: u32,
    backoff: Duration,
    min_interval: Duration,
    last_request: Mutex<Option<Instant>>,
}

impl ReqwestHttp {
    pub fn new() -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| CollectError::Http(e.to_string()))?;
        Ok(Self {
            client,
            retries: 4,
            backoff: Duration::from_millis(500),
            min_interval: Duration::from_millis(100),
            last_request: Mutex::new(None),
        })
    }

    async fn pace(&self) {
        let mut last = self.last_request.lock().await;
        if let Some(at) = *last {
            tokio::time::sleep_until(at + self.min_interval).await;
        }
        *last = Some(Instant::now());
    }

    async fn attempt(&self, url: &str) -> Result<HttpResponse> {
        self.pace().await;
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| CollectError::Http(e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let body = resp
            .bytes()
            .await
            .map_err(|e| CollectError::Http(e.without_url().to_string()))?
            .to_vec();
        Ok(HttpResponse { status, body })
    }
}

fn retryable(status: u16) -> bool {
    status == 429 || status >= 500
}

impl HttpGet for ReqwestHttp {
    async fn get(&self, url: &str) -> Result<HttpResponse> {
        let mut attempt = 0;
        loop {
            let result = self.attempt(url).await;
            let again = match &result {
                Ok(r) => retryable(r.status),
                Err(_) => true,
            };
            if !again || attempt >= self.retries {
                return result;
            }
            tokio::time::sleep(self.backoff * 2u32.pow(attempt)).await;
            attempt += 1;
        }
    }
}
