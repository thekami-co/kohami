CREATE TABLE pages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    pinned INTEGER NOT NULL DEFAULT 0,
    title_fixed INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX pages_activity ON pages(updated_at DESC, id DESC);
CREATE TABLE settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    name TEXT NOT NULL,
    avatar_png BLOB,
    system_prompt TEXT NOT NULL DEFAULT '',
    theme TEXT NOT NULL DEFAULT 'system',
    font TEXT NOT NULL DEFAULT 'geist',
    reduced_motion INTEGER NOT NULL DEFAULT 0,
    model TEXT,
    last_page_id INTEGER REFERENCES pages(id) ON DELETE SET NULL,
    memory_enabled INTEGER NOT NULL DEFAULT 1,
    web_search_enabled INTEGER NOT NULL DEFAULT 0,
    search_provider TEXT NOT NULL DEFAULT 'parallel',
    speak_replies INTEGER NOT NULL DEFAULT 0,
    rvc_enabled INTEGER NOT NULL DEFAULT 0,
    rvc_model TEXT,
    rvc_index TEXT
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    page_id INTEGER NOT NULL REFERENCES pages(id) ON DELETE CASCADE,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    content TEXT NOT NULL,
    origin TEXT NOT NULL CHECK (origin IN ('typed', 'dictated', 'call')),
    status TEXT NOT NULL CHECK (status IN ('pending', 'complete', 'failed', 'interrupted')),
    model TEXT,
    reply_to INTEGER UNIQUE REFERENCES messages(id) ON DELETE CASCADE,
    CHECK ((role = 'assistant') = (reply_to IS NOT NULL))
);
CREATE INDEX messages_by_page ON messages(page_id, id);
CREATE INDEX messages_pending ON messages(id) WHERE status='pending';
CREATE INDEX messages_complete_replies ON messages(page_id, id)
    WHERE role='assistant' AND status='complete';
CREATE TABLE images (
    id INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    png BLOB NOT NULL
);
CREATE INDEX images_by_message ON images(message_id, id);
CREATE VIEW visible_messages AS
    SELECT id, page_id, role, content, origin, status, model, reply_to,
           EXISTS(SELECT 1 FROM images i WHERE i.message_id = m.id) AS has_images
    FROM messages m;
CREATE TABLE drafts (
    page_id INTEGER PRIMARY KEY REFERENCES pages(id) ON DELETE CASCADE,
    text TEXT NOT NULL,
    revision INTEGER NOT NULL
);
CREATE TABLE reasoning (
    model TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
);

CREATE VIRTUAL TABLE page_search USING fts5(title, content='pages', content_rowid='id');
CREATE TRIGGER pages_insert AFTER INSERT ON pages BEGIN
    INSERT INTO page_search(rowid, title) VALUES (new.id, new.title);
END;
CREATE TRIGGER pages_delete AFTER DELETE ON pages BEGIN
    INSERT INTO page_search(page_search, rowid, title) VALUES ('delete', old.id, old.title);
END;
CREATE TRIGGER pages_rename AFTER UPDATE OF title ON pages WHEN old.title <> new.title BEGIN
    INSERT INTO page_search(page_search, rowid, title) VALUES ('delete', old.id, old.title);
    INSERT INTO page_search(rowid, title) VALUES (new.id, new.title);
END;

CREATE VIRTUAL TABLE message_search USING fts5(content, content='messages', content_rowid='id');
CREATE TRIGGER messages_insert AFTER INSERT ON messages BEGIN
    INSERT INTO message_search(rowid, content) VALUES (new.id, new.content);
END;
CREATE TRIGGER messages_delete AFTER DELETE ON messages BEGIN
    INSERT INTO message_search(message_search, rowid, content) VALUES ('delete', old.id, old.content);
END;
CREATE TRIGGER messages_edit AFTER UPDATE OF content ON messages WHEN old.content <> new.content BEGIN
    INSERT INTO message_search(message_search, rowid, content) VALUES ('delete', old.id, old.content);
    INSERT INTO message_search(rowid, content) VALUES (new.id, new.content);
END;

