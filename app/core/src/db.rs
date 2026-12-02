//! SQLite storage for meetings, their transcript (with the chat in it) and
//! the platform's captions.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::functions::FunctionFlags;
use rusqlite::types::Value;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};
use uuid::Uuid;

use crate::session::{Caption, ChatMessage, MeetingInfo, Speaker};
use crate::store::Segment;

/// One entry per schema version; applied in order to reach the latest.
const MIGRATIONS: &[&str] = &["
    CREATE TABLE meetings (
        id         TEXT PRIMARY KEY,   -- random UUID v4
        platform   TEXT NOT NULL DEFAULT '',
        code       TEXT NOT NULL DEFAULT '',
        title      TEXT NOT NULL DEFAULT '',
        started_ms INTEGER NOT NULL,
        ended_ms   INTEGER
    );
    CREATE TABLE segments (
        id           INTEGER PRIMARY KEY,
        meeting_id   TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
        start_ms     INTEGER NOT NULL,
        end_ms       INTEGER NOT NULL,
        stream       INTEGER NOT NULL,
        speaker_type TEXT NOT NULL,   -- me | participant | unknown
        device_id    TEXT,
        speaker_name TEXT,
        text         TEXT NOT NULL,
        -- 1 when the microphone picked up a remote voice from the speakers.
        echo         INTEGER NOT NULL DEFAULT 0,
        -- 1 when it was written in the meeting's chat, not said: start_ms and
        -- end_ms are when it was sent, and stream means nothing.
        chat         INTEGER NOT NULL DEFAULT 0,
        -- The platform's id for a chat message, which may come more than once.
        message_id   TEXT
    );
    CREATE INDEX segments_by_meeting ON segments(meeting_id, start_ms);
    CREATE UNIQUE INDEX segments_by_message ON segments(meeting_id, message_id) WHERE message_id IS NOT NULL;
    CREATE TABLE captions (
        id           INTEGER PRIMARY KEY,
        meeting_id   TEXT NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
        device_id    TEXT NOT NULL,
        speaker_name TEXT,
        first_ms     INTEGER NOT NULL,
        last_ms      INTEGER NOT NULL,
        text         TEXT NOT NULL,
        lang         TEXT
    );
    CREATE INDEX captions_by_meeting ON captions(meeting_id, first_ms);
    CREATE VIRTUAL TABLE segments_fts USING fts5(
        text, content='segments', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
    );
    CREATE TRIGGER segments_ai AFTER INSERT ON segments BEGIN
        INSERT INTO segments_fts(rowid, text) VALUES (new.id, new.text);
    END;
    CREATE TRIGGER segments_ad AFTER DELETE ON segments BEGIN
        INSERT INTO segments_fts(segments_fts, rowid, text) VALUES ('delete', old.id, old.text);
    END;
"];

/// A meeting's random UUID (v4), as text.
pub type MeetingId = String;

#[derive(Debug, Serialize)]
pub struct MeetingRow {
    pub id: MeetingId,
    pub platform: String,
    pub code: String,
    pub title: String,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    pub segments: u64,
    /// The end of the latest words or caption, or the start when there are none.
    /// Stands for the end of a meeting that never got one.
    pub last_activity_ms: u64,
}

/// What `meetings_filtered` keeps. Dates are on when the meeting started.
#[derive(Debug, Default, Clone)]
pub struct MeetingFilter {
    pub platform: Option<String>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    /// Words that must appear in the title or in the meeting code, in any case.
    pub title_contains: Option<String>,
    /// Part of a name, in any case and with or without accents: only meetings
    /// where someone so called spoke or was captioned.
    pub participant: Option<String>,
    pub include_dictations: bool,
    /// Without it, everything.
    pub limit: Option<u64>,
    pub offset: u64,
}

/// What `search_filtered` keeps.
#[derive(Debug, Default, Clone)]
pub struct SearchFilter {
    pub meeting_id: Option<String>,
    /// Only meetings where someone with this in their name took part.
    pub participant: Option<String>,
    /// Only what someone with this in their name said.
    pub speaker: Option<String>,
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    pub include_dictations: bool,
    /// Without it, everything.
    pub limit: Option<u64>,
}

/// How much one person spoke in a meeting.
#[derive(Debug, Clone, Serialize)]
pub struct SpeakerStat {
    pub speaker_key: String,
    /// The latest name they had.
    pub speaker: String,
    pub segments: u64,
    pub speaking_ms: u64,
    /// The audio tracks they were heard on.
    pub streams: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SegmentRow {
    pub id: i64,
    pub meeting_id: MeetingId,
    pub start_ms: u64,
    pub end_ms: u64,
    /// The audio track it was heard on: 0 is the microphone, the others are
    /// the remote tracks, as in `stream-N.wav`.
    pub stream: u8,
    /// Display name.
    pub speaker: String,
    /// Stable identity of the speaker within the meeting, for grouping.
    pub speaker_key: String,
    pub text: String,
    pub echo: bool,
    /// Written in the chat, not said: `start_ms` is when it was sent, and
    /// `stream` means nothing.
    pub chat: bool,
}

impl SegmentRow {
    pub fn new(id: i64, meeting_id: &str, s: &Segment, echo: bool) -> Self {
        Self { id, meeting_id: meeting_id.to_string(), start_ms: s.start_ms, end_ms: s.end_ms, stream: s.stream, speaker: s.speaker.label().to_string(), speaker_key: s.speaker.key(), text: s.text.clone(), echo, chat: false }
    }

    pub fn from_chat(id: i64, meeting_id: &str, c: &ChatMessage) -> Self {
        let segment = Segment { start_ms: c.sent_ms, end_ms: c.sent_ms, stream: 0, speaker: c.speaker.clone(), text: c.text.clone() };
        Self { chat: true, ..Self::new(id, meeting_id, &segment, false) }
    }
}

/// When the latest thing was said, captioned or written in the meeting `m`.
macro_rules! last_activity {
    () => {
        "max(m.started_ms,
             COALESCE((SELECT max(end_ms) FROM segments s WHERE s.meeting_id = m.id), 0),
             COALESCE((SELECT max(last_ms) FROM captions c WHERE c.meeting_id = m.id), 0))"
    };
}
const LAST_ACTIVITY: &str = last_activity!();

const MEETING_COLUMNS: &str = concat!(
    "m.id, m.platform, m.code, m.title, m.started_ms, m.ended_ms,
    (SELECT count(*) FROM segments s WHERE s.meeting_id = m.id AND s.echo = 0 AND s.chat = 0), ",
    last_activity!()
);

/// Someone whose name has the word (folded, as `fold` does) spoke in the
/// meeting `m`, wrote in its chat or was captioned in it. Takes the word twice.
const PARTICIPANT_IN_MEETING: &str = "(EXISTS (SELECT 1 FROM segments ps WHERE ps.meeting_id = m.id AND ps.echo = 0 AND instr(fold(ps.speaker_name), ?) > 0)
    OR EXISTS (SELECT 1 FROM captions pc WHERE pc.meeting_id = m.id AND instr(fold(pc.speaker_name), ?) > 0))";

fn meeting_row(r: &rusqlite::Row) -> rusqlite::Result<MeetingRow> {
    Ok(MeetingRow { id: r.get(0)?, platform: r.get(1)?, code: r.get(2)?, title: r.get(3)?, started_ms: r.get(4)?, ended_ms: r.get(5)?, segments: r.get(6)?, last_activity_ms: r.get(7)? })
}

fn int(ms: u64) -> Value {
    Value::Integer(ms as i64)
}

/// Whether a folded name asks for the local user ("eu", "me", "você"), whose
/// lines carry no name until the meeting says it.
pub fn is_me(folded: &str) -> bool {
    matches!(folded.trim(), "eu" | "me" | "voce")
}

/// Lowercase and without accents, so that "joao" finds "João". SQLite's own
/// `lower` only knows ASCII, so this is also registered there as `fold`.
pub fn fold(text: &str) -> String {
    // Taking the letter apart from its accent (NFD) and dropping the accent
    // works for any alphabet, with no list of letters to keep complete.
    text.nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
}

fn register_fold(conn: &Connection) -> Result<()> {
    conn.create_scalar_function("fold", 1, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
        Ok(ctx.get::<Option<String>>(0)?.map(|text| fold(&text)))
    })?;
    Ok(())
}

/// The people in these lines, the one who spoke most first, each by the
/// latest name they had.
fn tally(rows: impl IntoIterator<Item = SegmentRow>) -> Vec<SpeakerStat> {
    let mut stats: Vec<SpeakerStat> = Vec::new();
    for s in rows {
        let i = match stats.iter().position(|p| p.speaker_key == s.speaker_key) {
            Some(i) => i,
            None => {
                stats.push(SpeakerStat { speaker_key: s.speaker_key.clone(), speaker: String::new(), segments: 0, speaking_ms: 0, streams: Vec::new() });
                stats.len() - 1
            }
        };
        let p = &mut stats[i];
        p.speaker = s.speaker;
        p.segments += 1;
        p.speaking_ms += s.end_ms.saturating_sub(s.start_ms);
        if !p.streams.contains(&s.stream) {
            p.streams.push(s.stream);
        }
    }
    stats.sort_by(|a, b| b.speaking_ms.cmp(&a.speaking_ms));
    stats
}

pub struct Db {
    conn: Connection,
}

fn speaker_columns(speaker: &Speaker) -> (&'static str, Option<&str>, Option<&str>) {
    match speaker {
        Speaker::Me { name } => ("me", None, name.as_deref()),
        Speaker::Participant { device_id, name } => ("participant", Some(device_id), name.as_deref()),
        Speaker::Unknown => ("unknown", None, None),
    }
}

const SEGMENT_COLUMNS: &str = "id, meeting_id, start_ms, end_ms, stream, speaker_type, device_id, speaker_name, text, echo, chat";

fn segment_row(row: &rusqlite::Row) -> rusqlite::Result<SegmentRow> {
    let kind: String = row.get(5)?;
    let speaker = match kind.as_str() {
        "me" => Speaker::Me { name: row.get(7)? },
        "participant" => Speaker::Participant { device_id: row.get::<_, Option<String>>(6)?.unwrap_or_default(), name: row.get(7)? },
        _ => Speaker::Unknown,
    };
    let segment = Segment { start_ms: row.get(2)?, end_ms: row.get(3)?, stream: row.get(4)?, speaker, text: row.get(8)? };
    Ok(SegmentRow { chat: row.get(10)?, ..SegmentRow::new(row.get(0)?, &row.get::<_, String>(1)?, &segment, row.get(9)?) })
}

fn replace_captions(tx: &rusqlite::Transaction, id: &str, captions: &[Caption]) -> Result<()> {
    tx.execute("DELETE FROM captions WHERE meeting_id = ?1", params![id])?;
    let mut insert = tx.prepare(
        "INSERT INTO captions (meeting_id, device_id, speaker_name, first_ms, last_ms, text, lang)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for c in captions {
        insert.execute(params![id, c.device_id, c.speaker, c.first_ms, c.last_ms, c.text, c.lang])?;
    }
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Self::init(Connection::open(path).with_context(|| format!("opening {}", path.display()))?)
    }

    /// For what only reads, like the MCP server: the app may be writing at the
    /// same time (the WAL allows it), and nothing here runs a migration.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        register_fold(&conn)?;
        anyhow::ensure!(version == MIGRATIONS.len(), "the database is at version {version} and this build reads version {}; open entmoot once so it updates, or update this build", MIGRATIONS.len());
        Ok(Self { conn })
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        register_fold(&conn)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        let version: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i + 1)?;
            tx.commit()?;
        }
        Ok(Self { conn })
    }

    pub fn begin_meeting(&self, started_ms: u64) -> Result<MeetingId> {
        let id = Uuid::new_v4().to_string();
        self.conn.execute("INSERT INTO meetings (id, started_ms) VALUES (?1, ?2)", params![id, started_ms])?;
        Ok(id)
    }

    pub fn add_segment(&self, meeting_id: &str, s: &Segment, echo: bool) -> Result<i64> {
        let (kind, device, name) = speaker_columns(&s.speaker);
        self.conn.execute(
            "INSERT INTO segments (meeting_id, start_ms, end_ms, stream, speaker_type, device_id, speaker_name, text, echo)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![meeting_id, s.start_ms, s.end_ms, s.stream, kind, device, name, s.text, echo],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Stores a chat message among the meeting's lines, marked as written.
    /// None when it was stored already: the platform may send it more than
    /// once, and a call joined again starts over.
    pub fn add_chat(&self, meeting_id: &str, c: &ChatMessage) -> Result<Option<SegmentRow>> {
        let (kind, device, name) = speaker_columns(&c.speaker);
        let added = self.conn.execute(
            "INSERT OR IGNORE INTO segments (meeting_id, start_ms, end_ms, stream, speaker_type, device_id, speaker_name, text, chat, message_id)
             VALUES (?1, ?2, ?2, 0, ?3, ?4, ?5, ?6, 1, ?7)",
            params![meeting_id, c.sent_ms, kind, device, name, c.text, c.message_id],
        )?;
        Ok((added > 0).then(|| SegmentRow::from_chat(self.conn.last_insert_rowid(), meeting_id, c)))
    }

    /// Removes a meeting with its transcript, chat and captions.
    pub fn delete_meeting(&self, id: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM meetings WHERE id = ?1", params![id])? > 0)
    }

    /// Removes every meeting except those in `keep` (the ones happening now). Returns how many went.
    pub fn delete_all_meetings(&self, keep: &[MeetingId]) -> Result<usize> {
        let marks = vec!["?"; keep.len()].join(",");
        Ok(self.conn.execute(&format!("DELETE FROM meetings WHERE id NOT IN ({marks})"), rusqlite::params_from_iter(keep))?)
    }

    pub fn mark_echo(&self, segment_id: i64) -> Result<()> {
        self.conn.execute("UPDATE segments SET echo = 1 WHERE id = ?1", params![segment_id])?;
        Ok(())
    }

    /// Records what the meeting is, as soon as it is known.
    pub fn set_meeting_info(&self, id: &str, info: &MeetingInfo) -> Result<()> {
        self.conn.execute(
            "UPDATE meetings SET platform = ?2, code = ?3, title = ?4 WHERE id = ?1",
            params![id, info.platform, info.code, info.title],
        )?;
        Ok(())
    }

    /// Names a participant in what was stored before the name was known.
    /// Returns how many segments changed.
    pub fn name_speaker(&self, meeting_id: &str, device_id: &str, name: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE segments SET speaker_name = ?3 WHERE meeting_id = ?1 AND device_id = ?2 AND speaker_name IS NOT ?3",
            params![meeting_id, device_id, name],
        )?)
    }

    /// Names the local user in what was stored before the name was known.
    /// Returns how many segments changed.
    pub fn name_me(&self, meeting_id: &str, name: &str) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE segments SET speaker_name = ?2 WHERE meeting_id = ?1 AND speaker_type = 'me' AND speaker_name IS NOT ?2",
            params![meeting_id, name],
        )?)
    }

    /// Records how the meeting ended and replaces its captions.
    pub fn finish_meeting(&mut self, id: &str, info: &MeetingInfo, ended_ms: u64, captions: &[Caption]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE meetings SET platform = ?2, code = ?3, title = ?4, ended_ms = ?5 WHERE id = ?1",
            params![id, info.platform, info.code, info.title, ended_ms],
        )?;
        replace_captions(&tx, id, captions)?;
        tx.commit()?;
        Ok(())
    }

    /// A meeting that had ended goes on: its call was joined again.
    pub fn reopen_meeting(&self, id: &str) -> Result<()> {
        self.conn.execute("UPDATE meetings SET ended_ms = NULL WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Gives a meeting without an end the one it had when it stopped: the end
    /// of its last words or caption. For the engine stopping with a meeting
    /// going on. Returns whether it changed.
    pub fn close_meeting(&self, id: &str) -> Result<bool> {
        let sql = format!("UPDATE meetings AS m SET ended_ms = {LAST_ACTIVITY} WHERE m.id = ?1 AND m.ended_ms IS NULL");
        Ok(self.conn.execute(&sql, params![id])? > 0)
    }

    /// Does that for every meeting left without an end, which is what the app
    /// closing or crashing with one going on leaves behind. Returns their ids.
    pub fn close_orphans(&self) -> Result<Vec<MeetingId>> {
        let mut stmt = self.conn.prepare("SELECT id FROM meetings WHERE ended_ms IS NULL ORDER BY started_ms")?;
        let ids: Vec<MeetingId> = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let sql = format!("UPDATE meetings AS m SET ended_ms = {LAST_ACTIVITY} WHERE m.ended_ms IS NULL");
        self.conn.execute(&sql, [])?;
        Ok(ids)
    }

    /// Replaces the captions of a meeting still going on, so they survive
    /// the app closing before it ends.
    pub fn set_captions(&mut self, id: &str, captions: &[Caption]) -> Result<()> {
        let tx = self.conn.transaction()?;
        replace_captions(&tx, id, captions)?;
        tx.commit()?;
        Ok(())
    }

    /// Newest first, dictations included.
    pub fn meetings(&self) -> Result<Vec<MeetingRow>> {
        self.meetings_filtered(&MeetingFilter { include_dictations: true, ..Default::default() })
    }

    /// Newest first, narrowed and paged by `filter`.
    pub fn meetings_filtered(&self, f: &MeetingFilter) -> Result<Vec<MeetingRow>> {
        let mut conditions = vec!["1 = 1".to_string()];
        let mut values: Vec<Value> = Vec::new();
        if !f.include_dictations {
            conditions.push("m.platform != 'dictation'".into());
        }
        if let Some(platform) = &f.platform {
            conditions.push("m.platform = ?".into());
            values.push(Value::Text(platform.clone()));
        }
        if let Some(ms) = f.since_ms {
            conditions.push("m.started_ms >= ?".into());
            values.push(int(ms));
        }
        if let Some(ms) = f.until_ms {
            conditions.push("m.started_ms < ?".into());
            values.push(int(ms));
        }
        if let Some(words) = &f.title_contains {
            conditions.push("(instr(lower(m.title), lower(?)) > 0 OR instr(lower(m.code), lower(?)) > 0)".into());
            values.push(Value::Text(words.clone()));
            values.push(Value::Text(words.clone()));
        }
        if let Some(who) = f.participant.as_deref().map(fold).filter(|w| !w.trim().is_empty()) {
            conditions.push(PARTICIPANT_IN_MEETING.into());
            values.push(Value::Text(who.trim().to_string()));
            values.push(Value::Text(who.trim().to_string()));
        }
        values.push(Value::Integer(f.limit.map_or(-1, |l| l as i64)));
        values.push(int(f.offset));
        let sql = format!("SELECT {MEETING_COLUMNS} FROM meetings m WHERE {} ORDER BY m.started_ms DESC LIMIT ? OFFSET ?", conditions.join(" AND "));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), meeting_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn meeting(&self, id: &str) -> Result<Option<MeetingRow>> {
        let sql = format!("SELECT {MEETING_COLUMNS} FROM meetings m WHERE m.id = ?1");
        Ok(self.conn.query_row(&sql, params![id], meeting_row).optional()?)
    }

    /// The meeting going on: not ended, and with something said or captioned
    /// in the last `within_ms`. A meeting left open by the app closing stops
    /// counting after that. Dictations are not meetings.
    pub fn live_meeting(&self, now_ms: u64, within_ms: u64) -> Result<Option<MeetingRow>> {
        let sql = format!(
            "SELECT {MEETING_COLUMNS} FROM meetings m
             WHERE m.ended_ms IS NULL AND m.platform != 'dictation'
               AND {LAST_ACTIVITY} >= ?1
             ORDER BY m.started_ms DESC LIMIT 1"
        );
        Ok(self.conn.query_row(&sql, params![now_ms.saturating_sub(within_ms)], meeting_row).optional()?)
    }

    /// Who spoke and for how long, the one who spoke most first.
    pub fn speaker_stats(&self, meeting_id: &str) -> Result<Vec<SpeakerStat>> {
        Ok(self.speaker_stats_for(&[meeting_id.to_string()])?.remove(meeting_id).unwrap_or_default())
    }

    /// `speaker_stats` for several meetings in one query, so a list of them
    /// does not cost one each. A meeting with no transcript, only captions, is
    /// told by its captions.
    pub fn speaker_stats_for(&self, ids: &[MeetingId]) -> Result<HashMap<MeetingId, Vec<SpeakerStat>>> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return Ok(out);
        }
        let marks = vec!["?"; ids.len()].join(",");
        // What was written is no speaking time.
        let sql = format!("SELECT {SEGMENT_COLUMNS} FROM segments WHERE echo = 0 AND chat = 0 AND meeting_id IN ({marks}) ORDER BY meeting_id, start_ms, id");
        let mut by_meeting: HashMap<MeetingId, Vec<SegmentRow>> = HashMap::new();
        let mut stmt = self.conn.prepare(&sql)?;
        for row in stmt.query_map(rusqlite::params_from_iter(ids), segment_row)? {
            let row = row?;
            by_meeting.entry(row.meeting_id.clone()).or_default().push(row);
        }
        for id in ids {
            let stats = match by_meeting.remove(id) {
                Some(rows) => tally(rows),
                None => self.caption_stats(id)?,
            };
            out.insert(id.clone(), stats);
        }
        Ok(out)
    }

    fn caption_stats(&self, meeting_id: &str) -> Result<Vec<SpeakerStat>> {
        let mut stats: Vec<SpeakerStat> = Vec::new();
        for c in self.captions(meeting_id)? {
            let i = match stats.iter().position(|p| p.speaker_key == c.device_id) {
                Some(i) => i,
                None => {
                    stats.push(SpeakerStat { speaker_key: c.device_id.clone(), speaker: String::new(), segments: 0, speaking_ms: 0, streams: Vec::new() });
                    stats.len() - 1
                }
            };
            let p = &mut stats[i];
            p.speaker = c.speaker.unwrap_or_else(|| "Participante".into());
            p.segments += 1;
            p.speaking_ms += c.last_ms.saturating_sub(c.first_ms);
        }
        stats.sort_by(|a, b| b.speaking_ms.cmp(&a.speaking_ms));
        Ok(stats)
    }

    pub fn meeting_start(&self, id: &str) -> Result<Option<u64>> {
        Ok(self.conn.query_row("SELECT started_ms FROM meetings WHERE id = ?1", params![id], |r| r.get(0)).optional()?)
    }

    /// The transcript in spoken order, without echoes, with the chat in
    /// between (`chat` set).
    pub fn transcript(&self, meeting_id: &str) -> Result<Vec<SegmentRow>> {
        let sql = format!("SELECT {SEGMENT_COLUMNS} FROM segments WHERE meeting_id = ?1 AND echo = 0 ORDER BY start_ms, id");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![meeting_id], segment_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn captions(&self, meeting_id: &str) -> Result<Vec<Caption>> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, speaker_name, first_ms, last_ms, text, lang FROM captions WHERE meeting_id = ?1 ORDER BY first_ms, id",
        )?;
        let rows = stmt.query_map(params![meeting_id], |r| {
            Ok(Caption { device_id: r.get(0)?, speaker: r.get(1)?, first_ms: r.get(2)?, last_ms: r.get(3)?, text: r.get(4)?, lang: r.get(5)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Full-text search over every transcript; every word typed must begin a
    /// word of the text ("requis" finds "requisição").
    pub fn search(&self, query: &str) -> Result<Vec<SegmentRow>> {
        self.search_filtered(query, &SearchFilter { include_dictations: true, ..Default::default() })
    }

    /// `search`, narrowed to a meeting or a period, newest meeting first.
    pub fn search_filtered(&self, query: &str, f: &SearchFilter) -> Result<Vec<SegmentRow>> {
        // Quoting each word keeps user input from being read as FTS syntax;
        // the star after it makes it a prefix.
        let terms: Vec<String> = query
            .split_whitespace()
            .filter(|w| w.chars().any(char::is_alphanumeric))
            .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        let mut conditions = vec!["1 = 1".to_string()];
        let mut values = vec![Value::Text(terms.join(" "))];
        if let Some(id) = &f.meeting_id {
            conditions.push("segments.meeting_id = ?".into());
            values.push(Value::Text(id.clone()));
        }
        if let Some(ms) = f.since_ms {
            conditions.push("m.started_ms >= ?".into());
            values.push(int(ms));
        }
        if let Some(ms) = f.until_ms {
            conditions.push("m.started_ms < ?".into());
            values.push(int(ms));
        }
        if !f.include_dictations {
            conditions.push("m.platform != 'dictation'".into());
        }
        if let Some(who) = f.participant.as_deref().map(fold).filter(|w| !w.trim().is_empty()) {
            conditions.push(PARTICIPANT_IN_MEETING.into());
            values.push(Value::Text(who.trim().to_string()));
            values.push(Value::Text(who.trim().to_string()));
        }
        if let Some(who) = f.speaker.as_deref().map(fold).filter(|w| !w.trim().is_empty()) {
            // The local user is found by name once it is known, and as "eu" always.
            conditions.push("(instr(fold(segments.speaker_name), ?) > 0 OR (? AND segments.speaker_type = 'me'))".into());
            values.push(Value::Text(who.trim().to_string()));
            values.push(Value::Integer(is_me(&who) as i64));
        }
        values.push(Value::Integer(f.limit.map_or(-1, |l| l as i64)));
        let sql = format!(
            "SELECT {} FROM segments JOIN meetings m ON m.id = segments.meeting_id
             WHERE segments.echo = 0 AND segments.id IN (SELECT rowid FROM segments_fts WHERE segments_fts MATCH ?)
               AND {}
             ORDER BY m.started_ms DESC, segments.meeting_id, segments.start_ms LIMIT ?",
            SEGMENT_COLUMNS.split(", ").map(|c| format!("segments.{c}")).collect::<Vec<_>>().join(", "),
            conditions.join(" AND ")
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(values), segment_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start_ms: u64, speaker: Speaker, text: &str) -> Segment {
        Segment { start_ms, end_ms: start_ms + 1000, stream: 1, speaker, text: text.into() }
    }

    fn ana() -> Speaker {
        Speaker::Participant { device_id: "spaces/x/devices/1".into(), name: Some("Ana".into()) }
    }

    #[test]
    fn stores_and_reads_a_meeting() {
        let mut db = Db::in_memory().unwrap();
        let id = db.begin_meeting(1000).unwrap();
        db.add_segment(&id, &seg(2000, ana(), "Bom dia, pessoal."), false).unwrap();
        db.add_segment(&id, &seg(1500, Speaker::Me { name: None }, "Olá."), false).unwrap();
        let echo = db.add_segment(&id, &seg(2100, Speaker::Me { name: None }, "bom dia pessoal"), false).unwrap();
        db.mark_echo(echo).unwrap();
        let info = MeetingInfo { platform: "meet".into(), code: "abc".into(), title: "Semanal".into() };
        let caption = Caption { device_id: "spaces/x/devices/1".into(), speaker: Some("Ana".into()), first_ms: 2000, last_ms: 2900, text: "Bom dia pessoal".into(), lang: Some("pt-BR".into()) };
        db.finish_meeting(&id, &info, 9000, &[caption]).unwrap();

        let meetings = db.meetings().unwrap();
        assert_eq!((meetings[0].title.as_str(), meetings[0].segments, meetings[0].ended_ms), ("Semanal", 2, Some(9000)));
        let transcript = db.transcript(&id).unwrap();
        let lines: Vec<_> = transcript.iter().map(|s| (s.speaker.as_str(), s.text.as_str())).collect();
        assert_eq!(lines, vec![("Você", "Olá."), ("Ana", "Bom dia, pessoal.")]);
        assert_eq!(db.captions(&id).unwrap().len(), 1);

        // The name reaches what the microphone already said, echoes included.
        assert_eq!(db.name_me(&id, "CAIO LIMA").unwrap(), 2);
        assert_eq!(db.name_me(&id, "CAIO LIMA").unwrap(), 0);
        db.add_segment(&id, &seg(3000, Speaker::Me { name: Some("CAIO LIMA".into()) }, "Sim."), false).unwrap();
        let mine: Vec<_> = db.transcript(&id).unwrap().into_iter().filter(|s| s.speaker_key == "me").map(|s| s.speaker).collect();
        assert_eq!(mine, vec!["CAIO LIMA", "CAIO LIMA"]);
        db.set_captions(&id, &[]).unwrap();
        assert!(db.captions(&id).unwrap().is_empty());

        assert!(db.delete_meeting(&id).unwrap());
        assert!(!db.delete_meeting(&id).unwrap());
        assert!(db.meetings().unwrap().is_empty());
        assert!(db.search("pessoal").unwrap().is_empty());
        assert!(db.captions(&id).unwrap().is_empty());
    }

    #[test]
    fn search_ignores_accents_case_and_fts_syntax() {
        let db = Db::in_memory().unwrap();
        let id = db.begin_meeting(0).unwrap();
        db.add_segment(&id, &seg(0, ana(), "A migração do banco fica para amanhã."), false).unwrap();
        db.add_segment(&id, &seg(1000, Speaker::Me { name: None }, "Combinado."), false).unwrap();
        assert_eq!(db.search("MIGRACAO amanha").unwrap().len(), 1);
        assert!(db.search("migração ontem").unwrap().is_empty());
        assert!(db.search("\"banco AND (").unwrap().len() <= 1); // must not error
        assert!(db.search("   ").unwrap().is_empty());
    }

    #[test]
    fn search_finds_the_start_of_a_word() {
        let db = Db::in_memory().unwrap();
        let id = db.begin_meeting(0).unwrap();
        db.add_segment(&id, &seg(0, ana(), "A requisição falhou de novo."), false).unwrap();
        assert_eq!(db.search("requis").unwrap().len(), 1);
        assert_eq!(db.search("REQUISICA fal").unwrap().len(), 1);
        assert!(db.search("quisição").unwrap().is_empty());
        assert!(db.search("( -").unwrap().is_empty());
    }

    #[test]
    fn deletes_every_meeting_but_the_live_one() {
        let db = Db::in_memory().unwrap();
        let (a, b, live) = (db.begin_meeting(0).unwrap(), db.begin_meeting(1).unwrap(), db.begin_meeting(2).unwrap());
        for id in [&a, &b, &live] {
            db.add_segment(id, &seg(0, ana(), "Bom dia."), false).unwrap();
        }
        assert_eq!(db.delete_all_meetings(&[live.clone()]).unwrap(), 2);
        assert_eq!(db.meetings().unwrap().len(), 1);
        assert_eq!(db.search("dia").unwrap().len(), 1);
        assert_eq!(db.delete_all_meetings(&[]).unwrap(), 1);
        assert!(db.search("dia").unwrap().is_empty());
    }

    #[test]
    fn meetings_have_distinct_uuids() {
        let db = Db::in_memory().unwrap();
        let (a, b) = (db.begin_meeting(0).unwrap(), db.begin_meeting(0).unwrap());
        assert_ne!(a, b);
        assert_eq!(Uuid::parse_str(&a).unwrap().get_version_num(), 4);
    }

    #[test]
    fn reopening_keeps_data_and_does_not_rerun_migrations() {
        let dir = std::env::temp_dir().join(format!("entmoot-test-{}", std::process::id()));
        let path = dir.join("t.db");
        let id = {
            let db = Db::open(&path).unwrap();
            let id = db.begin_meeting(5).unwrap();
            db.add_segment(&id, &seg(10, Speaker::Unknown, "teste"), false).unwrap();
            id
        };
        let db = Db::open(&path).unwrap();
        assert_eq!(db.transcript(&id).unwrap()[0].speaker, "Desconhecido");
        std::fs::remove_dir_all(dir).ok();
    }

    fn meeting_at(db: &Db, started_ms: u64, platform: &str, title: &str) -> MeetingId {
        let id = db.begin_meeting(started_ms).unwrap();
        db.set_meeting_info(&id, &MeetingInfo { platform: platform.into(), code: "abc".into(), title: title.into() }).unwrap();
        id
    }

    #[test]
    fn filters_and_pages_meetings() {
        let db = Db::in_memory().unwrap();
        meeting_at(&db, 1000, "meet", "Meet: Semanal");
        let teams = meeting_at(&db, 2000, "teams", "Planejamento");
        meeting_at(&db, 3000, "dictation", "Ditado");
        let titles = |f: &MeetingFilter| db.meetings_filtered(f).unwrap().into_iter().map(|m| m.title).collect::<Vec<_>>();

        assert_eq!(titles(&MeetingFilter::default()), vec!["Planejamento", "Meet: Semanal"]);
        assert_eq!(titles(&MeetingFilter { include_dictations: true, ..Default::default() }).len(), 3);
        assert_eq!(titles(&MeetingFilter { platform: Some("meet".into()), ..Default::default() }), vec!["Meet: Semanal"]);
        assert_eq!(titles(&MeetingFilter { since_ms: Some(2000), ..Default::default() }), vec!["Planejamento"]);
        assert_eq!(titles(&MeetingFilter { until_ms: Some(2000), ..Default::default() }), vec!["Meet: Semanal"]);
        assert_eq!(titles(&MeetingFilter { title_contains: Some("SEMAN".into()), ..Default::default() }), vec!["Meet: Semanal"]);
        assert_eq!(titles(&MeetingFilter { limit: Some(1), offset: 1, ..Default::default() }), vec!["Meet: Semanal"]);
        assert_eq!(db.meeting(&teams).unwrap().unwrap().title, "Planejamento");
        assert!(db.meeting("nope").unwrap().is_none());
    }

    #[test]
    fn search_can_be_narrowed() {
        let db = Db::in_memory().unwrap();
        let a = meeting_at(&db, 1000, "meet", "A");
        let b = meeting_at(&db, 2000, "meet", "B");
        let dictation = meeting_at(&db, 3000, "dictation", "");
        for id in [&a, &b, &dictation] {
            db.add_segment(id, &seg(5000, ana(), "Fechamos o orçamento."), false).unwrap();
        }
        assert_eq!(db.search("orcamento").unwrap().len(), 3);
        let only = |f: SearchFilter| db.search_filtered("orcamento", &f).unwrap().len();
        assert_eq!(only(SearchFilter::default()), 2);
        assert_eq!(only(SearchFilter { meeting_id: Some(a.clone()), ..Default::default() }), 1);
        assert_eq!(only(SearchFilter { since_ms: Some(2000), ..Default::default() }), 1);
        assert_eq!(only(SearchFilter { until_ms: Some(2000), ..Default::default() }), 1);
        assert_eq!(only(SearchFilter { limit: Some(1), ..Default::default() }), 1);
        // Newest first.
        assert_eq!(db.search_filtered("orcamento", &SearchFilter::default()).unwrap()[0].meeting_id, b);
    }

    #[test]
    fn counts_who_spoke() {
        let db = Db::in_memory().unwrap();
        let id = db.begin_meeting(0).unwrap();
        db.add_segment(&id, &seg(0, ana(), "Um."), false).unwrap();
        db.add_segment(&id, &seg(2000, ana(), "Dois."), false).unwrap();
        db.add_segment(&id, &seg(4000, Speaker::Me { name: None }, "Três."), false).unwrap();
        let stats = db.speaker_stats(&id).unwrap();
        let rows: Vec<_> = stats.iter().map(|s| (s.speaker.as_str(), s.segments, s.speaking_ms)).collect();
        assert_eq!(rows, vec![("Ana", 2, 2000), ("Você", 1, 1000)]);
    }

    #[test]
    fn the_live_meeting_is_open_and_recent() {
        let db = Db::in_memory().unwrap();
        let old = db.begin_meeting(1_000).unwrap();
        db.add_segment(&old, &seg(1_000, ana(), "Faz tempo."), false).unwrap();
        assert!(db.live_meeting(10_000_000, 600_000).unwrap().is_none(), "stale");
        let live = db.begin_meeting(9_900_000).unwrap();
        assert_eq!(db.live_meeting(10_000_000, 600_000).unwrap().unwrap().id, live);
        db.conn.execute("UPDATE meetings SET ended_ms = 9950000 WHERE id = ?1", params![live]).unwrap();
        assert!(db.live_meeting(10_000_000, 600_000).unwrap().is_none(), "ended");
        meeting_at(&db, 9_900_000, "dictation", "");
        assert!(db.live_meeting(10_000_000, 600_000).unwrap().is_none(), "a dictation is not a meeting");
    }

    #[test]
    fn opens_read_only_and_cannot_write() {
        let dir = std::env::temp_dir().join(format!("entmoot-ro-{}", std::process::id()));
        let path = dir.join("t.db");
        let id = {
            let db = Db::open(&path).unwrap();
            let id = db.begin_meeting(5).unwrap();
            db.add_segment(&id, &seg(10, Speaker::Unknown, "teste"), false).unwrap();
            id
        };
        let db = Db::open_read_only(&path).unwrap();
        assert_eq!(db.transcript(&id).unwrap().len(), 1);
        assert!(db.begin_meeting(1).is_err());
        assert!(Db::open_read_only(&dir.join("missing.db")).is_err());
        drop(db);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn folds_case_and_accents() {
        assert_eq!(fold("JOÃO Açúcar"), "joao acucar");
        // Beyond Portuguese, and a name already written with a loose accent.
        assert_eq!(fold("Zoë Łukasz Őrs Șerban Cafe\u{301}"), "zoe łukasz ors serban cafe");
        let db = Db::in_memory().unwrap();
        let id = meeting_at(&db, 1000, "meet", "A");
        let other = meeting_at(&db, 2000, "meet", "B");
        db.add_segment(&id, &seg(0, Speaker::Participant { device_id: "d/1".into(), name: Some("João Alexandre".into()) }, "Oi."), false).unwrap();
        db.add_segment(&other, &seg(0, ana(), "Oi."), false).unwrap();
        let found = |p: &str| db.meetings_filtered(&MeetingFilter { participant: Some(p.into()), ..Default::default() }).unwrap().len();
        assert_eq!((found("joao"), found("ALEXANDRE"), found("ana"), found("pedro"), found("  ")), (1, 1, 1, 0, 2));
    }

    #[test]
    fn the_local_user_is_found_as_eu_with_or_without_a_name() {
        let db = Db::in_memory().unwrap();
        let id = meeting_at(&db, 1000, "meet", "A");
        db.add_segment(&id, &seg(0, Speaker::Me { name: None }, "Eu fechei o orçamento."), false).unwrap();
        db.add_segment(&id, &seg(5000, ana(), "Eu também vi o orçamento."), false).unwrap();
        let by = |who: &str| db.search_filtered("orcamento", &SearchFilter { speaker: Some(who.into()), ..Default::default() }).unwrap().len();
        assert_eq!((by("eu"), by("Você"), by("me"), by("ana")), (1, 1, 1, 1));
        db.name_me(&id, "Caio Lima").unwrap();
        assert_eq!((by("eu"), by("caio"), by("ana")), (1, 1, 1));
    }

    #[test]
    fn chat_is_kept_once_among_the_lines_but_is_no_speech() {
        let db = Db::in_memory().unwrap();
        let id = meeting_at(&db, 1000, "meet", "Chat");
        db.add_segment(&id, &seg(5000, ana(), "Vou mandar a placa no chat."), false).unwrap();
        let msg = |n: &str, sent_ms: u64, speaker: Speaker| ChatMessage { message_id: format!("spaces/x/messages/{n}"), sent_ms, speaker, text: format!("placa {n}") };
        let first = db.add_chat(&id, &msg("2", 9000, Speaker::Me { name: Some("Caio".into()) })).unwrap().unwrap();
        assert_eq!((first.speaker.as_str(), first.speaker_key.as_str(), first.chat), ("Caio", "me", true));
        assert!(db.add_chat(&id, &msg("2", 9000, Speaker::Me { name: None })).unwrap().is_none());
        db.add_chat(&id, &msg("1", 4000, Speaker::Participant { device_id: "d/1".into(), name: Some("Débora".into()) })).unwrap().unwrap();
        let lines = db.transcript(&id).unwrap();
        assert_eq!(lines.iter().map(|l| (l.start_ms, l.chat)).collect::<Vec<_>>(), [(4000, true), (5000, false), (9000, true)]);
        // Found like speech, counted apart from it.
        assert_eq!(db.search("placa").unwrap().iter().filter(|s| s.chat).count(), 2);
        let m = db.meeting(&id).unwrap().unwrap();
        assert_eq!((m.segments, m.last_activity_ms), (1, 9000));
        let stats = db.speaker_stats(&id).unwrap();
        assert_eq!(stats.iter().map(|s| (s.speaker.as_str(), s.segments)).collect::<Vec<_>>(), [("Ana", 1)]);
        let hits = db.meetings_filtered(&MeetingFilter { participant: Some("debora".into()), ..Default::default() }).unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn participant_filters_also_see_captions() {
        let mut db = Db::in_memory().unwrap();
        let id = meeting_at(&db, 1000, "teams", "So legendas");
        let caption = Caption { device_id: "d/9".into(), speaker: Some("Beatriz".into()), first_ms: 1000, last_ms: 3000, text: "Oi".into(), lang: None };
        db.set_captions(&id, &[caption]).unwrap();
        let hits = db.meetings_filtered(&MeetingFilter { participant: Some("beatriz".into()), ..Default::default() }).unwrap();
        assert_eq!(hits.len(), 1);
        // A meeting told only by captions still has its people.
        let stats = db.speaker_stats_for(&[id.clone()]).unwrap();
        assert_eq!((stats[&id][0].speaker.as_str(), stats[&id][0].segments, stats[&id][0].speaking_ms), ("Beatriz", 1, 2000));
    }

    #[test]
    fn search_by_participant_and_by_speaker() {
        let db = Db::in_memory().unwrap();
        let id = meeting_at(&db, 1000, "meet", "A");
        let bia = Speaker::Participant { device_id: "d/2".into(), name: Some("Bia".into()) };
        db.add_segment(&id, &seg(0, ana(), "O orçamento fechou."), false).unwrap();
        db.add_segment(&id, &seg(5000, bia, "O orçamento estourou."), false).unwrap();
        let count = |f: SearchFilter| db.search_filtered("orcamento", &f).unwrap().len();
        assert_eq!(count(SearchFilter { speaker: Some("BIA".into()), ..Default::default() }), 1);
        assert_eq!(count(SearchFilter { participant: Some("bia".into()), ..Default::default() }), 2);
        assert_eq!(count(SearchFilter { participant: Some("carlos".into()), ..Default::default() }), 0);
    }

    #[test]
    fn a_meeting_without_an_end_ends_with_its_last_activity() {
        let mut db = Db::in_memory().unwrap();
        let id = meeting_at(&db, 1000, "meet", "A");
        assert_eq!(db.meeting(&id).unwrap().unwrap().last_activity_ms, 1000);
        db.add_segment(&id, &seg(5000, ana(), "Oi."), false).unwrap();
        let caption = Caption { device_id: "d/1".into(), speaker: None, first_ms: 7000, last_ms: 9000, text: "Oi".into(), lang: None };
        db.set_captions(&id, &[caption]).unwrap();
        assert_eq!(db.meeting(&id).unwrap().unwrap().last_activity_ms, 9000);

        let finished = meeting_at(&db, 100, "meet", "B");
        db.finish_meeting(&finished, &MeetingInfo::default(), 500, &[]).unwrap();
        let empty = meeting_at(&db, 3000, "meet", "C");
        // Ended ones stay as they are; the rest get their last activity.
        assert_eq!(db.close_orphans().unwrap().len(), 2);
        assert_eq!(db.meeting(&id).unwrap().unwrap().ended_ms, Some(9000));
        assert_eq!(db.meeting(&empty).unwrap().unwrap().ended_ms, Some(3000));
        assert_eq!(db.meeting(&finished).unwrap().unwrap().ended_ms, Some(500));
        assert!(db.close_orphans().unwrap().is_empty());
        assert!(!db.close_meeting(&id).unwrap());
    }

    #[test]
    fn counts_who_spoke_in_many_meetings_at_once() {
        let db = Db::in_memory().unwrap();
        let (a, b) = (meeting_at(&db, 1000, "meet", "A"), meeting_at(&db, 2000, "meet", "B"));
        db.add_segment(&a, &seg(0, ana(), "Um."), false).unwrap();
        db.add_segment(&b, &seg(0, Speaker::Me { name: None }, "Dois."), false).unwrap();
        db.add_segment(&b, &seg(2000, Speaker::Me { name: None }, "Tres."), false).unwrap();
        let stats = db.speaker_stats_for(&[a.clone(), b.clone()]).unwrap();
        assert_eq!((stats[&a].len(), stats[&a][0].speaker.as_str()), (1, "Ana"));
        assert_eq!((stats[&b][0].speaker.as_str(), stats[&b][0].segments), ("Você", 2));
        assert!(db.speaker_stats_for(&[]).unwrap().is_empty());
    }
}
