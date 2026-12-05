use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::future::BoxFuture;
use tokio::sync::Mutex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::mcp::json_rpc::{Request, ResponseBody};
use crate::mcp::transport::{
    Transport, TransportError as TransportError, TransportErrorKind, TransportRequest,
};

#[derive(Clone, Debug)]
pub(crate) struct MockTransport {
    responses: Arc<Mutex<UnboundedReceiver<Result<ResponseBody, TransportError>>>>,
    requests: UnboundedSender<Request>,
    request_id: Arc<AtomicU64>,
}

impl MockTransport {
    #[allow(dead_code)]
    pub(crate) fn new(
        responses: UnboundedReceiver<Result<ResponseBody, TransportError>>,
        requests: UnboundedSender<Request>,
    ) -> Self {
        Self {
            responses: Arc::new(Mutex::new(responses)),
            requests,
            request_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn next_id(&self) -> u64 {
        self.request_id.fetch_add(1, Ordering::Relaxed)
    }
}

impl Transport for MockTransport {
    fn request(
        &self,
        request: TransportRequest,
    ) -> BoxFuture<'static, Result<Option<ResponseBody>, TransportError>> {
        let requests = self.requests.clone();
        let responses = Arc::clone(&self.responses);
        let jrpc_request = Request { 
            method: request.method,
            params: request.params,
            id: Some(self.next_id().into()),
        };
        Box::pin(async move {
            if requests.send(jrpc_request).is_err() {
                return Err(TransportErrorKind::Terminated.into());
            }
            if !request.notification {
                let mut responses = responses.lock().await;
                match tokio::time::timeout(request.timeout, responses.recv()).await {
                    Ok(Some(response)) => Ok(Some(response?)),
                    Ok(None) => Err(TransportErrorKind::Terminated.into()),
                    Err(_) => Err(TransportErrorKind::Timeout.into()),
                }
            } else {
                Ok(None)
            }
        })
    }
}
