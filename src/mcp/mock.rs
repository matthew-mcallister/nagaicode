#![cfg(test)]

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::json_rpc::{Request, ResponseBody};
use crate::mcp::transport::{Transport, TransportError};

#[derive(Debug)]
pub(crate) struct MockTransport {
    responses: Arc<Mutex<UnboundedReceiver<Result<ResponseBody, TransportError>>>>,
    requests: UnboundedSender<Request>,
    request_id: AtomicU64,
}

impl MockTransport {
    pub(crate) fn new(
        responses: UnboundedReceiver<Result<ResponseBody, TransportError>>,
        requests: UnboundedSender<Request>,
    ) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses)),
            requests,
            request_id: AtomicU64::new(1),
        }
    }

    fn next_id(&self) -> u64 {
        self.request_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Transport for MockTransport {
    fn request(
        &self,
        method: Cow<'static, str>,
        params: Value,
        timeout: Duration,
    ) -> BoxFuture<'static, Result<ResponseBody, TransportError>> {
        let requests = self.requests.clone();
        let responses = Arc::clone(&self.responses);
        let request = Request { 
            method,
            params,
            id: Some(self.next_id().into()),
        };
        Box::pin(async move {
            if requests.send(request).is_err() {
                return Err(TransportError::Unrecoverable);
            }
            let mut responses = responses.lock().await;
            match tokio::time::timeout(timeout, responses.recv()).await {
                Ok(Some(response)) => response,
                Ok(None) => Err(TransportError::Unrecoverable),
                Err(_) => Err(TransportError::Timeout),
            }
        })
    }
}
