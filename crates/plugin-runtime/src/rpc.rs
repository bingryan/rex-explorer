use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rex_explorer_plugin_api::protocol::{
    error_codes, Incoming, JsonRpcNotification, JsonRpcRequest,
    DEFAULT_TIMEOUT_SECS, JSONRPC_VERSION, MAX_MESSAGE_BYTES, MAX_PROTOCOL_STRIKES,
};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::error::{Result, RuntimeError};

#[derive(Debug, Clone)]
pub struct RpcOptions {
    pub max_message_bytes: usize,
    pub max_strikes: u32,
    pub default_timeout: Duration,
}

impl Default for RpcOptions {
    fn default() -> Self {
        Self {
            max_message_bytes: MAX_MESSAGE_BYTES,
            max_strikes: MAX_PROTOCOL_STRIKES,
            default_timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    Eof,
    TooManyStrikes,
    Io(String),
    ClosedByHost,
}

type PendingMap = HashMap<u64, oneshot::Sender<std::result::Result<Value, RuntimeError>>>;

/// Outgoing messages buffered before `notify`/`request` see backpressure.
/// Bounded so a plugin that stops reading stdin cannot grow host memory without limit.
const WRITER_QUEUE_CAPACITY: usize = 64;

#[derive(Debug)]
struct Inner {
    options: RpcOptions,
    next_id: AtomicU64,
    writer_tx: mpsc::Sender<String>,
    pending: Mutex<PendingMap>,
    strikes: AtomicU32,
    closed_tx: watch::Sender<Option<CloseReason>>,
    notifications: broadcast::Sender<JsonRpcNotification>,
}

impl Inner {
    fn close_reason(&self) -> Option<CloseReason> {
        self.closed_tx.borrow().clone()
    }

    fn lock_pending(&self) -> MutexGuard<'_, PendingMap> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn remove_pending(&self, id: u64) {
        self.lock_pending().remove(&id);
    }

    fn close_with(&self, reason: CloseReason) {
        let previous = self.closed_tx.send_replace(Some(reason.clone()));
        if previous.is_some() {
            return;
        }

        let pending = std::mem::take(&mut *self.lock_pending());
        for (_, tx) in pending {
            let error = match reason {
                CloseReason::TooManyStrikes => RuntimeError::TooManyStrikes,
                _ => RuntimeError::Closed,
            };
            let _ = tx.send(Err(error));
        }
    }

    fn error_for_reason(reason: CloseReason) -> RuntimeError {
        match reason {
            CloseReason::TooManyStrikes => RuntimeError::TooManyStrikes,
            _ => RuntimeError::Closed,
        }
    }

    /// Increments the strike counter and closes the connection once the limit is reached.
    /// Returns `true` when the connection is now closed.
    fn record_strike(&self, description: &str) -> bool {
        let count = self.strikes.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::warn!(
            strikes = count,
            max_strikes = self.options.max_strikes,
            violation = description,
            "plugin protocol violation"
        );
        if count >= self.options.max_strikes {
            self.close_with(CloseReason::TooManyStrikes);
            true
        } else {
            false
        }
    }

    fn handle_line(&self, bytes: &[u8]) {
        let line = match std::str::from_utf8(bytes) {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(%error, "plugin wrote non-UTF8 line");
                self.record_strike("non-UTF8 line");
                return;
            }
        };

        match Incoming::parse_line(line) {
            Ok(Incoming::Response { id, result }) => {
                let sender = self.lock_pending().remove(&id);
                match sender {
                    Some(tx) => {
                        let outcome = result.map_err(|error| {
                            RuntimeError::Rpc(format!("code {}: {}", error.code, error.message))
                        });
                        let _ = tx.send(outcome);
                    }
                    None => {
                        tracing::debug!(id, "ignoring response with unknown or duplicate id");
                    }
                }
            }
            Ok(Incoming::Notification { method, params }) => {
                let notification = JsonRpcNotification {
                    jsonrpc: JSONRPC_VERSION.to_string(),
                    method,
                    params,
                };
                let _ = self.notifications.send(notification);
            }
            Ok(Incoming::Request { id, method, .. }) => {
                // v1 allows no plugin -> host requests; reply -32601 without a strike.
                tracing::debug!(%method, "rejecting plugin-to-host request");
                let reply = serde_json::json!({
                    "jsonrpc": JSONRPC_VERSION,
                    "id": id,
                    "error": {
                        "code": error_codes::METHOD_NOT_FOUND,
                        "message": "method not found"
                    }
                });
                if let Ok(serialized) = serde_json::to_string(&reply) {
                    match self.writer_tx.try_send(serialized) {
                        Ok(()) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            self.close_with(CloseReason::Io("writer closed".to_string()));
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            tracing::debug!("dropping method-not-found reply: writer queue full");
                        }
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, "dropping invalid protocol line");
                self.record_strike("invalid protocol line");
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct RpcConnection {
    inner: Arc<Inner>,
}

impl RpcConnection {
    pub fn new<R, W>(reader: R, writer: W, options: RpcOptions) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (writer_tx, writer_rx) = mpsc::channel(WRITER_QUEUE_CAPACITY);
        let (notifications, _) = broadcast::channel(128);
        let (closed_tx, _) = watch::channel(None);

        let inner = Arc::new(Inner {
            options,
            next_id: AtomicU64::new(1),
            writer_tx,
            pending: Mutex::new(HashMap::new()),
            strikes: AtomicU32::new(0),
            closed_tx,
            notifications,
        });

        tokio::spawn(reader_task(inner.clone(), reader));
        tokio::spawn(writer_task(inner.clone(), writer, writer_rx));

        Self { inner }
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let timeout = self.inner.options.default_timeout;
        self.request_with_timeout(method, params, timeout).await
    }

    pub async fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        if let Some(reason) = self.inner.close_reason() {
            return Err(Inner::error_for_reason(reason));
        }

        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            method: method.to_string(),
            params: Some(params),
        };
        let line = serde_json::to_string(&request)
            .map_err(|error| RuntimeError::Protocol(error.to_string()))?;

        let (tx, mut rx) = oneshot::channel();
        {
            let mut pending = self.inner.lock_pending();
            if let Some(reason) = self.inner.close_reason() {
                return Err(Inner::error_for_reason(reason));
            }
            pending.insert(id, tx);
        }

        match self.inner.writer_tx.try_send(line) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.inner.remove_pending(id);
                return Err(RuntimeError::Closed);
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.inner.remove_pending(id);
                return Err(RuntimeError::Rpc("outgoing queue full".to_string()));
            }
        }

        let sleep = tokio::time::sleep(timeout);
        tokio::pin!(sleep);
        tokio::select! {
            outcome = &mut rx => match outcome {
                Ok(outcome) => outcome,
                Err(_) => {
                    if let Some(reason) = self.inner.close_reason() {
                        Err(Inner::error_for_reason(reason))
                    } else {
                        Err(RuntimeError::Closed)
                    }
                }
            },
            _ = &mut sleep => {
                self.inner.remove_pending(id);
                Err(RuntimeError::Timeout(method.to_string()))
            }
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<()> {
        if let Some(reason) = self.inner.close_reason() {
            return Err(Inner::error_for_reason(reason));
        }
        let notification = JsonRpcNotification {
            jsonrpc: JSONRPC_VERSION.to_string(),
            method: method.to_string(),
            params: Some(params),
        };
        let line = serde_json::to_string(&notification)
            .map_err(|error| RuntimeError::Protocol(error.to_string()))?;
        match self.inner.writer_tx.try_send(line) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(RuntimeError::Closed),
            Err(mpsc::error::TrySendError::Full(_)) => {
                Err(RuntimeError::Rpc("outgoing queue full".to_string()))
            }
        }
    }

    pub fn subscribe_notifications(&self) -> broadcast::Receiver<JsonRpcNotification> {
        self.inner.notifications.subscribe()
    }

    pub fn strikes(&self) -> u32 {
        self.inner.strikes.load(Ordering::SeqCst)
    }

    pub fn close_reason(&self) -> Option<CloseReason> {
        self.inner.close_reason()
    }

    pub fn subscribe_closed(&self) -> watch::Receiver<Option<CloseReason>> {
        self.inner.closed_tx.subscribe()
    }

    pub fn close(&self) {
        self.inner.close_with(CloseReason::ClosedByHost);
    }
}

async fn reader_task<R>(inner: Arc<Inner>, mut reader: R)
where
    R: AsyncRead + Unpin,
{
    let mut buf = [0u8; 8192];
    let mut line: Vec<u8> = Vec::new();
    let mut discarding = false;
    let mut closed_rx = inner.closed_tx.subscribe();

    loop {
        if closed_rx.borrow().is_some() {
            break;
        }

        let read = tokio::select! {
            biased;
            _ = closed_rx.changed() => break,
            read = reader.read(&mut buf) => read,
        };

        match read {
            Ok(0) => {
                inner.close_with(CloseReason::Eof);
                break;
            }
            Ok(n) => {
                for &byte in &buf[..n] {
                    if discarding {
                        if byte == b'\n' {
                            discarding = false;
                        }
                        continue;
                    }

                    if byte == b'\n' {
                        let mut content = std::mem::take(&mut line);
                        if content.last() == Some(&b'\r') {
                            content.pop();
                        }
                        inner.handle_line(&content);
                        if inner.close_reason().is_some() {
                            return;
                        }
                    } else {
                        line.push(byte);
                        if line.len() > inner.options.max_message_bytes {
                            line.clear();
                            discarding = true;
                            if inner.record_strike("line exceeded maximum message size") {
                                return;
                            }
                        }
                    }
                }
            }
            Err(error) => {
                inner.close_with(CloseReason::Io(error.to_string()));
                break;
            }
        }
    }
}

async fn writer_task<W>(
    inner: Arc<Inner>,
    mut writer: W,
    mut rx: mpsc::Receiver<String>,
) where
    W: AsyncWrite + Unpin,
{
    let mut closed_rx = inner.closed_tx.subscribe();

    loop {
        if closed_rx.borrow().is_some() {
            break;
        }

        let line = tokio::select! {
            biased;
            _ = closed_rx.changed() => break,
            line = rx.recv() => match line {
                Some(line) => line,
                None => break,
            },
        };

        let mut bytes = line.into_bytes();
        bytes.push(b'\n');

        let write_result = {
            let write_fut = async {
                writer.write_all(&bytes).await?;
                writer.flush().await
            };
            tokio::pin!(write_fut);
            tokio::select! {
                biased;
                _ = closed_rx.changed() => break,
                result = &mut write_fut => result,
            }
        };
        if let Err(error) = write_result {
            inner.close_with(CloseReason::Io(error.to_string()));
            break;
        }
    }
}
