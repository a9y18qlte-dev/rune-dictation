//! Cliente del sidecar Rust (`opencode-voicer-sidecar`) por JSON-lines.
//!
//! ¿Por qué un hilo lector y un HashMap de "waiters"?
//! El sidecarresponde a comandos con un `id` que nosotros elegimos, pero además
//! emite eventos sin id (`partial`) en cualquier momento. Un solo hilo lee stdout
//! y reparte: los eventos con id van al waiter que espera ese comando, y los
//! `partial` se difunden a los suscriptores SSE. Así no bloqueamos las peticiones HTTP.

use crate::json_util::{escape, field_str, field_u64};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Config {
    pub sidecar: PathBuf,
    pub asr: PathBuf,
    pub vad: PathBuf,
    pub language: String,
}

#[derive(Debug, Clone)]
pub enum Event {
    Loaded,
    Recording,
    Partial(String),
    Transcript(String),
    Cancelled,
    Error(String),
    Other,
}

struct Inner {
    stdin: ChildStdin,
    next_id: u64,
    waiters: HashMap<u64, Sender<Event>>,
    partials: Vec<String>,
    listeners: Vec<Sender<String>>,
}

pub struct Sidecar {
    inner: Arc<Mutex<Inner>>,
    _child: Mutex<Child>,
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        self.quit();
    }
}

impl Sidecar {
    pub fn spawn(cfg: &Config) -> Result<Self, String> {
        let mut child = Command::new(&cfg.sidecar)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("no se pudo lanzar el sidecar: {e}"))?;
        let stdin = child.stdin.take().ok_or("sin stdin del sidecar")?;
        let stdout = child.stdout.take().ok_or("sin stdout del sidecar")?;

        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let inner = Arc::new(Mutex::new(Inner {
            stdin,
            next_id: 1,
            waiters: HashMap::new(),
            partials: Vec::new(),
            listeners: Vec::new(),
        }));

        let shared = inner.clone();
        let _ = std::thread::Builder::new()
            .name("sidecar-reader".into())
            .stack_size(crate::THREAD_STACK)
            .spawn(move || {
                let mut ready_sent = false;
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let kind = field_str(&line, "event").unwrap_or_default();
                    let id = field_u64(&line, "id");
                    if kind == "ready" {
                        if !ready_sent {
                            let _ = ready_tx.send(());
                            ready_sent = true;
                        }
                        continue;
                    }
                    let ev = match kind.as_str() {
                        "loaded" => Event::Loaded,
                        "recording" => Event::Recording,
                        "partial" => Event::Partial(field_str(&line, "text").unwrap_or_default()),
                        "transcript" => {
                            Event::Transcript(field_str(&line, "text").unwrap_or_default())
                        }
                        "cancelled" => Event::Cancelled,
                        "error" => Event::Error(
                            field_str(&line, "message")
                                .unwrap_or_else(|| "error del sidecar".into()),
                        ),
                        _ => Event::Other,
                    };
                    let mut guard = shared.lock().unwrap();
                    if let Event::Partial(text) = &ev {
                        if !text.is_empty() {
                            guard.partials.push(text.clone());
                            let joined: String = guard.partials.join("");
                            // SSE: el cliente espera `data: {"stable": "...", "tentative": ""}`.
                            let payload = format!(
                                "data: {{\"stable\":{},\"tentative\":\"\"}}\n\n",
                                escape(&joined)
                            );
                            guard
                                .listeners
                                .retain(|tx| tx.send(payload.clone()).is_ok());
                        }
                        continue;
                    }
                    if let Some(rid) = id {
                        if let Some(waiter) = guard.waiters.remove(&rid) {
                            let _ = waiter.send(ev);
                        }
                    }
                }
            });

        ready_rx
            .recv_timeout(Duration::from_secs(20))
            .map_err(|_| "el sidecar no respondió 'ready'".to_string())?;

        let sc = Self {
            inner,
            _child: Mutex::new(child),
        };
        // Cuántos segundos sin grabar antes de soltar el modelo (~60 MB).
        // 60 s por defecto; configurable con RUNE_DICTATION_IDLE_S.
        let idle_s: u64 = std::env::var("RUNE_DICTATION_IDLE_S")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        sc.request(
            &format!(
                "{{\"cmd\":\"load\",\"asr_path\":{},\"vad_path\":{},\"language\":{},\"idle_s\":{}}}",
                escape(&cfg.asr.to_string_lossy()),
                escape(&cfg.vad.to_string_lossy()),
                escape(&cfg.language),
                idle_s
            ),
            "loaded",
            Duration::from_secs(60),
        )?;
        Ok(sc)
    }

    fn request(&self, obj: &str, expect: &str, timeout: Duration) -> Result<Event, String> {
        let (tx, rx) = mpsc::channel();
        let line = {
            let mut g = self.inner.lock().unwrap();
            let id = g.next_id;
            g.next_id += 1;
            g.waiters.insert(id, tx);
            // Insertamos `"id": N` antes de la llave de cierre.
            let body = obj.trim_end();
            let body = body.strip_suffix('}').unwrap_or(body);
            format!("{},\"id\":{}}}", body, id)
        };
        {
            let mut g = self.inner.lock().unwrap();
            if writeln!(g.stdin, "{line}").is_err() || g.stdin.flush().is_err() {
                return Err("el sidecar Rust murió".into());
            }
        }
        let ev = match rx.recv_timeout(timeout) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!("sin respuesta del sidecar ({expect})"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err("se cerró el canal del sidecar".into())
            }
        };
        match ev {
            Event::Error(msg) => Err(msg),
            other => Ok(other),
        }
    }

    pub fn start(&self) -> Result<(), String> {
        self.clear_partials();
        self.request(
            "{\"cmd\":\"start\",\"stream\":true}",
            "recording",
            Duration::from_secs(30),
        )?;
        Ok(())
    }

    pub fn stop(&self) -> String {
        let tail = match self.request("{\"cmd\":\"stop\"}", "transcript", Duration::from_secs(130))
        {
            Ok(Event::Transcript(t)) => t,
            _ => String::new(),
        };
        let mut g = self.inner.lock().unwrap();
        let parts = g.partials.join("");
        g.partials.clear();
        format!("{parts}{tail}")
    }

    pub fn cancel(&self) {
        let _ = self.request("{\"cmd\":\"cancel\"}", "cancelled", Duration::from_secs(10));
        self.clear_partials();
    }

    pub fn pid(&self) -> u32 {
        self._child.lock().unwrap().id()
    }

    pub fn quit(&self) {
        let _ = self.request("{\"cmd\":\"quit\"}", "ok", Duration::from_secs(2));
    }

    fn clear_partials(&self) {
        self.inner.lock().unwrap().partials.clear();
    }

    pub fn add_listener(&self, tx: Sender<String>) {
        let mut g = self.inner.lock().unwrap();
        // Los suscriptores SSE que ya cerraron se descartan con un mensaje vacío
        // (el handler no lo escribe), así la lista no crece sin límite.
        g.listeners.retain(|old| old.send(String::new()).is_ok());
        g.listeners.push(tx);
    }
}

pub struct Capture {
    pub id: u64,
    pub owner: String,
    pub last: Instant,
}

pub struct Service {
    sc: Arc<Sidecar>,
    state: Mutex<State>,
}

struct State {
    active: Option<Capture>,
    next_id: u64,
}

impl Service {
    pub fn new(sc: Sidecar) -> Self {
        Self {
            sc: Arc::new(sc),
            state: Mutex::new(State {
                active: None,
                next_id: 1,
            }),
        }
    }

    pub fn sidecar(&self) -> Arc<Sidecar> {
        self.sc.clone()
    }

    /// Si pasaron >10 s sin heartbeat, cancelamos como hace Hex y liberamos el mic.
    fn expire_if_stale(&self) {
        let stale = {
            let g = self.state.lock().unwrap();
            g.active
                .as_ref()
                .is_some_and(|c| c.last.elapsed() > Duration::from_secs(10))
        };
        if stale {
            self.sc.cancel();
            self.state.lock().unwrap().active = None;
        }
    }

    pub fn start(&self) -> Result<Capture, &'static str> {
        self.expire_if_stale();
        {
            let g = self.state.lock().unwrap();
            if g.active.is_some() {
                return Err("dictation-busy");
            }
        }
        self.sc.start().map_err(|_| "service-capture-unavailable")?;
        let mut g = self.state.lock().unwrap();
        let id = g.next_id;
        g.next_id += 1;
        let cap = Capture {
            id,
            owner: token_hex(16),
            last: Instant::now(),
        };
        g.active = Some(Capture {
            id,
            owner: cap.owner.clone(),
            last: cap.last,
        });
        Ok(cap)
    }

    pub fn heartbeat(&self, id: u64, owner: &str) -> Result<(), &'static str> {
        let mut g = self.state.lock().unwrap();
        match g.active.as_mut() {
            Some(c) if c.id == id && c.owner == owner => {
                c.last = Instant::now();
                Ok(())
            }
            _ => Err("dictation-not-found"),
        }
    }

    pub fn finish(&self, id: u64, owner: &str) -> Result<String, &'static str> {
        let valid = self
            .state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .is_some_and(|c| c.id == id && c.owner == owner);
        if !valid {
            return Err("dictation-not-found");
        }
        let text = self.sc.stop();
        self.state.lock().unwrap().active = None;
        Ok(text)
    }

    pub fn cancel(&self, id: u64, owner: &str) -> Result<(), &'static str> {
        let valid = self
            .state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .is_some_and(|c| c.id == id && c.owner == owner);
        if !valid {
            return Err("dictation-not-found");
        }
        self.sc.cancel();
        self.state.lock().unwrap().active = None;
        Ok(())
    }

    pub fn active_id(&self) -> Option<(u64, String)> {
        self.state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .map(|c| (c.id, c.owner.clone()))
    }

    pub fn reap_loop(self: &Arc<Self>) {
        loop {
            std::thread::sleep(Duration::from_secs(2));
            self.expire_if_stale();
        }
    }
}

/// Token aleatorio desde /dev/urandom (16 bytes = 32 hex).
fn token_hex(bytes: usize) -> String {
    use std::io::Read;
    let mut buf = vec![0u8; bytes];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64);
        buf[..8].copy_from_slice(&mixed.to_le_bytes());
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}
