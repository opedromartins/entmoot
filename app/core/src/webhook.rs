//! Webhooks: tells another program (an AI agent, an automation) when a meeting
//! starts or ends. Sending happens on threads of its own, so a slow or
//! unreachable URL never holds up the transcription.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use uuid::Uuid;

use crate::db::{Db, MeetingRow};
use crate::export;

pub const MEETING_ENDED: &str = "meeting.ended";
pub const MEETING_STARTED: &str = "meeting.started";
pub const TEST: &str = "webhook.test";

const TIMEOUT: Duration = Duration::from_secs(10);
/// Waits before each new attempt after a failure.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(30)];

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Header {
    pub name: String,
    pub value: String,
}

/// How the HMAC bytes are written in the signature header.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum SignatureEncoding {
    #[default]
    Hex,
    Base64,
}

// `remote = "Self"` lets the trait impls below wrap the derived ones, so an old
// saved webhook can be told apart from one that chose an empty signature header.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, remote = "Self")]
pub struct WebhookConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub events: Vec<String>,
    /// The HMAC-SHA256 key. Without one the body goes unsigned.
    pub secret: String,
    /// Extra headers (bearer tokens, a timestamp some receivers want). Values take
    /// `{timestamp}`, `{delivery_id}`, `{event}` and `{signature}`.
    pub headers: Vec<Header>,
    /// Header that carries the configurable signature; empty means none (the
    /// fixed `X-Entmoot-Signature` is always there).
    pub signature_header: String,
    /// Template of what is signed: `{timestamp}`, `{delivery_id}`, `{event}`, `{body}`.
    pub signature_payload: String,
    /// Written before the encoded signature, e.g. `sha256=`.
    pub signature_prefix: String,
    pub signature_encoding: SignatureEncoding,
    /// Without it the body has only the meeting's data and the agent reads the text by MCP.
    pub include_transcript: bool,
    pub enabled: bool,
    /// Also told of meetings the app closed without the call having ended
    /// (engine restarted, app closed or crashed).
    pub interrupted: bool,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            url: String::new(),
            events: vec![MEETING_ENDED.into()],
            secret: String::new(),
            headers: Vec::new(),
            signature_header: String::new(),
            signature_payload: "{body}".into(),
            signature_prefix: "sha256=".into(),
            signature_encoding: SignatureEncoding::Hex,
            include_transcript: false,
            enabled: true,
            interrupted: false,
        }
    }
}

impl Serialize for WebhookConfig {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
}

impl<'de> Deserialize<'de> for WebhookConfig {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(d)?;
        // Saved before the signature was configurable: it sent Hermes' headers.
        let legacy = value.as_object().is_some_and(|o| !o.contains_key("signature_header"));
        let mut cfg = Self::deserialize(value).map_err(serde::de::Error::custom)?;
        if legacy {
            cfg.signature_header = "X-Webhook-Signature-V2".into();
            cfg.signature_payload = "{timestamp}.{body}".into();
            cfg.signature_prefix = String::new();
            cfg.signature_encoding = SignatureEncoding::Hex;
            cfg.headers.push(Header { name: "X-Webhook-Timestamp".into(), value: "{timestamp}".into() });
        }
        Ok(cfg)
    }
}

/// A fresh secret for the user to paste into the receiver.
pub fn new_secret() -> String {
    format!("whsec_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// HMAC-SHA256 as lowercase hex.
pub fn sign(secret: &str, message: &[u8]) -> String {
    hex(&hmac(secret, message))
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn hmac(secret: &str, message: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(message);
    mac.finalize().into_bytes().to_vec()
}

/// Fills `{name}` in a template from `vars`; `{{` and `}}` are literal braces.
/// A name not in `vars` is an error, so a typo is caught instead of sent.
fn render(template: &str, vars: &[(&str, &str)]) -> Result<String, String> {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some(c) => name.push(c),
                        None => return Err("Há uma chave { sem fechar. Para uma chave literal, use {{ e }}.".into()),
                    }
                }
                match vars.iter().find(|(n, _)| *n == name) {
                    Some((_, value)) => out.push_str(value),
                    None => return Err(format!("A variável {{{name}}} não existe. Disponíveis: {}.", vars.iter().map(|(n, _)| format!("{{{n}}}")).collect::<Vec<_>>().join(", "))),
                }
            }
            '}' => return Err("Há uma chave } sem abrir. Para uma chave literal, use {{ e }}.".into()),
            c => out.push(c),
        }
    }
    Ok(out)
}

fn rfc3339(ms: u64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms as i64).unwrap_or_default().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn now_s() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The URL without what often carries a credential (user and password, query,
/// fragment), for logs and for the text shown to the user.
fn redact(url: &str) -> String {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit('@').next().unwrap_or("");
    if scheme.is_empty() { format!("{host}{path}") } else { format!("{scheme}://{host}{path}") }
}

/// Headers the sender sets itself; letting the user's replace them would break the call or the signature.
fn reserved(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("x-entmoot-")
        || ["content-type", "content-length", "host", "user-agent", "connection", "transfer-encoding", "expect", "upgrade", "te", "trailer"].contains(&n.as_str())
}

const SIGN_VARS: [(&str, &str); 4] = [("timestamp", ""), ("delivery_id", ""), ("event", ""), ("body", "")];
const HEADER_VARS: [(&str, &str); 4] = [("timestamp", ""), ("delivery_id", ""), ("event", ""), ("signature", "")];

fn check_name(name: &str) -> Result<(), String> {
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)) {
        return Err(format!("O nome de cabeçalho \"{name}\" é inválido: use só letras, números e hífen, sem espaços."));
    }
    if reserved(name) {
        return Err(format!("O cabeçalho \"{name}\" é reservado: o entmoot o define sozinho."));
    }
    Ok(())
}

fn check_value(name: &str, value: &str) -> Result<(), String> {
    if value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
        return Err(format!("O valor do cabeçalho \"{name}\" tem quebra de linha ou caractere de controle."));
    }
    Ok(())
}

/// Checks what would break the request or what the receiver cannot take, so
/// it fails at once with a clear message instead of being retried.
pub fn validate(cfg: &WebhookConfig) -> Result<(), String> {
    let url = cfg.url.trim();
    if url.is_empty() {
        return Err("Informe o endereço do webhook.".into());
    }
    let host = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://"));
    if host.map_or(true, |h| h.is_empty() || h.starts_with(['/', '?', '#'])) {
        return Err("O endereço precisa começar com http:// ou https:// e ter um servidor.".into());
    }
    let mut seen: Vec<String> = Vec::new();
    for h in cfg.headers.iter().filter(|h| !h.name.trim().is_empty()) {
        let name = h.name.trim();
        check_name(name)?;
        if seen.contains(&name.to_ascii_lowercase()) {
            return Err(format!("O cabeçalho \"{name}\" aparece mais de uma vez."));
        }
        seen.push(name.to_ascii_lowercase());
        check_value(name, &h.value)?;
        render(&h.value, &HEADER_VARS).map_err(|e| format!("Cabeçalho \"{name}\": {e}"))?;
    }
    let sig = cfg.signature_header.trim();
    if !sig.is_empty() {
        check_name(sig)?;
        if seen.contains(&sig.to_ascii_lowercase()) {
            return Err(format!("O cabeçalho \"{sig}\" já é o da assinatura; tire-o dos cabeçalhos extras."));
        }
        if cfg.signature_payload.is_empty() {
            return Err("Informe o que é assinado (por exemplo {body}).".into());
        }
        render(&cfg.signature_payload, &SIGN_VARS).map_err(|e| format!("O que é assinado: {e}"))?;
        check_value("da assinatura", &cfg.signature_prefix)?;
    }
    Ok(())
}

/// Whoever is subscribed to `event`, turned on and with somewhere to send to.
/// An interrupted ending goes only to those that opted in.
fn subscribers<'a>(configs: &'a [WebhookConfig], event: &str, interrupted: bool) -> Vec<&'a WebhookConfig> {
    configs.iter().filter(|c| c.enabled && !c.url.trim().is_empty() && c.events.iter().any(|e| e == event) && (!interrupted || c.interrupted)).collect()
}

fn meeting_data(db: &Db, m: &MeetingRow, revision: u32, interrupted: bool) -> anyhow::Result<Value> {
    let participants: Vec<Value> = db
        .speaker_stats(&m.id)?
        .iter()
        .map(|p| json!({"name": p.speaker, "speaker_key": p.speaker_key, "talk_s": p.speaking_ms / 1000}))
        .collect();
    let end = m.ended_ms.unwrap_or(m.last_activity_ms);
    Ok(json!({
        "id": m.id,
        "title": export::meeting_name(m),
        "platform": m.platform,
        "code": m.code,
        "started_at": rfc3339(m.started_ms),
        "ended_at": m.ended_ms.map(rfc3339),
        "duration_s": end.saturating_sub(m.started_ms) / 1000,
        "participants": participants,
        "segments": m.segments,
        "revision": revision,
        "interrupted": interrupted,
    }))
}

/// The body's `data` for a meeting event; nothing when the meeting is gone or
/// is a dictation.
fn build_data(db: &Db, meeting_id: &str, revision: u32, interrupted: bool, include_transcript: bool) -> anyhow::Result<Option<Value>> {
    let Some(m) = db.meeting(meeting_id)? else { return Ok(None) };
    if m.platform == "dictation" {
        return Ok(None);
    }
    let mut data = json!({"meeting": meeting_data(db, &m, revision, interrupted)?});
    if include_transcript {
        // Same Markdown as the export; the platform's captions stand in when
        // the model transcribed nothing.
        let text = export::meeting_markdown(db, &m, export::captions_tell_it(db, &m)?)?;
        data["transcript_text"] = json!(text.unwrap_or_default());
    }
    Ok(Some(data))
}

fn envelope(event: &str, delivery_id: &str, data: Value) -> Value {
    // `type` repeats `event`: some receivers (OpenBot answers 400 without it) look for that name.
    json!({"id": delivery_id, "event": event, "type": event, "created_at": rfc3339(now_s() * 1000), "data": data})
}

/// Why an attempt failed, and whether another one could do better.
struct Failure {
    message: String,
    retry: bool,
}

impl Failure {
    fn fatal(message: impl Into<String>) -> Self {
        Self { message: message.into(), retry: false }
    }
}

/// One attempt. Returns the status of a 2xx answer.
fn post(cfg: &WebhookConfig, event: &str, delivery_id: &str, body: &str) -> Result<u16, Failure> {
    validate(cfg).map_err(Failure::fatal)?;
    let url = cfg.url.trim();
    // Signed again on each attempt: receivers refuse timestamps that are too old.
    let timestamp = now_s().to_string();
    // No redirects: they could carry the body to a host the user did not choose.
    let agent = ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(0).build();
    let mut request = agent
        .post(url)
        .set("Content-Type", "application/json")
        .set("User-Agent", concat!("entmoot/", env!("CARGO_PKG_VERSION")))
        .set("X-Entmoot-Event", event)
        .set("X-Entmoot-Delivery", delivery_id)
        .set("X-Entmoot-Timestamp", &timestamp);
    let mut signature = String::new();
    if !cfg.secret.is_empty() {
        request = request.set("X-Entmoot-Signature", &format!("sha256={}", sign(&cfg.secret, body.as_bytes())));
        let header = cfg.signature_header.trim();
        if !header.is_empty() {
            let payload = render(&cfg.signature_payload, &[("timestamp", &timestamp), ("delivery_id", delivery_id), ("event", event), ("body", body)]).map_err(Failure::fatal)?;
            let mac = hmac(&cfg.secret, payload.as_bytes());
            let encoded = match cfg.signature_encoding {
                SignatureEncoding::Hex => hex(&mac),
                SignatureEncoding::Base64 => base64(&mac),
            };
            signature = format!("{}{encoded}", cfg.signature_prefix);
            request = request.set(header, &signature);
        }
    }
    let vars = [("timestamp", timestamp.as_str()), ("delivery_id", delivery_id), ("event", event), ("signature", signature.as_str())];
    for h in cfg.headers.iter().filter(|h| !h.name.trim().is_empty()) {
        request = request.set(h.name.trim(), &render(&h.value, &vars).map_err(Failure::fatal)?);
    }
    let status = match request.send_string(body) {
        Ok(response) => {
            let status = response.status();
            // Drained so the connection ends cleanly.
            std::io::copy(&mut response.into_reader().take(64 * 1024), &mut std::io::sink()).ok();
            status
        }
        Err(ureq::Error::Status(code, _)) => code,
        Err(ureq::Error::Transport(t)) => {
            use ureq::ErrorKind::*;
            let retry = !matches!(t.kind(), InvalidUrl | UnknownScheme | BadHeader | InvalidProxyUrl);
            // The library's text names the URL, query and all.
            let text = t.to_string().replace(url, &redact(url));
            return Err(Failure { message: format!("Não foi possível enviar para {}: {text}", redact(url)), retry });
        }
    };
    if (200..300).contains(&status) {
        return Ok(status);
    }
    // A 4xx is the receiver saying the request itself is wrong, which sending
    // it again will not fix; a redirect is not followed.
    let retry = status >= 500 || status == 408 || status == 429;
    Err(Failure { message: format!("O destino respondeu {status}"), retry })
}

/// Sends with new attempts after each delay, for failures that may pass. The
/// status of the 2xx answer, or the last error.
fn deliver(cfg: &WebhookConfig, event: &str, delivery_id: &str, body: &str, delays: &[Duration]) -> Result<u16, String> {
    let mut attempt = 0;
    loop {
        match post(cfg, event, delivery_id, body) {
            Ok(status) => return Ok(status),
            Err(Failure { message, retry: true }) => match delays.get(attempt) {
                Some(delay) => {
                    log::warn!("webhook {} ({event}) failed: {message}; trying again in {}s", cfg.name, delay.as_secs());
                    std::thread::sleep(*delay);
                    attempt += 1;
                }
                None => return Err(message),
            },
            Err(Failure { message, .. }) => return Err(message),
        }
    }
}

/// A single attempt of `webhook.test`, as the settings screen's button asks.
/// The status of the answer.
pub fn send_test(cfg: &WebhookConfig) -> Result<u16, String> {
    validate(cfg)?;
    let now_ms = now_s() * 1000;
    let mut data = json!({"meeting": {
        "id": "00000000-0000-0000-0000-000000000000",
        "title": "Reunião de teste",
        "platform": "meet",
        "code": "abc-defg-hij",
        "started_at": rfc3339(now_ms - 60_000),
        "ended_at": rfc3339(now_ms),
        "duration_s": 60,
        "participants": [{"name": "Ana", "speaker_key": "test-1", "talk_s": 42}],
        "segments": 1,
        "revision": 1,
        "interrupted": false,
    }});
    if cfg.include_transcript {
        data["transcript_text"] = json!("# Reunião de teste\n\n**Ana** (0:00)\nEste é um envio de teste do entmoot.\n");
    }
    let delivery_id = format!("evt_{}", Uuid::new_v4());
    let body = envelope(TEST, &delivery_id, data).to_string();
    post(cfg, TEST, &delivery_id, &body).map_err(|f| f.message)
}

struct Delivery {
    cfg: WebhookConfig,
    event: &'static str,
    delivery_id: String,
    body: String,
}

enum Message {
    Event { event: &'static str, meeting_id: String, interrupted: bool },
}

/// Hands events to a thread that sends them. Cheap to call from anywhere.
pub struct Dispatcher {
    configs: Arc<Mutex<Vec<WebhookConfig>>>,
    queue: Sender<Message>,
}

impl Dispatcher {
    /// `db_path` is read for each event with a connection of the thread's own.
    pub fn new(db_path: PathBuf) -> Self {
        Self::with_delays(db_path, RETRY_DELAYS.to_vec())
    }

    /// The waits between attempts are a parameter so a test need not sit through them.
    pub fn with_delays(db_path: PathBuf, delays: Vec<Duration>) -> Self {
        let configs = Arc::new(Mutex::new(Vec::new()));
        let (queue, inbox) = channel();
        let shared: Arc<Mutex<Vec<WebhookConfig>>> = configs.clone();
        std::thread::spawn(move || {
            // A meeting that is joined again ends twice; the receiver replaces
            // the first summary with the later one by this number.
            let mut revisions: HashMap<String, u32> = HashMap::new();
            // One lane (a thread and its queue) per webhook, so a dead
            // endpoint holds up only its own deliveries, and in order. The
            // loop below never waits on a send. A lane that dies is made again.
            let mut lanes: HashMap<String, Sender<Delivery>> = HashMap::new();
            for Message::Event { event, meeting_id, interrupted } in inbox {
                let all = shared.lock().unwrap().clone();
                lanes.retain(|id, _| all.iter().any(|c| &c.id == id));
                let db = match Db::open_read_only(&db_path) {
                    Ok(db) => db,
                    Err(e) => {
                        log::warn!("webhook {event}: database not opened: {e:#}");
                        continue;
                    }
                };
                let revision = revisions.get(&meeting_id).copied().unwrap_or(0) + 1;
                let targets = subscribers(&all, event, interrupted);
                // Counted even with nobody subscribed, so a webhook turned on
                // later does not call the first ending a second one; but only
                // for a meeting that has a body (not a dictation, not gone).
                let mut counted = targets.is_empty() && matches!(build_data(&db, &meeting_id, revision, interrupted, false), Ok(Some(_)));
                for cfg in targets {
                    if let Err(e) = validate(cfg) {
                        log::warn!("webhook {} ({event}) not sent: {e}", cfg.name);
                        continue;
                    }
                    let data = match build_data(&db, &meeting_id, revision, interrupted, cfg.include_transcript) {
                        Ok(Some(data)) => data,
                        Ok(None) => break,
                        Err(e) => {
                            log::warn!("webhook {event}: body not built: {e:#}");
                            break;
                        }
                    };
                    counted = true;
                    let delivery_id = format!("evt_{}", Uuid::new_v4());
                    let body = envelope(event, &delivery_id, data).to_string();
                    let mut delivery = Delivery { cfg: cfg.clone(), event, delivery_id, body };
                    // A lane whose thread is gone hands the delivery back.
                    for _ in 0..2 {
                        let lane = lanes.entry(cfg.id.clone()).or_insert_with(|| {
                            let (lane, jobs) = channel::<Delivery>();
                            let delays = delays.clone();
                            std::thread::spawn(move || {
                                for d in jobs {
                                    match deliver(&d.cfg, d.event, &d.delivery_id, &d.body, &delays) {
                                        Ok(_) => log::info!("webhook {} ({}) delivered to {}", d.cfg.name, d.event, redact(&d.cfg.url)),
                                        Err(e) => log::warn!("webhook {} ({}) given up: {e}", d.cfg.name, d.event),
                                    }
                                }
                            });
                            lane
                        });
                        match lane.send(delivery) {
                            Ok(()) => break,
                            Err(returned) => {
                                delivery = returned.0;
                                lanes.remove(&cfg.id);
                            }
                        }
                    }
                }
                if counted && event == MEETING_ENDED {
                    revisions.insert(meeting_id, revision);
                }
            }
        });
        Self { configs, queue }
    }

    /// Replaces the list; takes effect on the next event, with no restart.
    pub fn set_webhooks(&self, webhooks: Vec<WebhookConfig>) {
        *self.configs.lock().unwrap() = webhooks;
    }

    /// Dictations are left out when the body is built.
    pub fn meeting_started(&self, meeting_id: &str) {
        self.queue.send(Message::Event { event: MEETING_STARTED, meeting_id: meeting_id.into(), interrupted: false }).ok();
    }

    /// `interrupted`: the app closed the meeting without the call having ended.
    pub fn meeting_ended(&self, meeting_id: &str, interrupted: bool) {
        self.queue.send(Message::Event { event: MEETING_ENDED, meeting_id: meeting_id.into(), interrupted }).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{MeetingInfo, Speaker};
    use crate::store::Segment;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const START: u64 = 1_700_000_000_000;

    fn cfg(url: &str) -> WebhookConfig {
        WebhookConfig { id: "w1".into(), name: "teste".into(), url: url.into(), secret: "whsec_x".into(), ..Default::default() }
    }

    fn finished(db: &mut Db, platform: &str) -> String {
        let id = db.begin_meeting(START).unwrap();
        let speaker = Speaker::Participant { device_id: "d1".into(), name: Some("Ana".into()) };
        db.add_segment(&id, &Segment { start_ms: START, end_ms: START + 3000, stream: 1, speaker, text: "Bom dia.".into() }, false).unwrap();
        let info = MeetingInfo { platform: platform.into(), code: "abc".into(), title: "Meet: Semanal".into() };
        db.finish_meeting(&id, &info, START + 125_000, &[]).unwrap();
        id
    }

    /// Answers each connection with the next status of `statuses`, and hands
    /// the request (head and body) of each over a channel.
    fn server(statuses: Vec<u16>) -> (String, std::sync::mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for status in statuses {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut head = String::new();
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap();
                    }
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    head += &line;
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                tx.send(format!("{head}\n{}", String::from_utf8(body).unwrap())).unwrap();
                write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
        });
        (url, rx)
    }

    /// The request split into its head (lowercased) and its body.
    fn split(request: &str) -> (String, String) {
        let (head, body) = request.split_once("\r\n\n").unwrap();
        (head.to_lowercase(), body.to_string())
    }

    fn header(head: &str, name: &str) -> Option<String> {
        head.lines().find_map(|l| l.strip_prefix(&format!("{name}:")).map(|v| v.trim().to_string()))
    }

    #[test]
    fn signature_matches_a_known_vector() {
        // RFC 4231, test case 2.
        assert_eq!(sign("Jefe", b"what do ya want for nothing?"), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    #[test]
    fn envelope_has_the_agreed_shape() {
        let mut db = Db::in_memory().unwrap();
        let id = finished(&mut db, "meet");
        let data = build_data(&db, &id, 1, false, false).unwrap().unwrap();
        assert!(data.get("transcript_text").is_none());
        let body = envelope(MEETING_ENDED, "evt_1", data);
        assert_eq!(body["event"], "meeting.ended");
        assert_eq!(body["type"], body["event"]);
        assert!(body["created_at"].as_str().unwrap().ends_with('Z'));
        let m = &body["data"]["meeting"];
        assert_eq!((m["id"].as_str(), m["title"].as_str(), m["platform"].as_str()), (Some(id.as_str()), Some("Semanal"), Some("meet")));
        assert_eq!(m["started_at"], "2023-11-14T22:13:20Z");
        assert_eq!((m["duration_s"].clone(), m["segments"].clone(), m["revision"].clone(), m["interrupted"].clone()), (json!(125), json!(1), json!(1), json!(false)));
        assert_eq!(m["participants"][0], json!({"name": "Ana", "speaker_key": "d1", "talk_s": 3}));

        let with = build_data(&db, &id, 2, true, true).unwrap().unwrap();
        assert!(with["transcript_text"].as_str().unwrap().contains("Bom dia."));
        assert_eq!(with["meeting"]["interrupted"], true);
    }

    #[test]
    fn dictations_and_missing_meetings_have_no_body() {
        let mut db = Db::in_memory().unwrap();
        let id = finished(&mut db, "dictation");
        assert!(build_data(&db, &id, 1, false, false).unwrap().is_none());
        assert!(build_data(&db, "nope", 1, false, false).unwrap().is_none());
    }

    #[test]
    fn only_enabled_subscribers_with_an_address_get_an_event() {
        let ended = cfg("http://a");
        let started = WebhookConfig { events: vec![MEETING_STARTED.into()], ..cfg("http://b") };
        let off = WebhookConfig { enabled: false, ..cfg("http://c") };
        let blank = cfg("  ");
        let all = [ended, started, off, blank];
        let urls = |event| subscribers(&all, event, false).iter().map(|c| c.url.clone()).collect::<Vec<_>>();
        assert_eq!(urls(MEETING_ENDED), ["http://a"]);
        assert_eq!(urls(MEETING_STARTED), ["http://b"]);
        assert!(urls(TEST).is_empty());
    }

    #[test]
    fn an_interrupted_ending_reaches_only_those_that_asked() {
        let plain = cfg("http://a");
        let opted = WebhookConfig { interrupted: true, ..cfg("http://b") };
        let all = [plain, opted];
        let urls = |interrupted| subscribers(&all, MEETING_ENDED, interrupted).iter().map(|c| c.url.clone()).collect::<Vec<_>>();
        assert_eq!(urls(false), ["http://a", "http://b"]);
        assert_eq!(urls(true), ["http://b"]);
    }

    #[test]
    fn retries_after_a_server_error() {
        let (url, requests) = server(vec![500, 200]);
        let mut c = cfg(&url);
        c.headers = vec![Header { name: "Authorization".into(), value: "Bearer t".into() }];
        let body = r#"{"a":1}"#;
        let status = deliver(&c, MEETING_ENDED, "evt_1", body, &[Duration::from_millis(10), Duration::from_millis(10)]);
        assert_eq!(status, Ok(200));
        for _ in 0..2 {
            let (head, sent) = split(&requests.recv().unwrap());
            assert_eq!(sent, body);
            assert_eq!(header(&head, "x-entmoot-event").as_deref(), Some("meeting.ended"));
            assert_eq!(header(&head, "x-entmoot-delivery").as_deref(), Some("evt_1"));
            assert_eq!(header(&head, "authorization").as_deref(), Some("bearer t"));
            assert_eq!(header(&head, "x-entmoot-signature"), Some(format!("sha256={}", sign("whsec_x", body.as_bytes()))));
            assert!(!head.contains("x-hub-signature") && !head.contains("x-webhook-"));
        }
    }

    #[test]
    fn retries_a_503_but_not_a_404_or_a_redirect() {
        let delays = [Duration::from_millis(5)];
        let (url, requests) = server(vec![503, 200]);
        assert_eq!(deliver(&cfg(&url), MEETING_ENDED, "e", "{}", &delays), Ok(200));
        assert_eq!(requests.iter().take(2).count(), 2);

        for status in [404u16, 302] {
            let (url, requests) = server(vec![status, 200]);
            assert_eq!(deliver(&cfg(&url), MEETING_ENDED, "e", "{}", &delays), Err(format!("O destino respondeu {status}")));
            assert!(requests.recv().unwrap().starts_with("POST"));
            assert!(requests.recv_timeout(Duration::from_millis(100)).is_err(), "{status} must not be sent again");
        }
    }

    #[test]
    fn gives_up_after_the_last_attempt() {
        let (url, requests) = server(vec![500, 500]);
        let status = deliver(&cfg(&url), MEETING_ENDED, "evt_1", "{}", &[Duration::from_millis(10)]);
        assert_eq!(status, Err("O destino respondeu 500".into()));
        assert_eq!(requests.iter().take(2).count(), 2);
    }

    #[test]
    fn the_test_reports_the_real_status() {
        let (url, _requests) = server(vec![202]);
        assert_eq!(send_test(&cfg(&url)), Ok(202));
    }

    #[test]
    fn refuses_other_schemes() {
        assert!(send_test(&cfg("file:///etc/passwd")).is_err());
        assert!(send_test(&cfg("")).is_err());
        assert!(send_test(&cfg("http://")).is_err());
    }

    #[test]
    fn refuses_reserved_and_malformed_headers() {
        let with = |name: &str, value: &str| WebhookConfig { headers: vec![Header { name: name.into(), value: value.into() }], ..cfg("http://127.0.0.1:1/") };
        for name in ["Content-Type", "content-length", "HOST", "X-Entmoot-Event", "x-entmoot-signature"] {
            assert!(validate(&with(name, "x")).unwrap_err().contains("reservado"), "{name}");
        }
        assert!(validate(&with("Bad Name", "x")).unwrap_err().contains("inválido"));
        assert!(validate(&with("X-Ok", "a\r\nX-Evil: 1")).unwrap_err().contains("quebra de linha"));
        assert!(validate(&with("Authorization", "Bearer t")).is_ok());
        // Provider names are not special: the receiver's headers are the user's to set.
        assert!(validate(&with("X-Hub-Signature-256", "x")).is_ok());
        // Nothing is sent for a header that is refused.
        assert!(send_test(&with("Content-Type", "text/plain")).is_err());
    }

    #[test]
    fn the_url_is_shown_without_credentials() {
        assert_eq!(redact("https://user:pw@example.com:8443/hook/a?token=s3cret#f"), "https://example.com:8443/hook/a");
        assert_eq!(redact("http://127.0.0.1:8644/webhooks/entmoot"), "http://127.0.0.1:8644/webhooks/entmoot");
        let err = send_test(&cfg("http://127.0.0.1:1/x?token=s3cret")).unwrap_err();
        assert!(!err.contains("s3cret"), "{err}");
    }

    fn hermes(url: &str) -> WebhookConfig {
        WebhookConfig {
            signature_header: "X-Webhook-Signature-V2".into(),
            signature_payload: "{timestamp}.{body}".into(),
            signature_prefix: String::new(),
            headers: vec![Header { name: "X-Webhook-Timestamp".into(), value: "{timestamp}".into() }],
            ..cfg(url)
        }
    }

    fn github(url: &str) -> WebhookConfig {
        WebhookConfig { signature_header: "X-Hub-Signature-256".into(), signature_payload: "{body}".into(), signature_prefix: "sha256=".into(), ..cfg(url) }
    }

    fn openbot(url: &str) -> WebhookConfig {
        WebhookConfig {
            signature_header: "X-OpenBot-Signature".into(),
            signature_payload: "{timestamp}.{delivery_id}.{body}".into(),
            signature_prefix: "sha256=".into(),
            headers: vec![
                Header { name: "X-OpenBot-Timestamp".into(), value: "{timestamp}".into() },
                Header { name: "X-OpenBot-Delivery-Id".into(), value: "{delivery_id}".into() },
            ],
            ..cfg(url)
        }
    }

    /// Delivers once and returns the lowercased head and the body.
    fn sent(c: &WebhookConfig, body: &str) -> (String, String) {
        let (url, requests) = server(vec![200]);
        deliver(&WebhookConfig { url, ..c.clone() }, MEETING_ENDED, "evt_1", body, &[]).unwrap();
        split(&requests.recv().unwrap())
    }

    /// HMAC-SHA256 computed here by hand (RFC 2104) so the check does not lean on `sign`.
    fn reference_hmac(key: &str, message: &str) -> Vec<u8> {
        use sha2::Digest;
        let mut k = [0u8; 64];
        k[..key.len()].copy_from_slice(key.as_bytes());
        let pad = |x: u8| k.iter().map(|b| b ^ x).collect::<Vec<u8>>();
        let inner = Sha256::digest([pad(0x36), message.as_bytes().to_vec()].concat());
        Sha256::digest([pad(0x5c), inner.to_vec()].concat()).to_vec()
    }

    fn reference_hex(key: &str, message: &str) -> String {
        reference_hmac(key, message).iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn the_hermes_preset_signs_the_timestamp_and_the_body() {
        let (head, body) = sent(&hermes(""), r#"{"a":1}"#);
        let ts = header(&head, "x-webhook-timestamp").unwrap();
        assert_eq!(header(&head, "x-entmoot-timestamp"), Some(ts.clone()));
        assert_eq!(header(&head, "x-webhook-signature-v2"), Some(reference_hex("whsec_x", &format!("{ts}.{body}"))));
        assert!(!head.contains("x-hub-signature"));
    }

    #[test]
    fn the_github_preset_signs_the_body() {
        let (head, body) = sent(&github(""), r#"{"a":1}"#);
        assert_eq!(header(&head, "x-hub-signature-256"), Some(format!("sha256={}", reference_hex("whsec_x", &body))));
        assert!(!head.contains("x-webhook-"));
    }

    #[test]
    fn the_openbot_preset_signs_timestamp_delivery_and_body() {
        let (head, body) = sent(&openbot(""), r#"{"a":1}"#);
        let ts = header(&head, "x-openbot-timestamp").unwrap();
        assert_eq!(header(&head, "x-openbot-delivery-id").as_deref(), Some("evt_1"));
        assert_eq!(header(&head, "x-openbot-signature"), Some(format!("sha256={}", reference_hex("whsec_x", &format!("{ts}.evt_1.{body}")))));
    }

    #[test]
    fn base64_encoding_and_the_signature_variable() {
        let c = WebhookConfig {
            signature_header: "X-Sig".into(),
            signature_payload: "{event}:{body}".into(),
            signature_prefix: "v1=".into(),
            signature_encoding: SignatureEncoding::Base64,
            headers: vec![Header { name: "Authorization".into(), value: "Sig {signature}".into() }],
            ..cfg("")
        };
        let (head, body) = sent(&c, "{}");
        let mac = reference_hmac("whsec_x", &format!("meeting.ended:{body}"));
        let expected = format!("v1={}", base64(&mac));
        // 32 bytes encode to 44 characters ending in one padding sign.
        assert!(expected.len() == 47 && expected.ends_with('='));
        // The head is lowercased by `split`, so the comparison is too.
        assert_eq!(header(&head, "x-sig"), Some(expected.to_lowercase()));
        assert_eq!(header(&head, "authorization"), Some(format!("Sig {expected}").to_lowercase()));
    }

    #[test]
    fn base64_matches_known_values() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn templates_fill_known_variables_and_escape_braces() {
        let vars = [("a", "1"), ("b", "2")];
        assert_eq!(render("{a}.{b}.{a}", &vars).unwrap(), "1.2.1");
        assert_eq!(render("plain", &vars).unwrap(), "plain");
        assert_eq!(render("{{a}} {{ {a} }}", &vars).unwrap(), "{a} { 1 }");
        let e = render("x{nope}", &vars).unwrap_err();
        assert!(e.contains("{nope}") && e.contains("{a}"), "{e}");
        assert!(render("{a", &vars).is_err());
        assert!(render("a}", &vars).is_err());
        assert!(render("{}", &vars).is_err());
    }

    #[test]
    fn a_literal_brace_reaches_the_receiver() {
        let c = WebhookConfig { headers: vec![Header { name: "X-Lit".into(), value: "{{{event}}}".into() }], ..cfg("") };
        let (head, _) = sent(&c, "{}");
        assert_eq!(header(&head, "x-lit").as_deref(), Some("{meeting.ended}"));
    }

    #[test]
    fn refuses_unknown_variables_and_clashing_names() {
        let ok = cfg("http://127.0.0.1:1/");
        let err = validate(&WebhookConfig { headers: vec![Header { name: "X-A".into(), value: "{body}".into() }], ..ok.clone() }).unwrap_err();
        assert!(err.contains("{body}") && err.contains("X-A"), "{err}");
        let err = validate(&WebhookConfig { signature_header: "X-S".into(), signature_payload: "{signature}".into(), ..ok.clone() }).unwrap_err();
        assert!(err.contains("{signature}"), "{err}");
        let sig = |name: &str| WebhookConfig { signature_header: name.into(), ..ok.clone() };
        assert!(validate(&sig("X-Entmoot-Signature")).unwrap_err().contains("reservado"));
        assert!(validate(&sig("Bad Name")).unwrap_err().contains("inválido"));
        let h = |name: &str| Header { name: name.into(), value: "v".into() };
        let err = validate(&WebhookConfig { headers: vec![h("X-S")], ..sig("x-s") }).unwrap_err();
        assert!(err.contains("assinatura"), "{err}");
        let err = validate(&WebhookConfig { headers: vec![h("X-A"), h("x-a")], ..ok.clone() }).unwrap_err();
        assert!(err.contains("mais de uma vez"), "{err}");
        assert!(validate(&WebhookConfig { signature_payload: String::new(), ..sig("X-S") }).is_err());
        assert!(send_test(&WebhookConfig { signature_payload: "{x}".into(), ..sig("X-S") }).is_err());
    }

    #[test]
    fn webhooks_saved_before_the_signature_was_configurable_keep_hermes() {
        let old = r#"{"id":"w","name":"n","url":"http://h/","events":["meeting.ended"],"secret":"s","headers":[{"name":"Authorization","value":"Bearer t"}],"include_transcript":false,"enabled":true,"interrupted":false}"#;
        let c: WebhookConfig = serde_json::from_str(old).unwrap();
        assert_eq!((c.signature_header.as_str(), c.signature_payload.as_str(), c.signature_prefix.as_str(), c.signature_encoding), ("X-Webhook-Signature-V2", "{timestamp}.{body}", "", SignatureEncoding::Hex));
        assert_eq!(c.headers, [Header { name: "Authorization".into(), value: "Bearer t".into() }, Header { name: "X-Webhook-Timestamp".into(), value: "{timestamp}".into() }]);
        assert!(validate(&c).is_ok());
        // The migrated one signs just as the old code did.
        let (head, _) = sent(&WebhookConfig { url: String::new(), ..c }, "{}");
        assert!(header(&head, "x-webhook-signature-v2").is_some() && header(&head, "x-webhook-timestamp").is_some());

        // Saved again, it has the field, and an empty one stays empty.
        let again: WebhookConfig = serde_json::from_str(&serde_json::to_string(&WebhookConfig { signature_header: String::new(), ..cfg("http://h/") }).unwrap()).unwrap();
        assert!(again.signature_header.is_empty() && again.headers.is_empty());
        // A stray field is no reason to refuse the whole file.
        assert!(serde_json::from_str::<WebhookConfig>(r#"{"signature_header":"","x":1}"#).is_ok());
    }

    #[test]
    fn no_configurable_signature_without_a_secret_or_a_header_name() {
        let (head, _) = sent(&WebhookConfig { secret: String::new(), ..hermes("") }, "{}");
        assert!(!head.contains("signature"));
        assert!(header(&head, "x-webhook-timestamp").is_some());
        let (head, _) = sent(&WebhookConfig { signature_header: String::new(), ..hermes("") }, "{}");
        assert!(header(&head, "x-entmoot-signature").is_some());
        assert!(!head.contains("x-webhook-signature"));
    }

    #[test]
    fn without_a_secret_nothing_is_signed() {
        let (url, requests) = server(vec![200]);
        let unsigned = WebhookConfig { secret: String::new(), ..cfg(&url) };
        deliver(&unsigned, MEETING_ENDED, "evt_1", "{}", &[]).unwrap();
        let (head, _) = split(&requests.recv().unwrap());
        assert!(!head.contains("signature"));
        assert!(header(&head, "x-entmoot-timestamp").is_some());
    }

    fn temp_db(name: &str) -> (PathBuf, Db) {
        let dir = std::env::temp_dir().join(format!("entmoot-webhook-{name}-{}", Uuid::new_v4()));
        let path = dir.join("entmoot.db");
        let db = Db::open(&path).unwrap();
        (path, db)
    }

    #[test]
    fn dispatcher_sends_the_ending_and_counts_revisions() {
        let (path, mut db) = temp_db("end");
        let id = finished(&mut db, "meet");
        let (url, requests) = server(vec![200, 200]);
        let dispatcher = Dispatcher::with_delays(path.clone(), vec![]);
        dispatcher.set_webhooks(vec![cfg(&url)]);
        dispatcher.meeting_ended(&id, false);
        dispatcher.meeting_ended(&id, false);
        let mut revisions = Vec::new();
        for _ in 0..2 {
            let (_, body) = split(&requests.recv_timeout(Duration::from_secs(5)).unwrap());
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["event"], "meeting.ended");
            revisions.push(body["data"]["meeting"]["revision"].as_u64().unwrap());
        }
        // One lane per webhook keeps the order.
        assert_eq!(revisions, [1, 2]);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn dispatcher_sends_the_start() {
        let (path, mut db) = temp_db("start");
        let id = finished(&mut db, "meet");
        let (url, requests) = server(vec![200]);
        let started = WebhookConfig { events: vec![MEETING_STARTED.into()], ..cfg(&url) };
        let dispatcher = Dispatcher::with_delays(path.clone(), vec![]);
        dispatcher.set_webhooks(vec![started]);
        dispatcher.meeting_started(&id);
        let (head, body) = split(&requests.recv_timeout(Duration::from_secs(5)).unwrap());
        assert_eq!(header(&head, "x-entmoot-event").as_deref(), Some("meeting.started"));
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["event"], "meeting.started");
        assert_eq!(body["data"]["meeting"]["id"], id);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn dispatcher_sends_an_interrupted_ending_only_to_those_that_asked() {
        let (path, mut db) = temp_db("interrupted");
        let id = finished(&mut db, "meet");
        let (plain_url, plain) = server(vec![200]);
        let (opted_url, opted) = server(vec![200]);
        let dispatcher = Dispatcher::with_delays(path.clone(), vec![]);
        dispatcher.set_webhooks(vec![
            WebhookConfig { id: "plain".into(), ..cfg(&plain_url) },
            WebhookConfig { id: "opted".into(), interrupted: true, ..cfg(&opted_url) },
        ]);
        dispatcher.meeting_ended(&id, true);
        let (_, body) = split(&opted.recv_timeout(Duration::from_secs(5)).unwrap());
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!((body["event"].clone(), body["data"]["meeting"]["interrupted"].clone()), (json!("meeting.ended"), json!(true)));
        assert!(plain.recv_timeout(Duration::from_millis(300)).is_err());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn a_dead_endpoint_does_not_hold_up_another() {
        let (path, mut db) = temp_db("lanes");
        let id = finished(&mut db, "meet");
        // Accepts and never answers, so its lane is stuck until the timeout.
        let stuck = TcpListener::bind("127.0.0.1:0").unwrap();
        let stuck_url = format!("http://{}/", stuck.local_addr().unwrap());
        std::thread::spawn(move || {
            let _held: Vec<_> = stuck.incoming().take(8).collect();
            std::thread::sleep(Duration::from_secs(30));
        });
        let (url, requests) = server(vec![200]);
        let dispatcher = Dispatcher::with_delays(path.clone(), vec![]);
        dispatcher.set_webhooks(vec![WebhookConfig { id: "stuck".into(), ..cfg(&stuck_url) }, WebhookConfig { id: "fine".into(), ..cfg(&url) }]);
        dispatcher.meeting_ended(&id, false);
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }
}
