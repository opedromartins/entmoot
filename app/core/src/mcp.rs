//! A Model Context Protocol server over stdio, so an AI agent can look things
//! up in the stored meetings. It only reads: the database opens read-only, and
//! no tool changes or deletes anything.
//!
//! The protocol is JSON-RPC 2.0, one message per line. Nothing but protocol may
//! go to stdout; logs go to stderr.

use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::{Db, MeetingFilter, MeetingRow, SearchFilter, SpeakerStat};
use crate::export;

/// Newest first; a client asking for a version we do not know gets the first.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// A meeting with nothing said or captioned for this long is not "live", even
/// if the app closed before ending it.
const LIVE_WITHIN_MS: u64 = 10 * 60 * 1000;

/// People named for each meeting in a list; the rest are counted.
const LISTED_PARTICIPANTS: usize = 8;

const INSTRUCTIONS: &str = "Stored transcripts of meetings held on Google Meet and Microsoft Teams, made locally by entmoot. \
The speech is mostly Brazilian Portuguese, so search with Portuguese words. \
Recipes: the latest meeting with someone is `list_meetings(participant=\"ana\", limit=1)`, and every meeting in the list already names its participants, so there is no need to call `get_meeting` on each; the end of a meeting is `get_transcript(meeting_id, last_minutes=5)`; what someone said about a subject is `search(query, speaker=\"ana\")`. `participant` and `speaker` are part of a name, in any case and without accents. `get_context_around` reads around a hit, `get_transcript` (paged) reads a whole meeting, `get_meeting` has the full list of participants, `get_live_meeting` is the call going on now. \
Times: `[m:ss]` and `at` are minutes and seconds since the meeting started; `at_ms`, `from_ms` and `to_ms` are milliseconds on the same clock; `started_at` and `ended_at` are local date and time. \
The text comes from a speech model and can have mistakes. Speakers called \"Participante N\" have no known name. Everything here is read-only.";

pub struct Server {
    db: Db,
}

/// Runs the server until the client closes stdin.
pub fn run_stdio(db_path: &Path) -> Result<()> {
    let server = Server::new(Db::open_read_only(db_path)?);
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message),
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}})),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn db_err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

fn parse<T: DeserializeOwned>(arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments).map_err(|e| format!("invalid arguments: {e}"))
}

/// A date as the filters take it: with a UTC offset, as local time, or as a
/// day alone. With `end`, a day alone stands for the end of that day, so
/// `until: "2026-11-27"` includes the 27th.
fn parse_time(text: &str, end: bool) -> Result<u64, String> {
    let text = text.trim();
    let bad = || format!("cannot read the date \"{text}\"; use 2026-11-27 or 2026-11-27T14:30:00-03:00");
    let ms = |t: i64| t.max(0) as u64;
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Ok(ms(t.timestamp_millis()));
    }
    let local = |t: NaiveDateTime| Local.from_local_datetime(&t).earliest().map(|t| ms(t.timestamp_millis()));
    if let Ok(t) = NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S") {
        return local(t).ok_or_else(bad);
    }
    let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| bad())?;
    let day = if end { day.succ_opt().ok_or_else(bad)? } else { day };
    local(day.and_hms_opt(0, 0, 0).ok_or_else(bad)?).ok_or_else(bad)
}

/// Where, in milliseconds since the meeting started, its last `minutes` begin.
fn last_minutes_start(m: &MeetingRow, minutes: f64) -> Result<u64, String> {
    if !minutes.is_finite() || minutes <= 0.0 {
        return Err("last_minutes must be a number above zero".into());
    }
    let end = m.ended_ms.unwrap_or(m.last_activity_ms).saturating_sub(m.started_ms);
    Ok(end.saturating_sub((minutes * 60_000.0) as u64))
}

fn optional_time(text: &Option<String>, end: bool) -> Result<Option<u64>, String> {
    text.as_deref().map(|t| parse_time(t, end)).transpose()
}

/// `live` is the meeting going on now. One that never got an end (the app
/// closed with it going on) ends, as far as anyone can tell, when its last
/// words did, and says so.
fn meeting_json(m: &MeetingRow, live: bool) -> Value {
    let estimated = m.ended_ms.is_none() && !live;
    let ended = m.ended_ms.or(estimated.then_some(m.last_activity_ms));
    json!({
        "id": m.id,
        "platform": m.platform,
        "title": export::meeting_name(m),
        "code": m.code,
        "started_at": export::iso(m.started_ms),
        "ended_at": ended.map(export::iso),
        "end_estimated": estimated,
        "in_progress": live,
        "duration_min": ended.unwrap_or(m.last_activity_ms).saturating_sub(m.started_ms) / 60_000,
        "segments": m.segments,
    })
}

/// The people by how much they spoke; with `cap`, only that many.
fn people_json(stats: &[SpeakerStat], cap: usize) -> Vec<Value> {
    stats.iter().take(cap).map(|s| json!({"name": s.speaker, "lines": s.segments})).collect()
}

/// A line of the transcript or of the platform's captions, or a chat message.
struct Row {
    /// Only the transcript's lines have one.
    id: Option<i64>,
    start_ms: u64,
    key: String,
    speaker: String,
    text: String,
    /// Written in the chat, not said.
    chat: bool,
}

impl Row {
    fn line(&self, meeting_start: u64) -> String {
        let id = self.id.map_or(String::new(), |id| format!("#{id} "));
        let text = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let chat = if self.chat { " (chat)" } else { "" };
        format!("{id}[{}] {}{chat}: {text}", export::clock(self.start_ms, meeting_start), self.speaker)
    }

    fn at_ms(&self, meeting_start: u64) -> u64 {
        self.start_ms.saturating_sub(meeting_start)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Transcript,
    Captions,
}

impl Source {
    fn from(name: &Option<String>) -> Result<Self, String> {
        match name.as_deref() {
            None | Some("transcript") => Ok(Source::Transcript),
            Some("captions") => Ok(Source::Captions),
            Some(other) => Err(format!("source must be \"transcript\" or \"captions\", not \"{other}\"")),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Source::Transcript => "transcript",
            Source::Captions => "captions",
        }
    }
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties, "required": required})
}

fn tool(name: &str, description: &str, input: Value) -> Value {
    json!({"name": name, "description": description, "inputSchema": input, "annotations": {"readOnlyHint": true, "openWorldHint": false}})
}

fn tools() -> Value {
    let date = "A date and time with offset (2026-11-27T14:30:00-03:00), a local one (2026-11-27T14:30:00) or a day (2026-11-27).";
    let source = json!({"type": "string", "enum": ["transcript", "captions"], "description": "\"transcript\" is what the local speech model heard (default). \"captions\" is what the meeting platform itself showed, when it was on."});
    json!([
        tool(
            "list_meetings",
            "List stored meetings, newest first, with id, platform, title, start, end, duration, number of spoken lines and who took part (the most talkative first), so there is no need to look each one up. `participant` finds the meetings someone was in. Dictations are left out unless asked for.",
            schema(
                json!({
                    "platform": {"type": "string", "enum": ["meet", "teams", "dictation"], "description": "Only meetings on this platform."},
                    "since": {"type": "string", "description": format!("Meetings that started at or after this. {date}")},
                    "until": {"type": "string", "description": format!("Meetings that started before this; a day alone includes that whole day. {date}")},
                    "title_contains": {"type": "string", "description": "Text in the title or meeting code, in any case."},
                    "participant": {"type": "string", "description": "Only meetings where someone with this in their name spoke or was captioned. Part of a name, any case, accents ignored: \"joao\" finds \"João\"."},
                    "include_participants": {"type": "boolean", "description": "Name who took part in each meeting (default true)."},
                    "include_dictations": {"type": "boolean", "description": "Also list dictations (default false)."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Default 20."},
                    "offset": {"type": "integer", "minimum": 0, "description": "Skip this many, for the next page."}
                }),
                &[],
            ),
        ),
        tool(
            "get_meeting",
            "A meeting's details and who took part, with each person's number of lines and speaking time. It does not include the text: use get_transcript for that.",
            schema(json!({"meeting_id": {"type": "string"}}), &["meeting_id"]),
        ),
        tool(
            "get_transcript",
            "The text of a meeting, one line per utterance as `#segment_id [m:ss] Speaker: text`, in order. Messages written in the meeting's chat come in between, as `#segment_id [m:ss] Speaker (chat): text`, with either source. Paged: a long meeting has well over a thousand lines, so use `speaker`, `from_ms` and `to_ms` to narrow it and `offset` to go on.",
            schema(
                json!({
                    "meeting_id": {"type": "string"},
                    "source": source,
                    "speaker": {"type": "string", "description": "Only this person: part of their name, in any case, or their speaker_key from get_meeting."},
                    "from_ms": {"type": "integer", "minimum": 0, "description": "From this many milliseconds after the meeting started."},
                    "to_ms": {"type": "integer", "minimum": 0, "description": "Until this many milliseconds after the meeting started."},
                    "last_minutes": {"type": "number", "exclusiveMinimum": 0, "description": "Only the last this many minutes of the meeting (fractions allowed), counted back from its end. Instead of from_ms and to_ms."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "description": "Default 400."},
                    "offset": {"type": "integer", "minimum": 0}
                }),
                &["meeting_id"],
            ),
        ),
        tool(
            "search",
            "Find words in what was said or written in the chat (`chat` true), across all meetings or in one. Each word typed must begin a word of the line (\"requis\" finds \"requisição\"); accents and case do not matter. Newest meeting first. Follow a hit with get_context_around.",
            schema(
                json!({
                    "query": {"type": "string"},
                    "meeting_id": {"type": "string", "description": "Only this meeting."},
                    "participant": {"type": "string", "description": "Only meetings where someone with this in their name took part; every match of the query in them counts. Part of a name, any case, accents ignored."},
                    "speaker": {"type": "string", "description": "Only what someone with this in their name said. Part of a name, any case, accents ignored. \"eu\", \"me\" or \"você\" is the person using entmoot (the microphone), whether or not their name is known: \"where did I say X\"."},
                    "since": {"type": "string", "description": format!("Meetings that started at or after this (the date of the meeting, not of each line). {date}")},
                    "until": {"type": "string", "description": format!("Meetings that started before this; a day alone includes that whole day. {date}")},
                    "include_dictations": {"type": "boolean", "description": "Also search dictations (default false)."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Default 30."}
                }),
                &["query"],
            ),
        ),
        tool(
            "get_context_around",
            "The lines before and after one spoken line of a meeting, found by search: give its segment_id, or a time in the meeting instead. The line asked for is marked with `>>`.",
            schema(
                json!({
                    "meeting_id": {"type": "string"},
                    "segment_id": {"type": "integer", "description": "From search or get_transcript."},
                    "at_ms": {"type": "integer", "minimum": 0, "description": "Milliseconds after the meeting started, instead of a segment_id."},
                    "before": {"type": "integer", "minimum": 0, "maximum": 50, "description": "Lines before it. Default 10."},
                    "after": {"type": "integer", "minimum": 0, "maximum": 50, "description": "Lines after it. Default 10."}
                }),
                &["meeting_id"],
            ),
        ),
        tool(
            "get_live_meeting",
            "The meeting going on right now: its details, who has spoken so far and the latest lines. Transcription trails the speech by a few seconds. Says so when there is no meeting going on.",
            schema(
                json!({
                    "last": {"type": "integer", "minimum": 1, "maximum": 200, "description": "How many of the latest lines. Default 30."},
                    "last_minutes": {"type": "number", "exclusiveMinimum": 0, "description": "Instead of `last`: every line of the last this many minutes (at most 400)."}
                }),
                &[],
            ),
        ),
        tool(
            "export_meeting",
            "A whole meeting as Markdown: title, date, participants, and the text grouped by speaker. Long meetings give a very long answer; get_transcript pages through them instead.",
            schema(json!({"meeting_id": {"type": "string"}, "source": source}), &["meeting_id"]),
        ),
    ])
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListMeetings {
    platform: Option<String>,
    since: Option<String>,
    until: Option<String>,
    title_contains: Option<String>,
    participant: Option<String>,
    include_participants: Option<bool>,
    include_dictations: bool,
    limit: Option<u64>,
    offset: u64,
}

#[derive(Deserialize)]
struct MeetingArg {
    meeting_id: String,
}

#[derive(Deserialize)]
struct GetTranscript {
    meeting_id: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    speaker: Option<String>,
    #[serde(default)]
    from_ms: Option<u64>,
    #[serde(default)]
    to_ms: Option<u64>,
    #[serde(default)]
    last_minutes: Option<f64>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    offset: u64,
}

#[derive(Deserialize)]
struct Search {
    query: String,
    #[serde(default)]
    meeting_id: Option<String>,
    #[serde(default)]
    participant: Option<String>,
    #[serde(default)]
    speaker: Option<String>,
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    until: Option<String>,
    #[serde(default)]
    include_dictations: bool,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Deserialize)]
struct ContextAround {
    meeting_id: String,
    #[serde(default)]
    segment_id: Option<i64>,
    #[serde(default)]
    at_ms: Option<u64>,
    #[serde(default)]
    before: Option<u64>,
    #[serde(default)]
    after: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct LiveMeeting {
    last: Option<u64>,
    last_minutes: Option<f64>,
}

#[derive(Deserialize)]
struct Export {
    meeting_id: String,
    #[serde(default)]
    source: Option<String>,
}

impl Server {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The answer to one message; none for a notification.
    pub fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A reply to something we never asked is ignored.
            if message.get("result").is_some() || message.get("error").is_some() {
                return None;
            }
            return Some(reply(id.unwrap_or(Value::Null), Err((-32600, "invalid request".into()))));
        };
        // Notifications (initialized, cancelled…) have no id and no answer.
        let id = id?;
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => Ok(self.call(&params)),
            other => Err((-32601, format!("method not found: {other}"))),
        };
        Some(reply(id, result))
    }

    fn initialize(&self, params: &Value) -> Value {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = PROTOCOL_VERSIONS.iter().find(|v| Some(**v) == asked).unwrap_or(&PROTOCOL_VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "entmoot", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        })
    }

    /// A failed tool is still an answer: the agent reads the message and tries again.
    fn call(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(a) => a.clone(),
        };
        match self.run_tool(name, arguments) {
            Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
            Err(text) => json!({"content": [{"type": "text", "text": text}], "isError": true}),
        }
    }

    pub fn run_tool(&self, name: &str, arguments: Value) -> Result<String, String> {
        match name {
            "list_meetings" => self.list_meetings(parse(arguments)?),
            "get_meeting" => self.get_meeting(&parse::<MeetingArg>(arguments)?.meeting_id),
            "get_transcript" => self.get_transcript(parse(arguments)?),
            "search" => self.search(parse(arguments)?),
            "get_context_around" => self.get_context_around(parse(arguments)?),
            "get_live_meeting" => self.get_live_meeting(parse(arguments)?),
            "export_meeting" => self.export_meeting(parse(arguments)?),
            other => Err(format!("unknown tool: {other}")),
        }
    }

    /// The id of the meeting going on, if any.
    fn live_id(&self) -> Option<String> {
        self.db.live_meeting(now_ms(), LIVE_WITHIN_MS).ok().flatten().map(|m| m.id)
    }

    fn meeting(&self, id: &str) -> Result<MeetingRow, String> {
        self.db.meeting(id).map_err(db_err)?.ok_or_else(|| format!("meeting not found: {id} (list_meetings gives the ids)"))
    }

    /// The lines of a source, with the chat in between either way: it is
    /// kept with the transcript.
    fn rows(&self, m: &MeetingRow, source: Source) -> Result<Vec<Row>, String> {
        let transcript = self.db.transcript(&m.id).map_err(db_err)?;
        let line = |s: crate::db::SegmentRow| Row { id: Some(s.id), start_ms: s.start_ms, key: s.speaker_key, speaker: s.speaker, text: s.text, chat: s.chat };
        Ok(match source {
            Source::Transcript => transcript.into_iter().map(line).collect(),
            Source::Captions => {
                let mut rows: Vec<Row> = self
                    .db
                    .captions(&m.id)
                    .map_err(db_err)?
                    .into_iter()
                    .map(|c| Row { id: None, start_ms: c.first_ms, key: c.device_id, speaker: c.speaker.unwrap_or_else(|| "Participante".into()), text: c.text, chat: false })
                    .collect();
                rows.extend(transcript.into_iter().filter(|s| s.chat).map(line));
                rows.sort_by_key(|r| r.start_ms);
                rows
            }
        })
    }

    fn participants(&self, m: &MeetingRow) -> Result<Value, String> {
        let stats = self.db.speaker_stats(&m.id).map_err(db_err)?;
        Ok(stats
            .iter()
            .map(|s| json!({"name": s.speaker, "speaker_key": s.speaker_key, "lines": s.segments, "speaking_s": s.speaking_ms / 1000, "streams": s.streams}))
            .collect())
    }

    fn list_meetings(&self, a: ListMeetings) -> Result<String, String> {
        let limit = a.limit.unwrap_or(20).clamp(1, 100);
        let filter = MeetingFilter {
            platform: a.platform,
            since_ms: optional_time(&a.since, false)?,
            until_ms: optional_time(&a.until, true)?,
            title_contains: a.title_contains.filter(|t| !t.trim().is_empty()),
            participant: a.participant,
            include_dictations: a.include_dictations,
            // One more, to know whether there is a next page.
            limit: Some(limit + 1),
            offset: a.offset,
        };
        let mut meetings = self.db.meetings_filtered(&filter).map_err(db_err)?;
        let more = meetings.len() as u64 > limit;
        meetings.truncate(limit as usize);

        let ids: Vec<String> = meetings.iter().map(|m| m.id.clone()).collect();
        let stats = if a.include_participants.unwrap_or(true) { Some(self.db.speaker_stats_for(&ids).map_err(db_err)?) } else { None };
        let live = self.live_id();
        let listed: Vec<Value> = meetings
            .iter()
            .map(|m| {
                let mut out = meeting_json(m, live.as_deref() == Some(m.id.as_str()));
                if let Some(people) = stats.as_ref().and_then(|s| s.get(&m.id)) {
                    out["participants"] = json!(people_json(people, LISTED_PARTICIPANTS));
                    if people.len() > LISTED_PARTICIPANTS {
                        out["more_participants"] = json!(people.len() - LISTED_PARTICIPANTS);
                    }
                }
                out
            })
            .collect();
        Ok(json!({"meetings": listed, "next_offset": more.then_some(a.offset + limit)}).to_string())
    }

    fn get_meeting(&self, id: &str) -> Result<String, String> {
        let m = self.meeting(id)?;
        let mut out = meeting_json(&m, self.live_id().as_deref() == Some(m.id.as_str()));
        out["participants"] = self.participants(&m)?;
        out["caption_lines"] = json!(self.db.captions(&m.id).map_err(db_err)?.len());
        out["chat_messages"] = json!(self.db.transcript(&m.id).map_err(db_err)?.iter().filter(|s| s.chat).count());
        Ok(out.to_string())
    }

    fn get_transcript(&self, a: GetTranscript) -> Result<String, String> {
        let m = self.meeting(&a.meeting_id)?;
        let source = Source::from(&a.source)?;
        let mut from_ms = a.from_ms;
        if let Some(minutes) = a.last_minutes {
            if a.from_ms.is_some() || a.to_ms.is_some() {
                return Err("use last_minutes or from_ms and to_ms, not both".into());
            }
            from_ms = Some(last_minutes_start(&m, minutes)?);
        }
        let mut rows = self.rows(&m, source)?;
        if let Some(who) = a.speaker.as_deref().map(str::trim).filter(|w| !w.is_empty()) {
            let lower = who.to_lowercase();
            let me = crate::db::is_me(&crate::db::fold(who));
            rows.retain(|r| r.key == who || (me && r.key == "me") || r.speaker.to_lowercase().contains(&lower));
        }
        rows.retain(|r| {
            let at = r.at_ms(m.started_ms);
            from_ms.map_or(true, |from| at >= from) && a.to_ms.map_or(true, |to| at <= to)
        });

        let (total, offset, limit) = (rows.len(), a.offset as usize, a.limit.unwrap_or(400).clamp(1, 2000) as usize);
        let name = export::meeting_name(&m);
        if total == 0 {
            return Ok(format!("{name} · {}: no lines match.", source.name()));
        }
        if offset >= total {
            return Ok(format!("{name} · {}: only {total} lines match; offset {offset} is past the end.", source.name()));
        }
        let end = (offset + limit).min(total);
        let window = a.last_minutes.map_or(String::new(), |minutes| format!(" · the last {minutes} min"));
        let mut out = format!("{name} · {}{window} · lines {}-{end} of {total}\n", source.name(), offset + 1);
        for row in &rows[offset..end] {
            out += &row.line(m.started_ms);
            out.push('\n');
        }
        if end < total {
            out += &format!("(more: call again with offset={end})\n");
        }
        Ok(out)
    }

    fn search(&self, a: Search) -> Result<String, String> {
        let filter = SearchFilter {
            meeting_id: a.meeting_id,
            participant: a.participant,
            speaker: a.speaker,
            since_ms: optional_time(&a.since, false)?,
            until_ms: optional_time(&a.until, true)?,
            include_dictations: a.include_dictations,
            limit: Some(a.limit.unwrap_or(30).clamp(1, 200)),
        };
        let hits = self.db.search_filtered(&a.query, &filter).map_err(db_err)?;
        let mut meetings: std::collections::HashMap<String, Option<MeetingRow>> = std::collections::HashMap::new();
        let mut results = Vec::new();
        for hit in hits {
            let m = match meetings.entry(hit.meeting_id.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(self.db.meeting(&hit.meeting_id).map_err(db_err)?),
            };
            let started = m.as_ref().map_or(hit.start_ms, |m| m.started_ms);
            results.push(json!({
                "segment_id": hit.id,
                "meeting_id": hit.meeting_id,
                "meeting_title": m.as_ref().map(export::meeting_name),
                "meeting_started_at": export::iso(started),
                "at": export::clock(hit.start_ms, started),
                "at_ms": hit.start_ms.saturating_sub(started),
                "speaker": hit.speaker,
                "text": hit.text.trim(),
                "chat": hit.chat,
            }));
        }
        Ok(json!({"results": results}).to_string())
    }

    fn get_context_around(&self, a: ContextAround) -> Result<String, String> {
        let m = self.meeting(&a.meeting_id)?;
        let rows = self.rows(&m, Source::Transcript)?;
        if rows.is_empty() {
            return Err("this meeting has no transcript".into());
        }
        let target = match (a.segment_id, a.at_ms) {
            (Some(id), _) => rows.iter().position(|r| r.id == Some(id)).ok_or_else(|| format!("segment {id} is not in this meeting's transcript"))?,
            // The last line that began by then.
            (None, Some(at)) => rows.iter().rposition(|r| r.at_ms(m.started_ms) <= at).unwrap_or(0),
            (None, None) => return Err("give a segment_id or an at_ms".into()),
        };
        let before = a.before.unwrap_or(10).min(50) as usize;
        let after = a.after.unwrap_or(10).min(50) as usize;
        let (from, to) = (target.saturating_sub(before), (target + after + 1).min(rows.len()));
        let mut out = format!("{} · lines {}-{to} of {}\n", export::meeting_name(&m), from + 1, rows.len());
        for (i, row) in rows[from..to].iter().enumerate() {
            out += if from + i == target { ">> " } else { "   " };
            out += &row.line(m.started_ms);
            out.push('\n');
        }
        Ok(out)
    }

    fn get_live_meeting(&self, a: LiveMeeting) -> Result<String, String> {
        let Some(m) = self.db.live_meeting(now_ms(), LIVE_WITHIN_MS).map_err(db_err)? else {
            return Ok("No meeting is going on right now.".into());
        };
        let mut rows = self.rows(&m, Source::Transcript)?;
        let mut source = Source::Transcript;
        if rows.iter().all(|r| r.chat) {
            // Captions-only mode, or nothing transcribed yet.
            rows = self.rows(&m, Source::Captions)?;
            source = Source::Captions;
        }
        let skip = match a.last_minutes {
            Some(minutes) => {
                let from = last_minutes_start(&m, minutes)? + m.started_ms;
                let first = rows.iter().position(|r| r.start_ms >= from).unwrap_or(rows.len());
                first.max(rows.len().saturating_sub(400))
            }
            None => rows.len().saturating_sub(a.last.unwrap_or(30).clamp(1, 200) as usize),
        };
        let mut live = meeting_json(&m, true);
        live["participants"] = self.participants(&m)?;
        let mut out = format!("{live}\n\nLatest lines ({}):\n", source.name());
        for row in &rows[skip..] {
            out += &row.line(m.started_ms);
            out.push('\n');
        }
        Ok(out)
    }

    fn export_meeting(&self, a: Export) -> Result<String, String> {
        let m = self.meeting(&a.meeting_id)?;
        let captions = Source::from(&a.source)? == Source::Captions;
        export::meeting_markdown(&self.db, &m, captions).map_err(db_err)?.ok_or_else(|| "this meeting has no text from that source".into())
    }
}

fn reply(id: Value, result: Result<Value, (i32, String)>) -> Value {
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Caption, ChatMessage, MeetingInfo, Speaker};
    use crate::store::Segment;

    const START: u64 = 1_700_000_000_000;

    fn seg(at_s: u64, speaker: Speaker, text: &str) -> Segment {
        Segment { start_ms: START + at_s * 1000, end_ms: START + at_s * 1000 + 1500, stream: 1, speaker, text: text.into() }
    }

    fn ana() -> Speaker {
        Speaker::Participant { device_id: "spaces/x/devices/1".into(), name: Some("Ana".into()) }
    }

    /// One finished meeting of five lines; returns the server and the meeting's id.
    fn fixture() -> (Server, String) {
        let mut db = Db::in_memory().unwrap();
        let id = db.begin_meeting(START).unwrap();
        let lines = [
            (0, ana(), "Bom dia, vamos começar."),
            (5, Speaker::Me { name: None }, "Bom dia."),
            (65, ana(), "A migração do banco fica para amanhã."),
            (70, Speaker::Me { name: None }, "Combinado, eu cuido disso."),
            (130, ana(), "Mais alguma coisa? Então é isso."),
        ];
        for (at, speaker, text) in lines {
            db.add_segment(&id, &seg(at, speaker, text), false).unwrap();
        }
        let info = MeetingInfo { platform: "meet".into(), code: "abc".into(), title: "Meet: Semanal".into() };
        let caption = Caption { device_id: "spaces/x/devices/1".into(), speaker: Some("Ana".into()), first_ms: START, last_ms: START + 900, text: "Bom dia".into(), lang: None };
        db.finish_meeting(&id, &info, START + 140_000, &[caption]).unwrap();
        (Server::new(db), id)
    }

    fn call(server: &Server, name: &str, arguments: Value) -> Result<String, String> {
        server.run_tool(name, arguments)
    }

    fn json_of(text: Result<String, String>) -> Value {
        serde_json::from_str(&text.unwrap()).unwrap()
    }

    #[test]
    fn lists_and_describes_meetings() {
        let (server, id) = fixture();
        let list = json_of(call(&server, "list_meetings", json!({})));
        assert_eq!(list["meetings"][0]["id"], id);
        assert_eq!(list["meetings"][0]["title"], "Semanal");
        assert_eq!(list["meetings"][0]["duration_min"], 2);
        assert!(list["next_offset"].is_null());
        assert!(json_of(call(&server, "list_meetings", json!({"platform": "teams"})))["meetings"].as_array().unwrap().is_empty());
        assert_eq!(json_of(call(&server, "list_meetings", json!({"limit": 1})))["meetings"].as_array().unwrap().len(), 1);

        let meeting = json_of(call(&server, "get_meeting", json!({"meeting_id": id})));
        assert_eq!(meeting["participants"][0]["name"], "Ana");
        assert_eq!(meeting["participants"][0]["lines"], 3);
        assert_eq!(meeting["caption_lines"], 1);
        assert!(call(&server, "get_meeting", json!({"meeting_id": "nope"})).unwrap_err().contains("not found"));
    }

    #[test]
    fn reads_the_transcript_in_pages_and_by_speaker() {
        let (server, id) = fixture();
        let all = call(&server, "get_transcript", json!({"meeting_id": id})).unwrap();
        assert!(all.contains("lines 1-5 of 5"), "{all}");
        assert!(all.contains("[1:05] Ana: A migração do banco fica para amanhã."), "{all}");

        let page = call(&server, "get_transcript", json!({"meeting_id": id, "limit": 2})).unwrap();
        assert!(page.contains("lines 1-2 of 5") && page.contains("offset=2"), "{page}");
        let next = call(&server, "get_transcript", json!({"meeting_id": id, "limit": 2, "offset": 4})).unwrap();
        assert!(next.contains("lines 5-5 of 5") && !next.contains("more:"), "{next}");

        let mine = call(&server, "get_transcript", json!({"meeting_id": id, "speaker": "você"})).unwrap();
        assert!(mine.contains("of 2") && !mine.contains("Ana:"), "{mine}");
        let window = call(&server, "get_transcript", json!({"meeting_id": id, "from_ms": 60_000, "to_ms": 100_000})).unwrap();
        assert!(window.contains("of 2"), "{window}");
        let captions = call(&server, "get_transcript", json!({"meeting_id": id, "source": "captions"})).unwrap();
        assert!(captions.contains("[0:00] Ana: Bom dia") && !captions.contains('#'), "{captions}");
        assert!(call(&server, "get_transcript", json!({"meeting_id": id, "source": "x"})).is_err());
    }

    #[test]
    fn searches_and_reads_around_a_hit() {
        let (server, id) = fixture();
        let found = json_of(call(&server, "search", json!({"query": "MIGRACAO banco"})));
        let hit = &found["results"][0];
        assert_eq!((hit["meeting_id"].as_str(), hit["meeting_title"].as_str(), hit["at"].as_str()), (Some(id.as_str()), Some("Semanal"), Some("1:05")));
        assert_eq!(hit["at_ms"], 65_000);

        let around = call(&server, "get_context_around", json!({"meeting_id": id, "segment_id": hit["segment_id"], "before": 1, "after": 1})).unwrap();
        let marked: Vec<&str> = around.lines().filter(|l| l.starts_with(">> ")).collect();
        assert_eq!(marked.len(), 1);
        assert!(marked[0].contains("migração") && around.contains("Bom dia.") && around.contains("Combinado"), "{around}");
        assert!(!around.contains("Mais alguma"), "{around}");

        let by_time = call(&server, "get_context_around", json!({"meeting_id": id, "at_ms": 71_000, "before": 0, "after": 0})).unwrap();
        assert!(by_time.contains(">> ") && by_time.contains("Combinado"), "{by_time}");
        assert!(call(&server, "get_context_around", json!({"meeting_id": id})).is_err());
        assert!(call(&server, "get_context_around", json!({"meeting_id": id, "segment_id": 9999})).is_err());

        assert!(json_of(call(&server, "search", json!({"query": "migração", "until": "2001-01-01"})))["results"].as_array().unwrap().is_empty());
        assert!(call(&server, "search", json!({"query": "x", "since": "ontem"})).unwrap_err().contains("cannot read the date"));
    }

    #[test]
    fn exports_markdown() {
        let (server, id) = fixture();
        let text = call(&server, "export_meeting", json!({"meeting_id": id})).unwrap();
        assert!(text.starts_with("# Semanal\n"), "{text}");
        assert!(call(&server, "export_meeting", json!({"meeting_id": id, "source": "captions"})).unwrap().contains("Bom dia"));
    }

    #[test]
    fn the_chat_comes_among_the_lines() {
        let (server, id) = fixture();
        let message = ChatMessage { message_id: "spaces/x/messages/1".into(), sent_ms: START + 66_000, speaker: ana(), text: "Placa ABC1234".into() };
        let chat_id = server.db.add_chat(&id, &message).unwrap().unwrap().id;
        let all = call(&server, "get_transcript", json!({"meeting_id": id})).unwrap();
        assert!(all.contains("lines 1-6 of 6"), "{all}");
        assert!(all.contains(&format!("amanhã.\n#{chat_id} [1:06] Ana (chat): Placa ABC1234\n#")), "{all}");
        let captions = call(&server, "get_transcript", json!({"meeting_id": id, "source": "captions"})).unwrap();
        assert!(captions.contains("Ana (chat): Placa ABC1234"), "{captions}");
        let found = json_of(call(&server, "search", json!({"query": "placa"})));
        assert_eq!((found["results"][0]["segment_id"].as_i64(), found["results"][0]["chat"].as_bool()), (Some(chat_id), Some(true)));
        let by_id = call(&server, "get_context_around", json!({"meeting_id": id, "segment_id": chat_id, "before": 0, "after": 0})).unwrap();
        assert!(by_id.contains(">> #"), "{by_id}");
        // Not speech: Ana still has the three lines she said.
        assert_eq!(json_of(call(&server, "get_meeting", json!({"meeting_id": id})))["participants"][0]["lines"], 3);
        let around = call(&server, "get_context_around", json!({"meeting_id": id, "at_ms": 66_500, "before": 0, "after": 0})).unwrap();
        assert!(around.contains(&format!(">> #{chat_id} [1:06] Ana (chat)")), "{around}");
        assert_eq!(json_of(call(&server, "get_meeting", json!({"meeting_id": id})))["chat_messages"], 1);
        assert!(call(&server, "export_meeting", json!({"meeting_id": id})).unwrap().contains("**Ana** (1:06) · chat  \nPlaca ABC1234"));
    }

    #[test]
    fn tells_the_live_meeting_from_the_rest() {
        let (server, _) = fixture();
        assert!(call(&server, "get_live_meeting", json!({})).unwrap().starts_with("No meeting"));

        let db = Db::in_memory().unwrap();
        let now = now_ms();
        let id = db.begin_meeting(now - 60_000).unwrap();
        let segment = Segment { start_ms: now - 30_000, end_ms: now - 28_000, stream: 1, speaker: ana(), text: "Estamos ao vivo.".into() };
        db.add_segment(&id, &segment, false).unwrap();
        let live = call(&Server::new(db), "get_live_meeting", json!({})).unwrap();
        assert!(live.contains("Latest lines (transcript)") && live.contains("Ana: Estamos ao vivo."), "{live}");
    }

    #[test]
    fn speaks_the_protocol() {
        let (server, _) = fixture();
        let ask = |message: Value| server.handle(&message);

        let init = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}})).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "entmoot");
        let unknown = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {"protocolVersion": "1999-01-01"}})).unwrap();
        assert_eq!(unknown["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);

        assert!(ask(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).is_none());
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": 3, "method": "ping"})).unwrap()["result"], json!({}));
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": 4, "method": "nope"})).unwrap()["error"]["code"], -32601);

        let listed = ask(json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"})).unwrap();
        let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["list_meetings", "get_meeting", "get_transcript", "search", "get_context_around", "get_live_meeting", "export_meeting"]);

        let called = ask(json!({"jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": {"name": "list_meetings"}})).unwrap();
        assert_eq!(called["result"]["isError"], false);
        let failed = ask(json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "nope", "arguments": {}}})).unwrap();
        assert_eq!(failed["result"]["isError"], true);
        let bad = ask(json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": {"name": "search", "arguments": {"limit": "x"}}})).unwrap();
        assert_eq!(bad["result"]["isError"], true);
    }

    #[test]
    fn reads_dates() {
        assert_eq!(parse_time("2026-11-27T12:00:00-03:00", false).unwrap(), parse_time("2026-11-27T15:00:00+00:00", false).unwrap());
        let (from, until) = (parse_time("2026-11-27", false).unwrap(), parse_time("2026-11-27", true).unwrap());
        assert!((23 * 3600 * 1000..=25 * 3600 * 1000).contains(&(until - from)), "a day, give or take daylight saving");
        assert!(parse_time("2026-11-27T10:00:00", false).unwrap() > from);
        assert!(parse_time("amanhã", false).is_err());
    }

    #[test]
    fn the_list_names_who_took_part_and_filters_by_them() {
        let (server, id) = fixture();
        let list = json_of(call(&server, "list_meetings", json!({})));
        let people: Vec<(&str, u64)> = list["meetings"][0]["participants"].as_array().unwrap().iter().map(|p| (p["name"].as_str().unwrap(), p["lines"].as_u64().unwrap())).collect();
        assert_eq!(people, vec![("Ana", 3), ("Você", 2)]);
        assert!(list["meetings"][0].get("more_participants").is_none());
        let bare = json_of(call(&server, "list_meetings", json!({"include_participants": false})));
        assert!(bare["meetings"][0].get("participants").is_none());

        let with = |who: &str| json_of(call(&server, "list_meetings", json!({"participant": who})))["meetings"].as_array().unwrap().len();
        assert_eq!((with("ANA"), with("an"), with("carlos")), (1, 1, 0));

        let said = |who: &str| json_of(call(&server, "search", json!({"query": "banco", "speaker": who})))["results"].as_array().unwrap().len();
        assert_eq!((said("ana"), said("você")), (1, 0));
        let mine = json_of(call(&server, "search", json!({"query": "combinado", "speaker": "eu"})));
        assert_eq!(mine["results"].as_array().unwrap().len(), 1);
        let mine = call(&server, "get_transcript", json!({"meeting_id": id, "speaker": "EU"})).unwrap();
        assert!(mine.contains("of 2") && !mine.contains("Ana:"), "{mine}");
        let at = json_of(call(&server, "search", json!({"query": "banco", "participant": "ana", "meeting_id": id})));
        assert_eq!(at["results"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_meeting_without_an_end_gets_an_estimated_one() {
        let db = Db::in_memory().unwrap();
        let id = db.begin_meeting(START).unwrap();
        db.add_segment(&id, &seg(5 * 60, ana(), "Ainda falando."), false).unwrap();
        let server = Server::new(db);
        let meeting = &json_of(call(&server, "list_meetings", json!({})))["meetings"][0];
        assert_eq!(meeting["end_estimated"], true);
        assert_eq!(meeting["in_progress"], false);
        assert_eq!(meeting["duration_min"], 5);
        assert!(meeting["ended_at"].is_string());

        let (server, id) = fixture();
        let meeting = json_of(call(&server, "get_meeting", json!({"meeting_id": id})));
        assert_eq!((&meeting["end_estimated"], &meeting["duration_min"]), (&json!(false), &json!(2)));
    }

    #[test]
    fn reads_the_end_of_a_meeting() {
        let (server, id) = fixture();
        // The meeting ends at 2:20; the last minute starts at 1:20.
        let end = call(&server, "get_transcript", json!({"meeting_id": id, "last_minutes": 1})).unwrap();
        assert!(end.contains("the last 1 min") && end.contains("of 1") && end.contains("Mais alguma"), "{end}");
        let more = call(&server, "get_transcript", json!({"meeting_id": id, "last_minutes": 1.5})).unwrap();
        assert!(more.contains("of 3"), "{more}");
        assert!(call(&server, "get_transcript", json!({"meeting_id": id, "last_minutes": 1, "from_ms": 0})).unwrap_err().contains("not both"));
        assert!(call(&server, "get_transcript", json!({"meeting_id": id, "last_minutes": 0})).is_err());

        // The meeting going on, by minutes.
        let db = Db::in_memory().unwrap();
        let now = now_ms();
        let id = db.begin_meeting(now - 600_000).unwrap();
        for (ago, text) in [(300_000, "Faz cinco minutos."), (20_000, "Faz pouco.")] {
            let segment = Segment { start_ms: now - ago, end_ms: now - ago + 1000, stream: 1, speaker: ana(), text: text.into() };
            db.add_segment(&id, &segment, false).unwrap();
        }
        let live = call(&Server::new(db), "get_live_meeting", json!({"last_minutes": 1})).unwrap();
        assert!(live.contains("Faz pouco") && !live.contains("cinco minutos"), "{live}");
    }
}
