use std::collections::VecDeque;
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio::task::JoinHandle;

const LOG_LINES: usize = 100;
const START_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub enum CoreError {
    AlreadyStarted,
    Spawn(std::io::Error),
    /// Xray exited or never reported ready. Carries its last log lines.
    Failed(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoreError::AlreadyStarted => f.write_str("Xray is already running"),
            CoreError::Spawn(e) => write!(f, "cannot run Xray: {e}"),
            CoreError::Failed(m) => write!(f, "Xray did not start: {m}"),
        }
    }
}

impl std::error::Error for CoreError {}

struct Logs {
    tx: broadcast::Sender<String>,
    recent: StdMutex<VecDeque<String>>,
}

impl Logs {
    fn push(&self, line: String) {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if recent.len() == LOG_LINES {
            recent.pop_front();
        }
        recent.push_back(line.clone());
        let _ = self.tx.send(line); // no subscribers is fine
    }
}

struct Running {
    stop: oneshot::Sender<()>,
    done: JoinHandle<()>,
    alive: Arc<AtomicBool>,
}

/// Supervises one Xray process. Dropping the last `Arc` stops it. It does not restart a
/// crashed process by itself: poll [`Core::started`] and call `start` again.
pub struct Core {
    bin: PathBuf,
    assets_dir: PathBuf,
    version: Option<String>,
    logs: Arc<Logs>,
    /// Serialises start, restart and stop.
    op: Mutex<Option<Running>>,
    alive: StdMutex<Arc<AtomicBool>>,
}

impl Core {
    pub fn new(bin: impl Into<PathBuf>, assets_dir: impl Into<PathBuf>) -> Arc<Core> {
        let bin = bin.into();
        let version = std::process::Command::new(&bin)
            .arg("version")
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .strip_prefix("Xray ")
                    .and_then(|s| s.split_whitespace().next().map(str::to_string))
            });
        Arc::new(Core {
            bin,
            assets_dir: assets_dir.into(),
            version,
            logs: Arc::new(Logs {
                tx: broadcast::channel(512).0,
                recent: Default::default(),
            }),
            op: Mutex::new(None),
            alive: StdMutex::new(Arc::new(AtomicBool::new(false))),
        })
    }

    pub fn version(&self) -> Option<String> {
        self.version.clone()
    }

    pub fn started(&self) -> bool {
        self.alive
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .load(Ordering::SeqCst)
    }

    pub fn subscribe_logs(&self) -> broadcast::Receiver<String> {
        self.logs.tx.subscribe()
    }

    /// Buffered lines plus a receiver for what follows, with no gap or repeat between them.
    pub fn tail_logs(&self) -> (Vec<String>, broadcast::Receiver<String>) {
        // `Logs::push` sends while holding this lock.
        let recent = self.logs.recent.lock().unwrap_or_else(|e| e.into_inner());
        (recent.iter().cloned().collect(), self.logs.tx.subscribe())
    }

    pub fn recent_logs(&self) -> Vec<String> {
        self.logs
            .recent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Start `xray run` with the config on stdin and wait until it reports ready.
    /// The config's `loglevel` must be `warning` or more verbose so that line is printed.
    pub async fn start(&self, config_json: String) -> Result<(), CoreError> {
        let mut op = self.op.lock().await;
        if op.as_ref().is_some_and(|r| r.alive.load(Ordering::SeqCst)) {
            return Err(CoreError::AlreadyStarted);
        }
        *op = Some(self.spawn(config_json).await?);
        Ok(())
    }

    /// Drops every open connection. Use only for a changed core config, never for users.
    /// Check the new config first if you cannot afford the old one being gone.
    pub async fn restart(&self, config_json: String) -> Result<(), CoreError> {
        let mut op = self.op.lock().await;
        Self::halt(op.take()).await;
        *op = Some(self.spawn(config_json).await?);
        Ok(())
    }

    pub async fn stop(&self) {
        let mut op = self.op.lock().await;
        Self::halt(op.take()).await;
    }

    async fn halt(running: Option<Running>) {
        if let Some(r) = running {
            let _ = r.stop.send(());
            let _ = r.done.await;
        }
    }

    async fn spawn(&self, config_json: String) -> Result<Running, CoreError> {
        // Old lines would make a start failure report misleading.
        self.logs
            .recent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let mut child = Command::new(&self.bin)
            .args(["run", "-config", "stdin:"])
            .env("XRAY_LOCATION_ASSET", &self.assets_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(CoreError::Spawn)?;

        let (ready_tx, ready_rx) = oneshot::channel();
        let ready = Arc::new(StdMutex::new(Some(ready_tx)));
        let readers = [
            child.stdout.take().map(|s| self.follow(s, ready.clone())),
            child.stderr.take().map(|s| self.follow(s, ready.clone())),
        ];
        drop(ready);

        // A child that dies early closes the pipe; the failure is reported below.
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(config_json.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }

        let alive = Arc::new(AtomicBool::new(true));
        *self.alive.lock().unwrap_or_else(|e| e.into_inner()) = alive.clone();
        let (stop, stop_rx) = oneshot::channel();
        let done = tokio::spawn(supervise(child, stop_rx, alive.clone()));
        let running = Running { stop, done, alive };

        match tokio::time::timeout(START_TIMEOUT, ready_rx).await {
            Ok(Ok(())) => Ok(running),
            _ => {
                Self::halt(Some(running)).await;
                for r in readers.into_iter().flatten() {
                    let _ = tokio::time::timeout(Duration::from_secs(1), r).await;
                }
                let logs = self.recent_logs();
                let tail = logs[logs.len().saturating_sub(5)..].join("\n");
                Err(CoreError::Failed(tail))
            }
        }
    }

    fn follow(
        &self,
        stream: impl AsyncRead + Unpin + Send + 'static,
        ready: Arc<StdMutex<Option<oneshot::Sender<()>>>>,
    ) -> JoinHandle<()> {
        let logs = self.logs.clone();
        let version = self.version.clone().unwrap_or_default();
        let marker = format!("Xray {version} started");
        tokio::spawn(async move {
            let mut ready = Some(ready);
            let mut lines = BufReader::new(stream).split(b'\n');
            while let Ok(Some(raw)) = lines.next_segment().await {
                let line = String::from_utf8_lossy(&raw).trim_end().to_string();
                if ready.is_some() && line.contains(&marker) {
                    if let Some(r) = ready.take() {
                        if let Some(tx) = r.lock().unwrap_or_else(|e| e.into_inner()).take() {
                            let _ = tx.send(());
                        }
                    }
                }
                logs.push(line);
            }
        })
    }
}

/// Owns the child. Ends when it exits, or stops it when asked or when `Core` is dropped.
async fn supervise(mut child: Child, stop: oneshot::Receiver<()>, alive: Arc<AtomicBool>) {
    tokio::select! {
        _ = child.wait() => {}
        _ = stop => {
            if let Some(pid) = child.id() {
                // SAFETY: the child has not been reaped, so the pid is still ours.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
            }
            if tokio::time::timeout(STOP_GRACE, child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
        }
    }
    alive.store(false, Ordering::SeqCst);
}
