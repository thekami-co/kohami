use super::*;

fn submit(
    c: &mut Connection,
    page: i64,
    text: &str,
    origin: &str,
    images: Vec<Vec<u8>>,
    draft_revision: Option<i64>,
) -> Result<(i64, i64)> {
    begin(
        c,
        page,
        text.into(),
        origin.into(),
        "test-model".into(),
        images,
        draft_revision,
    )
}

fn complete(c: &mut Connection, id: i64, text: &str) -> Result<()> {
    finish(c, id, text.into(), "complete".into())
}

#[test]
fn draft_survives_calls_and_stale_sends_but_cannot_regrow_after_submission() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let id = snapshot(&mut c)?.settings.last_page_id;
    save_draft(&mut c, id, "newer typing".into(), 3)?;
    submit(&mut c, id, "earlier submission", "typed", vec![], Some(2))?;
    submit(&mut c, id, "spoken", "call", vec![], Some(3))?;
    save_draft(&mut c, id, "stale typing".into(), 2)?;
    assert_eq!(page(&mut c, id)?.draft, "newer typing");
    submit(
        &mut c,
        id,
        "current submission",
        "dictated",
        vec![],
        Some(4),
    )?;
    save_draft(&mut c, id, "late debounce".into(), 4)?;
    let chat = page(&mut c, id)?;
    assert_eq!((chat.draft.as_str(), chat.draft_revision), ("", 4));
    assert_eq!(
        (&chat.messages[2].origin[..], &chat.messages[3].origin[..]),
        ("call", "call")
    );
    assert!(!snapshot(&mut c)?.pages[0].has_draft);
    save_draft(&mut c, id, "after send".into(), 5)?;
    assert_eq!(page(&mut c, id)?.draft, "after send");
    Ok(())
}

#[test]
fn new_chat_reuses_only_empty_draft_free_pages_and_titles_at_grapheme_boundaries() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let first = snapshot(&mut c)?.settings.last_page_id;
    assert_eq!(new_page(&mut c, first, true)?, first);
    save_draft(&mut c, first, " ".into(), 1)?;
    let second = new_page(&mut c, first, true)?;
    assert_ne!(first, second);

    let glyphs = "👩‍💻".repeat(48);
    submit(
        &mut c,
        second,
        &format!("\n     \n{glyphs}Z\nother line"),
        "typed",
        vec![],
        None,
    )?;
    assert_eq!(snapshot(&mut c)?.pages[0].title, glyphs);
    let third = new_page(&mut c, second, true)?;
    rename_page(&mut c, third, "My manually named chat")?;
    submit(&mut c, third, "Unrelated", "typed", vec![], None)?;
    assert_eq!(snapshot(&mut c)?.pages[0].title, "My manually named chat");

    let fourth = new_page(&mut c, third, false)?;
    submit(&mut c, fourth, " \n", "typed", vec![vec![1]], None)?;
    assert_eq!(snapshot(&mut c)?.pages[0].title, "Image");
    Ok(())
}

#[test]
fn generated_chat_title_replaces_only_the_opening_fallback() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let id = snapshot(&mut c)?.settings.last_page_id;
    let (first, _) = submit(&mut c, id, "Opening prompt", "typed", vec![], None)?;
    let (later, _) = submit(&mut c, id, "Later prompt", "typed", vec![], None)?;
    assert!(needs_title(&c, id, first)?);
    assert!(!needs_title(&c, id, later)?);
    assert_eq!(snapshot(&mut c)?.pages[0].title, "Opening prompt");
    assert!(!save_generated_title(&c, id, "  ")?);
    assert!(save_generated_title(
        &c,
        id,
        "\n“Orchard planning”\nExtra text"
    )?);
    assert!(!save_generated_title(&c, id, "Second result")?);
    assert!(!needs_title(&c, id, first)?);
    assert_eq!(search(&mut c, "orchard")?[0].page_id, id);

    let other = new_page(&mut c, id, false)?;
    let (first, _) = submit(&mut c, other, "Another opening", "call", vec![], None)?;
    assert!(needs_title(&c, other, first)?);
    rename_page(&mut c, other, "Manual title")?;
    assert!(!save_generated_title(&c, other, "Late result")?);
    assert_eq!(snapshot(&mut c)?.pages[0].title, "Manual title");
    delete_page(&mut c, other)?;
    assert!(!save_generated_title(&c, other, "Deleted chat")?);
    Ok(())
}

#[test]
fn search_tracks_title_reply_and_page_deletion_without_removing_shared_memory() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let id = snapshot(&mut c)?.settings.last_page_id;
    rename_page(&mut c, id, "Orchard catalog")?;
    let (user, assistant) = submit(&mut c, id, "A plum variety", "typed", vec![vec![1]], None)?;
    complete(&mut c, assistant, "Persimmon is different")?;
    let title_hit = search(&mut c, "orch")?.remove(0);
    assert_eq!((title_hit.page_id, title_hit.message_id), (id, None));
    assert_eq!(search(&mut c, "plum")?[0].message_id, Some(user));
    assert_eq!(
        search(&mut c, "\"persimmon\"")?[0].message_id,
        Some(assistant)
    );
    assert!(search(&mut c, "plum OR persimmon")?.is_empty());

    rename_page(&mut c, id, "Botanical catalog")?;
    assert!(search(&mut c, "orchard")?.is_empty());
    assert_eq!(search(&mut c, "botanical")?[0].page_id, id);
    save_draft(&mut c, id, "unsent description".into(), 1)?;
    let dir = tempfile::tempdir()?;
    let file = MemoryFile::beside(&dir.path().join("profile.sqlite3"));
    let fact = file.save("I prefer plums")?;
    let replacement = delete_page(&mut c, id)?;
    assert_ne!(replacement, id);
    assert_eq!(snapshot(&mut c)?.settings.last_page_id, replacement);
    assert!(images(&c, user)?.is_empty());
    assert!(page(&mut c, id).is_err());
    assert!(save_draft(&mut c, id, "late".into(), 2).is_err());
    assert!(search(&mut c, "plum")?.is_empty());
    assert!(search(&mut c, "botanical")?.is_empty());
    assert_eq!(file.get(fact.id)?.text, "I prefer plums");
    Ok(())
}

#[test]
fn retry_replaces_only_the_latest_unfinished_answer_and_context_has_no_duplicate_user() -> Result<()>
{
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let id = snapshot(&mut c)?.settings.last_page_id;
    let (_, previous) = submit(&mut c, id, "earlier", "typed", vec![], None)?;
    complete(&mut c, previous, "earlier response")?;
    let (_, older_failed) = submit(&mut c, id, "incomplete", "typed", vec![vec![9]], None)?;
    finish(&mut c, older_failed, "".into(), "failed".into())?;
    let (user, failed) = submit(
        &mut c,
        id,
        "image question",
        "dictated",
        vec![vec![2], vec![1]],
        None,
    )?;
    finish(&mut c, failed, "obsolete fragment".into(), "failed".into())?;
    assert!(!history_has_images(&mut c, id, user)?);
    assert!(retry_user(&mut c, id, older_failed).is_err());
    assert_eq!(retry_user(&mut c, id, failed)?.id, user);
    let (same_user, replacement) = retry(&mut c, id, failed, "new-model".into())?;
    assert_eq!(same_user, user);
    assert!(replacement > failed);
    assert!(finish(&mut c, failed, "late".into(), "complete".into()).is_err());
    assert!(search(&mut c, "obsolete")?.is_empty());
    let past = history_exchanges(&c, id, user, 10)?;
    assert_eq!(
        past.iter()
            .map(|pair| (pair.user_text.as_str(), pair.assistant_text.as_str()))
            .collect::<Vec<_>>(),
        [("earlier", "earlier response")]
    );
    complete(&mut c, replacement, "final response")?;
    let past = history_exchanges(&c, id, replacement + 1, 1)?;
    let [pair] = past.as_slice() else {
        panic!("Expected only the latest completed exchange");
    };
    assert_eq!(pair.user_text, "image question");
    assert_eq!(pair.assistant_text, "final response");
    assert_eq!(pair.image_count, 2);
    assert_eq!(images(&c, pair.user_id)?, [vec![2], vec![1]]);
    assert!(history_has_images(&mut c, id, replacement + 1)?);
    let chat = page(&mut c, id)?;
    assert_eq!(
        chat.messages
            .iter()
            .filter(|m| m.content == "image question")
            .count(),
        1
    );
    assert_eq!(
        chat.messages.last().unwrap().model.as_deref(),
        Some("new-model")
    );
    Ok(())
}

#[test]
fn failed_settings_write_leaves_previous_settings_intact() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let previous = read_settings(&c)?;
    c.execute_batch(
        "CREATE TRIGGER reject_settings BEFORE UPDATE ON settings
         WHEN new.theme = 'bad' BEGIN SELECT RAISE(ABORT, 'cannot save theme'); END;",
    )?;
    assert!(
        update_settings(&mut c, |s| {
            s.name = "Unsaved name".into();
            s.theme = "bad".into();
        })
        .is_err()
    );
    assert_eq!(read_settings(&c)?, previous);
    let saved = update_settings(&mut c, |s| s.reduced_motion = true)?;
    assert!(saved.reduced_motion);
    assert_eq!(saved, read_settings(&c)?);
    assert_eq!(saved.name, previous.name);
    Ok(())
}

#[test]
fn failed_reveal_keeps_last_selected_chat() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let first = read_settings(&c)?.last_page_id;
    let second = new_page(&mut c, first, false)?;
    let (user, _) = submit(&mut c, first, "first chat", "typed", vec![], None)?;
    assert!(open_page(&mut c, first, Some(user + 100)).is_err());
    assert_eq!(read_settings(&c)?.last_page_id, second);
    let (data, target) = open_page(&mut c, first, Some(user))?;
    assert_eq!(data.messages[0].id, user);
    assert!(target.is_none());
    assert_eq!(read_settings(&c)?.last_page_id, first);
    Ok(())
}

#[test]
fn keyset_batches_are_chronological_and_never_mix_chats_or_overlap() -> Result<()> {
    let (mut c, _) = open_connection(Path::new(":memory:"))?;
    let first = snapshot(&mut c)?.settings.last_page_id;
    let second = new_page(&mut c, first, false)?;
    let mut all = Vec::new();
    for n in 0..30 {
        let (user, reply) = submit(
            &mut c,
            first,
            &format!("Question {n}"),
            "typed",
            vec![],
            None,
        )?;
        complete(&mut c, reply, "answer")?;
        all.extend([user, reply]);
        submit(&mut c, second, "Other chat", "typed", vec![], None)?;
    }
    let ids = |rows: Vec<Message>| rows.into_iter().map(|m| m.id).collect::<Vec<_>>();
    let newest = ids(page(&mut c, first)?.messages);
    assert_eq!(newest, all[10..]);
    assert_eq!(ids(older_messages(&mut c, first, newest[0])?), all[..10]);
    assert_eq!(ids(messages_from(&c, first, all[4])?), all[4..54]);
    assert_eq!(ids(newer_messages(&mut c, first, all[53])?), all[54..]);
    Ok(())
}

#[test]
fn settings_reasoning_and_pending_recovery_survive_worker_reopen() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("nested/settings.sqlite3");
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    runtime.block_on(async {
        let db = Db::open_at(&path).await?;
        let (chat, assistant) = db
            .call(|c| {
                let old = snapshot(c)?;
                assert!(!old.settings.web_search_enabled);
                assert_eq!(old.settings.search_provider, "parallel");
                assert!(!old.settings.speak_replies);
                assert!(!old.settings.rvc_enabled);
                assert_eq!(old.settings.rvc_tuning, RvcTuning::default());
                let initial = old.settings.last_page_id;
                pin_page(c, initial, true)?;
                let chat = new_page(c, initial, false)?;
                update_settings(c, |s| {
                    s.name = "Local name".into();
                    s.auto_updates = false;
                    s.model = Some("test-model".into());
                    s.rvc_tuning = RvcTuning {
                        pitch: 7,
                        index_mix: 0,
                    };
                })?;
                assert!(update_settings(c, |s| s.name = "  ".into()).is_err());
                set_reasoning(c, "test-model", Some("\"low\""))?;
                set_reasoning(c, "boolean-model", Some("false"))?;
                let (_, assistant) = submit(c, chat, "pending at exit", "typed", vec![], None)?;
                Ok((chat, assistant))
            })
            .await?;
        drop(db);

        let db = Db::open_at(&path).await?;
        db.call(move |c| {
            let state = snapshot(c)?;
            assert_eq!(state.settings.name, "Local name");
            assert!(!state.settings.auto_updates);
            assert_eq!(
                state.settings.rvc_tuning,
                RvcTuning {
                    pitch: 7,
                    index_mix: 0,
                }
            );
            assert_eq!(state.settings.last_page_id, chat);
            assert!(state.pages[0].pinned);
            assert_eq!(reasoning(c, "test-model")?.as_deref(), Some("\"low\""));
            assert_eq!(reasoning(c, "boolean-model")?.as_deref(), Some("false"));
            set_reasoning(c, "test-model", None)?;
            assert_eq!(reasoning(c, "test-model")?, None);
            let message = page(c, chat)?.messages.pop().unwrap();
            assert_eq!(
                (message.id, message.status.as_str()),
                (assistant, "interrupted")
            );
            Ok(())
        })
        .await
    })
}

#[tokio::test]
async fn onboarding_reopens_until_agent_and_completion_are_saved() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profile.sqlite3");
    let db = Db::open_at(&path).await?;
    assert!(db.needs_onboarding());
    db.call(|c| {
        let page = read_settings(c)?.last_page_id;
        save_draft(c, page, "keep this draft".into(), 1)?;
        assert!(complete_onboarding(c, |s| s.name.clear()).is_err());
        Ok(())
    })
    .await?;
    drop(db);

    let db = Db::open_at(&path).await?;
    assert!(db.needs_onboarding());
    db.call(|c| {
        complete_onboarding(c, |s| {
            s.name = "Moss".into();
            s.system_prompt = "Use examples.".into();
            s.model = Some("qwen3:1.7b".into());
            s.avatar_png = Some(vec![1, 2, 3]);
        })
    })
    .await?;
    drop(db);

    let db = Db::open_at(path).await?;
    assert!(!db.needs_onboarding());
    let profile = db.call(snapshot).await?;
    assert!(profile.pages[0].has_draft);
    assert_eq!(profile.settings.name, "Moss");
    assert_eq!(profile.settings.system_prompt, "Use examples.");
    assert_eq!(profile.settings.model.as_deref(), Some("qwen3:1.7b"));
    assert_eq!(profile.settings.avatar_png.as_deref(), Some(&[1, 2, 3][..]));
    Ok(())
}

#[tokio::test]
async fn onboarding_does_not_interrupt_preexisting_profiles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("legacy.sqlite3");
    {
        let (mut c, _) = open_connection(&path)?;
        update_settings(&mut c, |s| {
            s.name = "Existing agent".into();
            s.theme = "mocha".into();
            s.web_search_enabled = true;
        })?;
        c.execute_batch(
            "DROP TABLE pending_onboarding; DROP TABLE rvc_tuning;
             ALTER TABLE settings DROP COLUMN auto_updates;
             ALTER TABLE settings DROP COLUMN search_always_allow;",
        )?;
    }
    let db = Db::open_at(path).await?;
    assert!(!db.needs_onboarding());
    let settings = db.call(snapshot).await?.settings;
    assert_eq!(settings.name, "Existing agent");
    assert_eq!(settings.theme, "mocha");
    assert!(settings.web_search_enabled);
    assert!(!settings.search_always_allow);
    assert!(settings.auto_updates);
    assert_eq!(settings.rvc_tuning, RvcTuning::default());
    Ok(())
}

#[tokio::test]
async fn always_allow_search_persists_but_resets_when_disabled_or_provider_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profile.sqlite3");
    let db = Db::open_at(&path).await?;
    db.call(|c| {
        update_settings(c, |s| {
            s.web_search_enabled = true;
            s.search_always_allow = true;
        })
    })
    .await?;
    drop(db);

    Db::open_at(&path)
        .await?
        .call(|c| {
            assert!(snapshot(c)?.settings.search_always_allow);
            update_settings(c, |s| s.web_search_enabled = false)?;
            assert!(!update_settings(c, |s| s.web_search_enabled = true)?.search_always_allow);
            update_settings(c, |s| s.search_always_allow = true)?;
            assert!(!update_settings(c, |s| s.search_provider = "you".into())?.search_always_allow);
            Ok(())
        })
        .await
}

#[tokio::test]
async fn memory_migration_retries_safely_and_edits_survive_reopen() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profile.sqlite3");
    let text_path = path.with_extension("memory.txt");
    let (mut c, _) = open_connection(&path)?;
    c.execute_batch(
        "PRAGMA user_version=1;
         CREATE TABLE memories (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             text TEXT NOT NULL,
             normalized TEXT NOT NULL UNIQUE,
             updated_at INTEGER NOT NULL,
             revision INTEGER NOT NULL DEFAULT 1
         );
         CREATE VIRTUAL TABLE memory_search USING fts5(text, content='memories', content_rowid='id');
         CREATE TRIGGER memories_insert AFTER INSERT ON memories BEGIN
             INSERT INTO memory_search(rowid, text) VALUES (new.id, new.text);
         END;
         INSERT INTO memories VALUES (8, 'Prefers quiet hotels', 'prefers quiet hotels', 123, 4);",
    )?;

    fs::write(&text_path, r#"{"last_id":0,"entries":[]}"#)?;
    let error = open_connection(&path).unwrap_err();
    assert!(format!("{error:#}").contains("conflicts with legacy memories"));
    assert_eq!(
        c.query_row("SELECT text FROM memories", [], |row| row
            .get::<_, String>(0))?,
        "Prefers quiet hotels"
    );
    fs::remove_file(&text_path)?;
    // Simulate a stop after file replacement but before the SQLite migration commits.
    let tx = c.transaction()?;
    MemoryFile::beside(&path).migrate(&tx)?;
    tx.rollback()?;
    drop(c);

    let db = Db::open_at(&path).await?;
    let result = db
        .with_memory(|c, file| {
            let count: i64 = c.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name IN ('memories', 'memory_search')",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0);
            file.recall(c, "What do you remember about my hotels?", 5)
        })
        .await?;
    assert_eq!(
        result,
        [Memory {
            id: 8,
            text: "Prefers quiet hotels".into(),
            updated_at: 123,
            revision: 4
        }]
    );
    assert!(fs::read_to_string(&text_path)?.contains("Prefers quiet hotels"));

    db.write_memory(|file| file.update(8, 4, "Likes small hotels\nwith a quiet lobby"))
        .await?;
    assert!(db.write_memory(|file| file.forget(8, 4)).await.is_err());
    drop(db);
    let reopened = Db::open_at(&path).await?;
    let entries = reopened
        .with_memory(|_, file| file.search("HOT lobb", 5))
        .await?;
    assert_eq!(entries[0].text, "Likes small hotels\nwith a quiet lobby");
    let duplicate = reopened
        .write_memory(|file| file.save("likes SMALL hotels with a quiet lobby"))
        .await?;
    assert_eq!(duplicate.id, 8);
    reopened
        .call(|c| update_settings(c, |s| s.memory_enabled = false))
        .await?;
    assert!(
        reopened
            .with_memory(|c, file| file.recall(c, "hotels", 5))
            .await?
            .is_empty()
    );
    reopened.write_memory(MemoryFile::clear).await?;
    let new_entry = reopened.write_memory(|file| file.save("New fact")).await?;
    assert!(new_entry.id > duplicate.id);
    assert!(!fs::read_to_string(&text_path)?.contains("hotels"));
    Ok(())
}

#[test]
fn unsupported_schema_error_reports_path_and_keeps_the_database() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("future.sqlite3");
    let c = Connection::open(&path)?;
    c.execute_batch(
        "PRAGMA user_version=9; CREATE TABLE future(text TEXT); INSERT INTO future VALUES ('keep me');",
    )?;
    drop(c);
    let error = open_connection(&path).unwrap_err();
    assert!(format!("{error:#}").contains("Unsupported SQLite schema version 9"));
    assert!(error.to_string().contains(&path.display().to_string()));
    let text: String =
        Connection::open(path)?.query_row("SELECT text FROM future", [], |r| r.get(0))?;
    assert_eq!(text, "keep me");
    Ok(())
}

#[test]
fn memory_revisions_block_stale_edits_and_disabling_only_stops_recall() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("profile.sqlite3");
    let (mut c, _) = open_connection(&path)?;
    let file = MemoryFile::beside(&path);
    let original = file.save("I prefer Rust")?;
    assert_eq!(file.save("  i  prefer RUST  ")?.id, original.id);
    assert_eq!(
        file.recall(&c, "What do you remember about me?", 5)?[0].id,
        original.id
    );
    file.update(original.id, original.revision, "I prefer Python")?;
    assert!(
        file.update(original.id, original.revision, "I prefer Swift")
            .is_err()
    );
    assert!(file.forget(original.id, original.revision).is_err());
    assert!(file.search("rust", 5)?.is_empty());
    assert_eq!(file.recall(&c, "Python", 5)?[0].text, "I prefer Python");
    update_settings(&mut c, |s| s.memory_enabled = false)?;
    assert!(file.recall(&c, "Python", 5)?.is_empty());
    let edited = file.search("", 5)?.remove(0);
    assert_eq!(edited.text, "I prefer Python");
    file.forget(edited.id, edited.revision)?;
    assert!(file.search("", 5)?.is_empty());
    Ok(())
}

#[test]
fn markdown_export_preserves_code_and_attachment_links_but_excludes_private_data() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let database = dir.path().join("profile.sqlite3");
    let (mut c, _) = open_connection(&database)?;
    let id = snapshot(&mut c)?.settings.last_page_id;
    update_settings(&mut c, |s| {
        s.name = "Local agent".into();
        s.system_prompt = "Private prompt".into();
    })?;
    MemoryFile::beside(&database).save("Private memory")?;
    save_draft(&mut c, id, "Unsent draft".into(), 1)?;
    let (_, assistant) = submit(
        &mut c,
        id,
        "```text\ncode here\n```",
        "call",
        vec![vec![42, 1, 2]],
        None,
    )?;
    finish(
        &mut c,
        assistant,
        "```rust\nfn partial()".into(),
        "interrupted".into(),
    )?;
    submit(&mut c, id, "following message", "typed", vec![], None)?;

    let path = dir.path().join("Export with spaces.md");
    markdown::export(&mut c, id, &path)?;
    let text = fs::read_to_string(path)?;
    assert!(text.contains("```text\ncode here\n```"));
    assert!(text.contains("## Local agent (Interrupted)\n\n```rust\nfn partial()\n```\n\n## You"));
    for excluded in ["Private prompt", "Private memory", "Unsent draft"] {
        assert!(!text.contains(excluded));
    }
    let link = text
        .split_once("![Attachment 1](")
        .unwrap()
        .1
        .split_once(')')
        .unwrap()
        .0;
    assert!(Path::new(link).is_relative());
    assert_eq!(fs::read(dir.path().join(link))?, [42, 1, 2]);
    Ok(())
}
