use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{anyhow, Context};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use crate::types::MAX_FRAME_BYTES;

#[derive(Debug, Clone)]
pub(crate) enum AcpError {
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    Closed(String),
    Transport(String),
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AcpError::Rpc {
                code,
                message,
                data,
            } => {
                write!(f, "agent rpc error {code}: {message}")?;
                if let Some(data) = data {
                    write!(f, " ({data})")?;
                }
                Ok(())
            }
            AcpError::Closed(msg) => write!(f, "agent connection closed: {msg}"),
            AcpError::Transport(msg) => write!(f, "agent transport error: {msg}"),
        }
    }
}

impl std::error::Error for AcpError {}

#[derive(Debug)]
pub(crate) enum AcpInbound {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Exited {
        reason: String,
    },
}

type PendingMap = Arc<AsyncMutex<HashMap<u64, oneshot::Sender<Result<Value, AcpError>>>>>;

pub(crate) struct AcpClient {
    stdin: AsyncMutex<ChildStdin>,
    pending: PendingMap,
    next_id: AtomicU64,
    child: StdMutex<Option<Child>>,
}

impl AcpClient {
    pub(crate) fn spawn(
        bin: &Path,
        args: &[String],
    ) -> anyhow::Result<(Arc<AcpClient>, mpsc::UnboundedReceiver<AcpInbound>)> {
        let mut command = Command::new(bin);
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .with_context(|| format!("failed to spawn agent process {}", bin.display()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("agent process stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("agent process stdout unavailable"))?;
        let (tx, rx) = mpsc::unbounded_channel();
        let pending: PendingMap = Arc::new(AsyncMutex::new(HashMap::new()));
        let client = Arc::new(AcpClient {
            stdin: AsyncMutex::new(stdin),
            pending: pending.clone(),
            next_id: AtomicU64::new(1),
            child: StdMutex::new(Some(child)),
        });
        let reader_client = client.clone();
        tokio::spawn(async move {
            read_loop(stdout, tx, reader_client).await;
        });
        Ok((client, rx))
    }

    pub(crate) async fn send_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u64, oneshot::Receiver<Result<Value, AcpError>>), AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(id, tx);
        }
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_frame(&frame).await {
            let mut pending = self.pending.lock().await;
            pending.remove(&id);
            return Err(err);
        }
        Ok((id, rx))
    }

    pub(crate) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, AcpError> {
        let (id, rx) = self.send_request(method, params).await?;
        match timeout {
            Some(limit) => match tokio::time::timeout(limit, rx).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(AcpError::Closed("response channel dropped".into())),
                Err(_) => {
                    self.forget_request(id).await;
                    Err(AcpError::Transport(format!(
                        "timed out waiting for {method} response"
                    )))
                }
            },
            None => match rx.await {
                Ok(result) => result,
                Err(_) => Err(AcpError::Closed("response channel dropped".into())),
            },
        }
    }

    pub(crate) async fn forget_request(&self, id: u64) {
        let mut pending = self.pending.lock().await;
        pending.remove(&id);
    }

    pub(crate) async fn resolve_response(&self, id: u64, result: Result<Value, AcpError>) {
        let sender = {
            let mut pending = self.pending.lock().await;
            pending.remove(&id)
        };
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
    }

    pub(crate) async fn fail_all_pending(&self, error: AcpError) {
        let senders: Vec<_> = {
            let mut pending = self.pending.lock().await;
            pending.drain().map(|(_, sender)| sender).collect()
        };
        for sender in senders {
            let _ = sender.send(Err(error.clone()));
        }
    }

    pub(crate) async fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_frame(&frame).await
    }

    pub(crate) async fn respond(&self, id: Value, result: Value) -> Result<(), AcpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        self.write_frame(&frame).await
    }

    pub(crate) async fn respond_error(
        &self,
        id: Value,
        code: i64,
        message: &str,
    ) -> Result<(), AcpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        });
        self.write_frame(&frame).await
    }

    async fn write_frame(&self, frame: &Value) -> Result<(), AcpError> {
        let mut bytes = serde_json::to_vec(frame)
            .map_err(|e| AcpError::Transport(format!("serialize frame: {e}")))?;
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(AcpError::Transport(format!(
                "outbound frame exceeds {MAX_FRAME_BYTES} bytes"
            )));
        }
        bytes.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(&bytes)
            .await
            .map_err(|e| AcpError::Transport(format!("write to agent stdin: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| AcpError::Transport(format!("flush agent stdin: {e}")))?;
        Ok(())
    }

    pub(crate) fn kill(&self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.start_kill();
            }
        }
    }
}

async fn read_loop(
    stdout: tokio::process::ChildStdout,
    tx: mpsc::UnboundedSender<AcpInbound>,
    client: Arc<AcpClient>,
) {
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let value: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(err) => {
                        tracing::warn!(error = %err, "acp: ignoring malformed JSON line from agent");
                        continue;
                    }
                };
                let Some(obj) = value.as_object() else {
                    continue;
                };
                let method = obj.get("method").and_then(|v| v.as_str());
                let id = obj.get("id").cloned();
                match (method, id) {
                    (Some(method), Some(id)) => {
                        let params = obj.get("params").cloned().unwrap_or(Value::Null);
                        if tx
                            .send(AcpInbound::Request {
                                id,
                                method: method.to_string(),
                                params,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    (Some(method), None) => {
                        let params = obj.get("params").cloned().unwrap_or(Value::Null);
                        if tx
                            .send(AcpInbound::Notification {
                                method: method.to_string(),
                                params,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    (None, Some(id)) => {
                        if let Some(num) = id.as_u64() {
                            let result = if let Some(err) = obj.get("error") {
                                let code = err
                                    .get("code")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(-32000);
                                let message = err
                                    .get("message")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("agent error")
                                    .to_string();
                                let data = err.get("data").cloned();
                                Err(AcpError::Rpc {
                                    code,
                                    message,
                                    data,
                                })
                            } else {
                                Ok(obj.get("result").cloned().unwrap_or(Value::Null))
                            };
                            // Resolve inline: startup requests (initialize/session/new)
                            // must complete before the gateway dispatch loop exists.
                            client.resolve_response(num, result).await;
                        } else {
                            tracing::warn!(%id, "acp: ignoring response with non-numeric id");
                        }
                    }
                    (None, None) => {}
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "acp: stdout read error");
                break;
            }
        }
    }
    let _ = tx.send(AcpInbound::Exited {
        reason: "agent process exited".to_string(),
    });
    client
        .fail_all_pending(AcpError::Closed("agent process exited".into()))
        .await;
}
