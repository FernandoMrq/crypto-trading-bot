//! Transport ports plus a `reqwest` adapter with timeout, retries and rate limit.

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

/// Same contract as [`HttpGet`] for a JSON body, used by JSON-RPC.
pub trait HttpPost {
    fn post_json(
        &self,
        url: &str,
        body: &[u8],
    ) -> impl Future<Output = Result<HttpResponse>> + Send;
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

    /// Per-request pacing is global to this client; JSON-RPC paces per endpoint itself.
    pub fn with_min_interval(mut self, min_interval: Duration) -> Self {
        self.min_interval = min_interval;
        self
    }

    pub fn with_retries(mut self, retries: u32) -> Self {
        self.retries = retries;
        self
    }

    async fn pace(&self) {
        let mut last = self.last_request.lock().await;
        if let Some(at) = *last {
            tokio::time::sleep_until(at + self.min_interval).await;
        }
        *last = Some(Instant::now());
    }

    async fn attempt(&self, request: reqwest::RequestBuilder) -> Result<HttpResponse> {
        self.pace().await;
        let resp = request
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

    async fn send(&self, build: impl Fn() -> reqwest::RequestBuilder) -> Result<HttpResponse> {
        let mut attempt = 0;
        loop {
            let result = self.attempt(build()).await;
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

fn retryable(status: u16) -> bool {
    status == 429 || status >= 500
}

impl HttpGet for ReqwestHttp {
    async fn get(&self, url: &str) -> Result<HttpResponse> {
        self.send(|| self.client.get(url)).await
    }
}

impl HttpPost for ReqwestHttp {
    async fn post_json(&self, url: &str, body: &[u8]) -> Result<HttpResponse> {
        self.send(|| {
            self.client
                .post(url)
                .header("content-type", "application/json")
                .body(body.to_vec())
        })
        .await
    }
}
