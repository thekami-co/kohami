pub mod markdown;
mod memory;

pub(crate) use memory::{Memory, MemoryFile};

use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use directories::BaseDirs;
use rusqlite::{Connection, OptionalExtension, Params, Row, TransactionBehavior, params};
use tokio::sync::{mpsc, oneshot};
use unicode_segmentation::UnicodeSegmentation;

use crate::voice::RvcTuning;

const MESSAGE_BATCH: i64 = 50;
const NEW_CHAT: &str = "New chat";
const SEARCH_LIMIT: i64 = 100;

const SCHEMA: &str = include_str!("store/schema.sql");

type Job = Box<dyn FnOnce(&mut Connection, &MemoryFile) + Send>;

#[derive(Clone)]
pub struct Db {
    jobs: mpsc::Sender<Job>,
    needs_onboarding: bool,
}

pub fn data_dir() -> Result<PathBuf> {
    let dirs = BaseDirs::new().context("Could not locate the local data directory")?;
    Ok(dirs.data_local_dir().join("kohami"))
}

impl Db {
    pub async fn open() -> Result<Self> {
        Self::open_at(data_dir()?.join("kohami.sqlite3")).await
    }

    pub async fn open_at(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_owned();
        let (jobs, mut incoming) = mpsc::channel::<Job>(32);
        let (ready, opening) = oneshot::channel();
        thread::Builder::new()
            .name("kohami-db".into())
            .spawn(move || {
                let (mut c, needs_onboarding) = match open_connection(&path) {
                    Ok(opened) => opened,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(needs_onboarding)).is_err() {
                    return;
                }
                let memory = MemoryFile::beside(&path);
                while let Some(job) = incoming.blocking_recv() {
                    job(&mut c, &memory);
                }
            })
            .context("Could not start the database worker")?;
        let needs_onboarding = opening
            .await
            .context("Database worker stopped while opening")??;
        Ok(Self {
            jobs,
            needs_onboarding,
        })
    }

    pub(crate) fn needs_onboarding(&self) -> bool {
        self.needs_onboarding
    }

    pub async fn call<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.with_memory(move |c, _| f(c)).await
    }

    pub async fn with_memory<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection, &MemoryFile) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let (send, receive) = oneshot::channel();
        self.jobs
            .send(Box::new(move |c, memory| {
                let _ = send.send(f(c, memory));
            }))
            .await
            .map_err(|_| anyhow!("Database worker stopped"))?;
        receive.await.context("Database worker stopped")?
    }

    pub async fn write_memory<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&MemoryFile) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.with_memory(move |c, memory| {
            // Serialize file replacements across processes without writing memories to SQLite.
            let _lock = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            f(memory)
        })
        .await
    }
}

fn open_connection(path: &Path) -> Result<(Connection, bool)> {
    (|| -> Result<(Connection, bool)> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).context("Could not create the local data directory")?;
        }
        let mut c = Connection::open(path)?;
        c.busy_timeout(Duration::from_secs(5))?;
        c.pragma_update(None, "foreign_keys", true)?;
        let version: i64 = c.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(
            matches!(version, 0..=2),
            "Unsupported SQLite schema version {version}"
        );
        c.pragma_update(None, "journal_mode", "WAL")?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        // Additive: older builds ignore these tables and keep opening schema version 2.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS pending_onboarding (
                id INTEGER PRIMARY KEY CHECK (id = 1)
            );
            CREATE TABLE IF NOT EXISTS rvc_tuning (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                pitch INTEGER NOT NULL CHECK (pitch BETWEEN -12 AND 12),
                index_mix INTEGER NOT NULL CHECK (index_mix BETWEEN 0 AND 100)
            );",
        )?;
        let tuning = RvcTuning::default();
        tx.execute(
            "INSERT OR IGNORE INTO rvc_tuning (id, pitch, index_mix) VALUES (1, ?1, ?2)",
            params![tuning.pitch, tuning.index_mix],
        )?;
        match version {
            0 => {
                tx.execute_batch(SCHEMA)?;
                let page = insert_page(&tx)?;
                tx.execute(
                    "INSERT INTO settings(id, name, last_page_id) VALUES (1, 'Kohami', ?1)",
                    [page],
                )?;
                tx.execute("INSERT INTO pending_onboarding VALUES (1)", [])?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            1 => {
                MemoryFile::beside(path).migrate(&tx)?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            2 => {}
            _ => bail!("Unsupported SQLite schema version {version}"),
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('settings') WHERE name='auto_updates')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            tx.execute_batch(
                "ALTER TABLE settings ADD COLUMN auto_updates INTEGER NOT NULL DEFAULT 1
                 CHECK (auto_updates IN (0, 1));",
            )?;
        }
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('settings') WHERE name='search_always_allow')",
            [],
            |row| row.get::<_, bool>(0),
        )? {
            tx.execute_batch(
                "ALTER TABLE settings ADD COLUMN search_always_allow INTEGER NOT NULL DEFAULT 0
                 CHECK (search_always_allow IN (0, 1));",
            )?;
        }
        tx.execute(
            "UPDATE messages SET status = 'interrupted' WHERE status = 'pending'",
            [],
        )?;
        let needs_onboarding = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_onboarding)",
            [],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok((c, needs_onboarding))
    })()
    .with_context(|| format!("Could not open Kohami database at {}", path.display()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub name: String,
    pub system_prompt: String,
    pub theme: String,
    pub font: String,
    pub reduced_motion: bool,
    pub auto_updates: bool,
    pub model: Option<String>,
    pub last_page_id: i64,
    pub memory_enabled: bool,
    pub web_search_enabled: bool,
    pub search_always_allow: bool,
    pub search_provider: String,
    pub speak_replies: bool,
    pub rvc_enabled: bool,
    pub rvc_model: Option<String>,
    pub rvc_index: Option<String>,
    pub(crate) rvc_tuning: RvcTuning,
    pub avatar_png: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub id: i64,
    pub title: String,
    pub pinned: bool,
    pub has_draft: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub settings: Settings,
    pub pages: Vec<Page>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub role: String,
    pub content: String,
    pub origin: String,
    pub status: String,
    pub model: Option<String>,
    pub has_images: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatPage {
    pub messages: Vec<Message>,
    pub draft: String,
    pub draft_revision: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub page_id: i64,
    pub message_id: Option<i64>,
    pub title: String,
    pub snippet: String,
}

/// The offline benchmark needs only the selected voice, never chat contents
/// or migrations. A fresh profile may not have a database yet.
pub(crate) fn selected_voice(dir: &Path) -> Result<Option<(String, RvcTuning)>> {
    let path = dir.join("kohami.sqlite3");
    if !path.try_exists()? {
        return Ok(None);
    }
    let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(c.query_row(
        "SELECT rvc_model, pitch, index_mix FROM settings JOIN rvc_tuning USING (id)
         WHERE settings.id = 1 AND rvc_model IS NOT NULL",
        [],
        |row| {
            Ok((
                row.get(0)?,
                RvcTuning {
                    pitch: row.get(1)?,
                    index_mix: row.get(2)?,
                },
            ))
        },
    )
    .optional()?)
}

fn read_settings(c: &Connection) -> Result<Settings> {
    Ok(c.query_row(
        "SELECT name, system_prompt, theme, font, reduced_motion, model, last_page_id,
                memory_enabled, web_search_enabled, search_provider, speak_replies,
                rvc_enabled, rvc_model, rvc_index, avatar_png, pitch, index_mix, auto_updates,
                search_always_allow
         FROM settings JOIN rvc_tuning USING (id)
         WHERE settings.id = 1",
        [],
        |r| {
            Ok(Settings {
                name: r.get(0)?,
                system_prompt: r.get(1)?,
                theme: r.get(2)?,
                font: match r.get::<_, String>(3)? {
                    old if matches!(old.as_str(), "system" | "inter") => "geist".into(),
                    font => font,
                },
                reduced_motion: r.get(4)?,
                auto_updates: r.get(17)?,
                model: r.get(5)?,
                last_page_id: r.get(6)?,
                memory_enabled: r.get(7)?,
                web_search_enabled: r.get(8)?,
                search_always_allow: r.get(18)?,
                search_provider: r.get(9)?,
                speak_replies: r.get(10)?,
                rvc_enabled: r.get(11)?,
                rvc_model: r.get(12)?,
                rvc_index: r.get(13)?,
                avatar_png: r.get(14)?,
                rvc_tuning: RvcTuning {
                    pitch: r.get(15)?,
                    index_mix: r.get(16)?,
                },
            })
        },
    )?)
}

pub fn update_settings(c: &mut Connection, update: impl FnOnce(&mut Settings)) -> Result<Settings> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let settings = write_settings(&tx, update)?;
    tx.commit()?;
    Ok(settings)
}

pub(crate) fn complete_onboarding(
    c: &mut Connection,
    update: impl FnOnce(&mut Settings),
) -> Result<Settings> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let settings = write_settings(&tx, update)?;
    tx.execute("DELETE FROM pending_onboarding", [])?;
    tx.commit()?;
    Ok(settings)
}

fn write_settings(c: &Connection, update: impl FnOnce(&mut Settings)) -> Result<Settings> {
    let mut s = read_settings(c)?;
    let previous_tuning = s.rvc_tuning;
    let previous_provider = s.search_provider.clone();
    update(&mut s);
    if !s.web_search_enabled || s.search_provider != previous_provider {
        s.search_always_allow = false;
    }
    ensure!(!s.name.trim().is_empty(), "Enter an agent name");
    c.execute(
        "UPDATE settings SET name=?1, system_prompt=?2, theme=?3, font=?4, reduced_motion=?5,
                model=?6, last_page_id=?7, memory_enabled=?8, web_search_enabled=?9,
                search_provider=?10, speak_replies=?11, rvc_enabled=?12, rvc_model=?13,
                rvc_index=?14, avatar_png=?15, auto_updates=?16, search_always_allow=?17 WHERE id=1",
        params![
            s.name,
            s.system_prompt,
            s.theme,
            s.font,
            s.reduced_motion,
            s.model,
            s.last_page_id,
            s.memory_enabled,
            s.web_search_enabled,
            s.search_provider,
            s.speak_replies,
            s.rvc_enabled,
            s.rvc_model,
            s.rvc_index,
            s.avatar_png,
            s.auto_updates,
            s.search_always_allow
        ],
    )?;
    if s.rvc_tuning != previous_tuning {
        c.execute(
            "UPDATE rvc_tuning SET pitch=?1, index_mix=?2 WHERE id=1",
            params![s.rvc_tuning.pitch, s.rvc_tuning.index_mix],
        )?;
    }
    Ok(s)
}

pub fn snapshot(c: &mut Connection) -> Result<Snapshot> {
    let tx = c.transaction()?;
    let settings = read_settings(&tx)?;
    let pages = {
        let mut stmt = tx.prepare_cached(
            "SELECT id, title, pinned,
                    EXISTS(SELECT 1 FROM drafts d WHERE d.page_id=p.id AND d.text<>'')
             FROM pages p ORDER BY pinned DESC, updated_at DESC, id DESC",
        )?;
        stmt.query_map([], |r| {
            Ok(Page {
                id: r.get(0)?,
                title: r.get(1)?,
                pinned: r.get(2)?,
                has_draft: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    tx.commit()?;
    Ok(Snapshot { settings, pages })
}

// Resolve same-millisecond events in worker order, including when the system clock moves back.
fn page_activity(c: &Connection) -> Result<i64> {
    Ok(c.query_row(
        "SELECT max(CAST(unixepoch('subsec') * 1000 AS INTEGER),
                    COALESCE((SELECT max(updated_at)+1 FROM pages), 0))",
        [],
        |r| r.get(0),
    )?)
}

fn insert_page(c: &Connection) -> Result<i64> {
    c.execute(
        "INSERT INTO pages(title, updated_at) VALUES (?1, ?2)",
        params![NEW_CHAT, page_activity(c)?],
    )?;
    Ok(c.last_insert_rowid())
}

fn select_page(c: &Connection, id: i64) -> Result<()> {
    let updated = c.execute(
        "UPDATE settings SET last_page_id=?1 WHERE id=1 AND EXISTS(SELECT 1 FROM pages WHERE id=?1)",
        [id],
    )?;
    ensure!(updated == 1, "This chat no longer exists");
    Ok(())
}

pub fn new_page(c: &mut Connection, current: i64, reuse: bool) -> Result<i64> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let empty = reuse
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pages WHERE id=?1)
            AND NOT EXISTS(SELECT 1 FROM messages WHERE page_id=?1)
            AND NOT EXISTS(SELECT 1 FROM drafts WHERE page_id=?1 AND text<>'')",
            [current],
            |r| r.get::<_, bool>(0),
        )?;
    let id = if empty { current } else { insert_page(&tx)? };
    select_page(&tx, id)?;
    tx.commit()?;
    Ok(id)
}

pub fn rename_page(c: &mut Connection, id: i64, title: &str) -> Result<()> {
    let title = title.trim();
    ensure!(!title.is_empty(), "Enter a chat title");
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let count = tx.execute(
        "UPDATE pages SET title=?2, title_fixed=1, updated_at=?3 WHERE id=?1",
        params![id, title, page_activity(&tx)?],
    )?;
    ensure!(count == 1, "This chat no longer exists");
    tx.commit()?;
    Ok(())
}

pub fn pin_page(c: &mut Connection, id: i64, pinned: bool) -> Result<()> {
    let count = c.execute(
        "UPDATE pages SET pinned=?2 WHERE id=?1",
        params![id, pinned],
    )?;
    ensure!(count == 1, "This chat no longer exists");
    Ok(())
}

pub fn delete_page(c: &mut Connection, id: i64) -> Result<i64> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let deleted = tx.execute("DELETE FROM pages WHERE id=?1", [id])?;
    ensure!(deleted == 1, "This chat no longer exists");
    let current: Option<i64> =
        tx.query_row("SELECT last_page_id FROM settings WHERE id=1", [], |r| {
            r.get(0)
        })?;
    let current = if let Some(current) = current {
        current
    } else {
        let next = tx
            .query_row(
                "SELECT id FROM pages ORDER BY pinned DESC, updated_at DESC, id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let next = match next {
            Some(next) => next,
            None => insert_page(&tx)?,
        };
        select_page(&tx, next)?;
        next
    };
    tx.commit()?;
    Ok(current)
}

fn row_message(r: &Row<'_>, column: usize) -> rusqlite::Result<Message> {
    Ok(Message {
        id: r.get(column)?,
        role: r.get(column + 1)?,
        content: r.get(column + 2)?,
        origin: r.get(column + 3)?,
        status: r.get(column + 4)?,
        model: r.get(column + 5)?,
        has_images: r.get(column + 6)?,
    })
}

fn message_batch(
    c: &Connection,
    sql: &str,
    params: impl Params,
    reverse: bool,
) -> Result<Vec<Message>> {
    let mut stmt = c.prepare_cached(sql)?;
    let mut messages = stmt
        .query_map(params, |r| row_message(r, 0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if reverse {
        messages.reverse();
    }
    Ok(messages)
}

pub fn page(c: &mut Connection, id: i64) -> Result<ChatPage> {
    let tx = c.transaction()?;
    let data = read_page(&tx, id)?;
    tx.commit()?;
    Ok(data)
}

pub fn open_page(
    c: &mut Connection,
    id: i64,
    reveal: Option<i64>,
) -> Result<(ChatPage, Option<Vec<Message>>)> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let data = read_page(&tx, id)?;
    let target = match reveal {
        Some(mid) if !data.messages.iter().any(|m| m.id == mid) => {
            Some(messages_from(&tx, id, mid)?)
        }
        _ => None,
    };
    select_page(&tx, id)?;
    tx.commit()?;
    Ok((data, target))
}

fn read_page(c: &Connection, id: i64) -> Result<ChatPage> {
    let (draft, draft_revision) = c
        .query_row(
            "SELECT coalesce(d.text, ''), coalesce(d.revision, 0)
         FROM pages p LEFT JOIN drafts d ON d.page_id=p.id WHERE p.id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("This chat no longer exists")?;
    let messages = message_batch(
        c,
        "SELECT id, role, content, origin, status, model, has_images FROM visible_messages
         WHERE page_id=?1 ORDER BY id DESC LIMIT ?2",
        params![id, MESSAGE_BATCH],
        true,
    )?;
    Ok(ChatPage {
        messages,
        draft,
        draft_revision,
    })
}

pub fn older_messages(c: &mut Connection, page: i64, before: i64) -> Result<Vec<Message>> {
    message_batch(
        c,
        "SELECT id, role, content, origin, status, model, has_images FROM visible_messages
         WHERE page_id=?1 AND id<?2 ORDER BY id DESC LIMIT ?3",
        params![page, before, MESSAGE_BATCH],
        true,
    )
}

pub fn newer_messages(c: &mut Connection, page: i64, after: i64) -> Result<Vec<Message>> {
    message_batch(
        c,
        "SELECT id, role, content, origin, status, model, has_images FROM visible_messages
         WHERE page_id=?1 AND id>?2 ORDER BY id LIMIT ?3",
        params![page, after, MESSAGE_BATCH],
        false,
    )
}

fn messages_from(c: &Connection, page: i64, from: i64) -> Result<Vec<Message>> {
    let messages = message_batch(
        c,
        "SELECT id, role, content, origin, status, model, has_images FROM visible_messages
         WHERE page_id=?1 AND id>=?2 ORDER BY id LIMIT ?3",
        params![page, from, MESSAGE_BATCH],
        false,
    )?;
    ensure!(
        messages.first().is_some_and(|m| m.id == from),
        "This message no longer exists"
    );
    Ok(messages)
}

pub fn save_draft(c: &mut Connection, page: i64, text: String, revision: i64) -> Result<()> {
    c.execute(
        "INSERT INTO drafts(page_id, text, revision) VALUES (?1, ?2, ?3)
         ON CONFLICT(page_id) DO UPDATE SET text=excluded.text, revision=excluded.revision
         WHERE excluded.revision > drafts.revision",
        params![page, text, revision],
    )?;
    Ok(())
}

fn assistant_message(
    c: &Connection,
    page: i64,
    user: i64,
    origin: &str,
    model: &str,
) -> Result<i64> {
    c.execute(
        "INSERT INTO messages(page_id, role, content, origin, status, model, reply_to)
         VALUES (?1, 'assistant', '', ?2, 'pending', ?3, ?4)",
        params![page, origin, model, user],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn begin(
    c: &mut Connection,
    page: i64,
    text: String,
    origin: String,
    model: String,
    images: Vec<Vec<u8>>,
    draft_revision: Option<i64>,
) -> Result<(i64, i64)> {
    ensure!(
        !text.trim().is_empty() || !images.is_empty(),
        "Enter a message or attach an image"
    );
    let title = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| {
            let end = line
                .grapheme_indices(true)
                .nth(48)
                .map_or(line.len(), |(end, _)| end);
            &line[..end]
        })
        .unwrap_or("Image");
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "INSERT INTO messages(page_id, role, content, origin, status, model)
         VALUES (?1, 'user', ?2, ?3, 'complete', ?4)",
        params![page, text, origin, model],
    )?;
    let user = tx.last_insert_rowid();
    if !images.is_empty() {
        let mut insert =
            tx.prepare_cached("INSERT INTO images(message_id, png) VALUES (?1, ?2)")?;
        for image in images {
            insert.execute(params![user, image])?;
        }
    }
    let assistant = assistant_message(&tx, page, user, &origin, &model)?;
    let first_user = needs_title(&tx, page, user)?;
    tx.execute(
        "UPDATE pages SET title=CASE WHEN ?4 THEN ?2 ELSE title END,
                          updated_at=?3 WHERE id=?1",
        params![page, title, page_activity(&tx)?, first_user],
    )?;
    if let Some(revision) = draft_revision.filter(|_| origin != "call") {
        // Keep the empty row as a revision watermark against a late debounce.
        tx.execute(
            "INSERT INTO drafts(page_id, text, revision) VALUES (?1, '', ?2)
             ON CONFLICT(page_id) DO UPDATE SET text='', revision=excluded.revision
             WHERE excluded.revision >= drafts.revision",
            params![page, revision],
        )?;
    }
    tx.commit()?;
    Ok((user, assistant))
}

pub(crate) fn needs_title(c: &Connection, page: i64, user: i64) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM pages WHERE id=?1 AND title_fixed=0
          AND ?2=(SELECT min(id) FROM messages WHERE page_id=?1 AND role='user'))",
        params![page, user],
        |row| row.get(0),
    )?)
}

pub(crate) fn save_generated_title(c: &Connection, page: i64, title: &str) -> Result<bool> {
    let title = title.trim().lines().next().unwrap_or_default().trim();
    let title = title.trim_matches(['"', '“', '”', '`']).trim();
    let end = title
        .grapheme_indices(true)
        .nth(48)
        .map_or(title.len(), |(end, _)| end);
    if title.is_empty() {
        return Ok(false);
    }
    Ok(c.execute(
        "UPDATE pages SET title=?2, title_fixed=1 WHERE id=?1 AND title_fixed=0",
        params![page, &title[..end]],
    )? == 1)
}

pub fn finish(c: &mut Connection, id: i64, text: String, status: String) -> Result<()> {
    ensure!(
        matches!(status.as_str(), "complete" | "failed" | "interrupted"),
        "Invalid reply status"
    );
    ensure!(
        status != "complete" || !text.trim().is_empty(),
        "Empty completed reply"
    );
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let parent: Option<i64> = tx.query_row(
        "UPDATE messages SET content=?2, status=?3 WHERE id=?1 AND role='assistant' AND status='pending'
         RETURNING page_id",
        params![id, text, status],
        |r| r.get(0),
    ).optional()?;
    let parent = parent.context("This reply is no longer pending")?;
    tx.execute(
        "UPDATE pages SET updated_at=?2 WHERE id=?1",
        params![parent, page_activity(&tx)?],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn retry_user(c: &mut Connection, page: i64, assistant: i64) -> Result<Message> {
    c.query_row(
        "SELECT u.id, u.role, u.content, u.origin, u.status, u.model, u.has_images
         FROM messages a JOIN visible_messages u ON u.id=a.reply_to
         WHERE a.id=?2 AND a.page_id=?1 AND a.role='assistant'
            AND a.status IN ('failed', 'interrupted')
            AND a.id=(SELECT max(id) FROM messages WHERE page_id=?1)",
        params![page, assistant],
        |r| row_message(r, 0),
    )
    .optional()?
    .context("Only the latest unfinished reply can be retried")
}

pub fn retry(c: &mut Connection, page: i64, assistant: i64, model: String) -> Result<(i64, i64)> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (user, origin): (i64, String) = tx
        .query_row(
            "DELETE FROM messages WHERE id=?2 AND page_id=?1 AND role='assistant'
            AND status IN ('failed', 'interrupted')
            AND id=(SELECT max(id) FROM messages WHERE page_id=?1)
         RETURNING reply_to, origin",
            params![page, assistant],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .context("Only the latest unfinished reply can be retried")?;
    let assistant = assistant_message(&tx, page, user, &origin, &model)?;
    tx.execute(
        "UPDATE pages SET updated_at=?2 WHERE id=?1",
        params![page, page_activity(&tx)?],
    )?;
    tx.commit()?;
    Ok((user, assistant))
}

pub fn images(c: &Connection, message: i64) -> Result<Vec<Vec<u8>>> {
    let mut stmt = c.prepare_cached("SELECT png FROM images WHERE message_id=?1 ORDER BY id")?;
    Ok(stmt
        .query_map([message], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) struct HistoryExchange {
    pub user_id: i64,
    pub user_text: String,
    pub assistant_text: String,
    pub image_count: usize,
}

pub(crate) fn history_exchanges(
    c: &Connection,
    page: i64,
    before: i64,
    limit: usize,
) -> Result<Vec<HistoryExchange>> {
    let mut stmt = c.prepare_cached(
        "SELECT u.id, u.content, a.content,
                (SELECT count(*) FROM images i WHERE i.message_id=u.id)
         FROM messages a JOIN messages u ON a.reply_to=u.id
         WHERE a.page_id=?1 AND a.id<?2 AND a.role='assistant' AND a.status='complete'
         ORDER BY a.id DESC LIMIT ?3",
    )?;
    let mut exchanges = stmt
        .query_map(params![page, before, i64::try_from(limit)?], |r| {
            Ok(HistoryExchange {
                user_id: r.get(0)?,
                user_text: r.get(1)?,
                assistant_text: r.get(2)?,
                image_count: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    exchanges.reverse();
    Ok(exchanges)
}

pub fn history_has_images(c: &mut Connection, page: i64, before: i64) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages a JOIN images i ON i.message_id=a.reply_to
                       WHERE a.page_id=?1 AND a.id<?2 AND a.status='complete')",
        params![page, before],
        |r| r.get(0),
    )?)
}

fn fts_query<'a>(terms: impl Iterator<Item = &'a str>, separator: &str) -> String {
    let mut query = String::new();
    for term in terms.filter(|term| term.chars().any(char::is_alphanumeric)) {
        if !query.is_empty() {
            query.push_str(separator);
        }
        query.push('"');
        for ch in term.chars() {
            if ch == '"' {
                query.push('"');
            }
            query.push(ch);
        }
        query.push_str("\"*");
    }
    query
}

pub fn search(c: &mut Connection, query: &str) -> Result<Vec<SearchHit>> {
    let query = fts_query(query.split_whitespace(), " ");
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = c.prepare_cached(
        "SELECT p.id, NULL, p.title, '', 0 AS kind, page_search.rank AS score
         FROM page_search JOIN pages p ON p.id=page_search.rowid
         WHERE page_search MATCH ?1
         UNION ALL
         SELECT p.id, m.id, p.title, snippet(message_search, 0, '', '', '…', 18), 1, message_search.rank
         FROM message_search JOIN messages m ON m.id=message_search.rowid JOIN pages p ON p.id=m.page_id
         WHERE message_search MATCH ?1
         ORDER BY kind, score, 1 DESC, 2 DESC LIMIT ?2",
    )?;
    Ok(stmt
        .query_map(params![query, SEARCH_LIMIT], |r| {
            Ok(SearchHit {
                page_id: r.get(0)?,
                message_id: r.get(1)?,
                title: r.get(2)?,
                snippet: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn reasoning(c: &mut Connection, model: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT value_json FROM reasoning WHERE model=?1",
        [model],
        |r| r.get(0),
    )
    .optional()?)
}

pub fn set_reasoning(c: &mut Connection, model: &str, value_json: Option<&str>) -> Result<()> {
    if let Some(value_json) = value_json {
        c.execute(
            "INSERT INTO reasoning(model, value_json) VALUES (?1, ?2)
             ON CONFLICT(model) DO UPDATE SET value_json=excluded.value_json",
            params![model, value_json],
        )?;
    } else {
        c.execute("DELETE FROM reasoning WHERE model=?1", [model])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
