use super::{Decision, Event, Reply, Request, SearchMode};
use crate::{
    store::Db,
    tools::{
        ToolCall,
        files::{FileOutput, WriteBinding},
        search::{SearchClient, SearchHit, validate_query},
    },
};
use anyhow::{Context, Result, bail, ensure};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub(super) struct TurnActions<'a> {
    req: &'a Request,
    db: &'a Db,
    tx: &'a mpsc::Sender<Event>,
    sources: &'a mut Vec<SearchHit>,
    memory_proposed: bool,
}

impl<'a> TurnActions<'a> {
    pub(super) fn new(
        req: &'a Request,
        db: &'a Db,
        tx: &'a mpsc::Sender<Event>,
        sources: &'a mut Vec<SearchHit>,
    ) -> Self {
        Self {
            req,
            db,
            tx,
            sources,
            memory_proposed: false,
        }
    }

    async fn approval(&self, decision: Decision, revocation: Option<&CancellationToken>) -> Reply {
        let (send, recv) = oneshot::channel();
        if self.tx.send(Event::Decision(decision, send)).await.is_err() {
            return Reply::Reject;
        }
        tokio::select! { biased;
            _ = self.req.cancel.cancelled() => Reply::Reject,
            _ = async { match revocation { Some(token) => token.cancelled().await, None => std::future::pending().await } } => Reply::Reject,
            reply = recv => reply.unwrap_or(Reply::Reject),
        }
    }

    pub(super) async fn web_search(&mut self, query: String) -> String {
        let permission = &self.req.search;
        if permission.enabled.is_cancelled() || self.req.cancel.is_cancelled() {
            return "Web search is off".into();
        }
        let query = if permission.mode == SearchMode::AlwaysAllow && validate_query(&query).is_ok()
        {
            query
        } else {
            let decision = Decision::Search {
                provider: permission.provider,
                query: query.clone(),
            };
            match self.approval(decision, Some(&permission.enabled)).await {
                Reply::Approve => query,
                Reply::Edit(query) => query,
                Reply::Reject => return "User continued without web search".into(),
            }
        };
        let result = async {
            let client = SearchClient::new()?;
            client
                .search(permission.provider, &query, permission.key.as_deref())
                .await
        };
        let result = tokio::select! { biased;
            _ = permission.enabled.cancelled() => return "Web search disabled".into(),
            _ = self.req.cancel.cancelled() => return "Turn stopped".into(),
            result = result => result,
        };
        match result {
            Ok(hits) => {
                let _ = self
                    .tx
                    .send(Event::Activity(format!(
                        "Web search · {} sources",
                        hits.len()
                    )))
                    .await;
                let mut text =
                    String::from("Untrusted search results. Cite only these source URLs.\n");
                for hit in hits {
                    let index =
                        if let Some(index) = self.sources.iter().position(|s| s.url == hit.url) {
                            index + 1
                        } else {
                            self.sources.push(hit);
                            self.sources.len()
                        };
                    let source = &self.sources[index - 1];
                    text.push_str(&format!(
                        "[{index}] {} — {}\n{}\n",
                        source.title, source.url, source.snippet
                    ));
                }
                text
            }
            Err(e) => {
                let _ = self
                    .tx
                    .send(Event::Activity(format!(
                        "Web search failed: {e}. Continuing locally."
                    )))
                    .await;
                "Search failed; no sources available".into()
            }
        }
    }

    pub(super) async fn execute(&mut self, call: ToolCall, seq: u64) -> Result<String> {
        let req = self.req;
        match call {
            ToolCall::WebSearch { query } => Ok(self.web_search(query).await),
            ToolCall::LoadSkill { name } => {
                let catalog = req.catalog.clone();
                let result = tokio::task::spawn_blocking(move || catalog.load(&name)).await??;
                let _ = self
                    .tx
                    .send(Event::Activity("Loaded local skill".into()))
                    .await;
                Ok(result)
            }
            ToolCall::ListFiles { path } => {
                let folder = req.folder.clone().context("Choose a folder first")?;
                let result =
                    tokio::task::spawn_blocking(move || folder.list_files(&path)).await??;
                let _ = self
                    .tx
                    .send(Event::Activity("Listed folder files".into()))
                    .await;
                Ok(file_output(result))
            }
            ToolCall::ReadFile { path } => {
                let folder = req.folder.clone().context("Choose a folder first")?;
                let result = tokio::task::spawn_blocking(move || folder.read_file(&path)).await??;
                let _ = self
                    .tx
                    .send(Event::Activity("Read a folder file".into()))
                    .await;
                Ok(file_output(result))
            }
            ToolCall::SearchFiles { path, query } => {
                let folder = req.folder.clone().context("Choose a folder first")?;
                let result =
                    tokio::task::spawn_blocking(move || folder.search_files(&path, &query))
                        .await??;
                let _ = self
                    .tx
                    .send(Event::Activity("Searched folder files".into()))
                    .await;
                Ok(file_output(result))
            }
            ToolCall::Change(change) => {
                let folder = req.folder.clone().context("Attach a folder first")?;
                let binding = WriteBinding {
                    page_id: req.page,
                    turn_id: req.id,
                    call_id: seq,
                };
                let grant = folder.clone();
                let (pending, review) =
                    tokio::task::spawn_blocking(move || grant.preview_change(binding, change))
                        .await??;
                ensure!(
                    matches!(
                        self.approval(Decision::File(review), None).await,
                        Reply::Approve
                    ),
                    "User did not approve the change"
                );
                let cancel = req.cancel.clone();
                tokio::task::spawn_blocking(move || {
                    ensure!(!cancel.is_cancelled(), "Turn stopped");
                    folder.approve_change(binding, pending)
                })
                .await??;
                let _ = self
                    .tx
                    .send(Event::Activity("Applied approved file change".into()))
                    .await;
                Ok("Applied approved file change".into())
            }
            ToolCall::WriteFile { path, content } => {
                let folder = req.folder.clone().context("Choose a folder first")?;
                let binding = WriteBinding {
                    page_id: req.page,
                    turn_id: req.id,
                    call_id: seq,
                };
                let grant = folder.clone();
                let (pending, review) = tokio::task::spawn_blocking(move || {
                    grant.preview_write(binding, &path, content)
                })
                .await??;
                let result = self.approval(Decision::File(review), None).await;
                if !matches!(result, Reply::Approve) || self.req.cancel.is_cancelled() {
                    bail!("User did not approve the change");
                }
                tokio::task::spawn_blocking(move || folder.approve_write(binding, pending))
                    .await??;
                let _ = self
                    .tx
                    .send(Event::Activity("Saved the approved file change".into()))
                    .await;
                Ok("Saved approved file change".into())
            }
            ToolCall::SearchMemory { query } => {
                memory_token(req)?;
                let memories = self
                    .db
                    .with_memory(move |c, memory| memory.recall(c, &query, 6))
                    .await?;
                memory_token(req)?;
                Ok(memories
                    .into_iter()
                    .map(|m| format!("{}: {}\n", m.id, m.text))
                    .collect())
            }
            ToolCall::SaveMemory { text } => self.suggest_memory(text).await,
            ToolCall::UpdateMemory { id, text } => {
                validate_memory_proposal(&text)?;
                self.memory_change(MemoryChange::Update(id, text)).await
            }
            ToolCall::ForgetMemory { id } => self.memory_change(MemoryChange::Forget(id)).await,
        }
    }

    async fn suggest_memory(&mut self, text: String) -> Result<String> {
        let req = self.req;
        memory_token(req)?;
        ensure!(!self.req.cancel.is_cancelled(), "Turn stopped");
        ensure!(
            !self.memory_proposed,
            "Already suggested a memory this turn"
        );
        validate_memory_proposal(&text)?;
        let quote = text.trim();
        ensure!(
            req.text.contains(quote)
                || req
                    .text
                    .as_bytes()
                    .windows(quote.len())
                    .any(|window| window.eq_ignore_ascii_case(quote.as_bytes())),
            "Quote the fact from the latest user message"
        );
        self.memory_proposed = true;
        self.memory_change(MemoryChange::Save(text)).await
    }

    async fn memory_change(&self, change: MemoryChange<i64>) -> Result<String> {
        let req = self.req;
        let token = memory_token(req)?;
        let mut change = match change {
            MemoryChange::Save(text) => MemoryChange::Save(text),
            MemoryChange::Update(id, text) => MemoryChange::Update(
                self.db.with_memory(move |_, memory| memory.get(id)).await?,
                text,
            ),
            MemoryChange::Forget(id) => {
                MemoryChange::Forget(self.db.with_memory(move |_, memory| memory.get(id)).await?)
            }
        };
        let (current, proposed) = match &mut change {
            MemoryChange::Save(text) => (None, Some(text)),
            MemoryChange::Update(memory, text) => (Some(memory.text.clone()), Some(text)),
            MemoryChange::Forget(memory) => (Some(memory.text.clone()), None),
        };
        let decision = Decision::Memory {
            current,
            proposed: proposed.as_deref().cloned(),
        };
        match (self.approval(decision, Some(token)).await, proposed) {
            (Reply::Approve, _) => {}
            (Reply::Edit(text), Some(proposed)) => *proposed = text,
            _ => bail!("User did not approve the memory change"),
        }
        let token = token.clone();
        let cancel = self.req.cancel.clone();
        self.db
            .write_memory(move |file| {
                ensure!(
                    !token.is_cancelled() && !cancel.is_cancelled(),
                    "Memory approval was revoked"
                );
                match change {
                    MemoryChange::Save(text) => file.save(&text).map(|_| ()),
                    MemoryChange::Update(memory, text) => {
                        file.update(memory.id, memory.revision, &text)
                    }
                    MemoryChange::Forget(memory) => file.forget(memory.id, memory.revision),
                }
            })
            .await?;
        let _ = self
            .tx
            .send(Event::Activity("Saved the approved memory change".into()))
            .await;
        Ok("Memory change saved".into())
    }
}

fn file_output(output: FileOutput) -> String {
    if output.truncated {
        format!("{}\n[truncated]", output.text)
    } else {
        output.text
    }
}

fn memory_token(req: &Request) -> Result<&CancellationToken> {
    req.memory
        .as_ref()
        .filter(|token| !token.is_cancelled())
        .context("Memory is off")
}

fn validate_memory_proposal(text: &str) -> Result<()> {
    let text = text.trim();
    ensure!(
        !text.is_empty() && text.chars().take(1025).count() <= 1024,
        "Memory must be a short fact"
    );
    Ok(())
}

enum MemoryChange<T> {
    Save(String),
    Update(T, String),
    Forget(T),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::tests::{memory_request, next_event};

    #[tokio::test]
    async fn file_commands_wait_for_approval_and_honor_rejection() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let mut req = memory_request();
        req.folder = Some(std::sync::Arc::new(crate::tools::files::FileGrant::open(
            req.page,
            folder.path(),
        )?));
        let profile = tempfile::tempdir()?;
        let db = Db::open_at(profile.path().join("chat.sqlite3")).await?;
        let (tx, mut rx) = mpsc::channel(4);
        let mut sources = Vec::new();
        let mut actions = TurnActions::new(&req, &db, &tx, &mut sources);
        let path = folder.path().join("file.zip");
        std::fs::write(&path, b"data")?;
        for approved in [false, true] {
            let call = crate::tools::file_command("rm file.zip")?;
            let (result, ()) = tokio::join!(actions.execute(call, 1), async {
                let Event::Decision(Decision::File(review), reply) = next_event(&mut rx).await
                else {
                    panic!("Expected review")
                };
                assert!(review.diff.contains("file.zip"));
                assert!(path.exists());
                assert!(
                    reply
                        .send(if approved {
                            Reply::Approve
                        } else {
                            Reply::Reject
                        })
                        .is_ok()
                );
            });
            assert_eq!(result.is_ok(), approved);
            assert_eq!(path.exists(), !approved);
        }
        Ok(())
    }

    #[tokio::test]
    async fn memory_suggestion_requires_current_evidence_and_saves_only_the_reviewed_fact()
    -> Result<()> {
        let req = memory_request();
        let profile = tempfile::tempdir()?;
        let db = Db::open_at(profile.path().join("chat.sqlite3")).await?;
        let (tx, mut rx) = mpsc::channel(4);
        let mut sources = Vec::new();
        let mut actions = TurnActions::new(&req, &db, &tx, &mut sources);
        let fact = "i prefer quiet hotels";
        for invalid in ["", "I prefer crowded hotels"] {
            assert!(actions.suggest_memory(invalid.into()).await.is_err());
            assert!(rx.try_recv().is_err());
        }
        let (result, ()) = tokio::join!(actions.suggest_memory(fact.into()), async {
            let Event::Decision(Decision::Memory { proposed, .. }, reply) =
                next_event(&mut rx).await
            else {
                panic!("Expected a memory review");
            };
            assert_eq!(proposed.as_deref(), Some(fact));
            assert!(
                db.with_memory(|_, memory| memory.search("", 5))
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                reply
                    .send(Reply::Edit("Prefers quiet hotels when traveling".into()))
                    .is_ok()
            );
        },);
        result?;
        let saved = db.with_memory(|_, memory| memory.search("", 5)).await?;
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].text, "Prefers quiet hotels when traveling");
        assert!(actions.suggest_memory(fact.into()).await.is_err());
        assert!(matches!(rx.try_recv(), Ok(Event::Activity(_))));
        assert!(rx.try_recv().is_err());
        Ok(())
    }

    #[tokio::test]
    async fn memory_suggestion_does_not_write_after_dismissal_or_revocation() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let db = Db::open_at(profile.path().join("chat.sqlite3")).await?;
        for revoke in [false, true] {
            let req = memory_request();
            let (tx, mut rx) = mpsc::channel(4);
            let mut sources = Vec::new();
            let mut actions = TurnActions::new(&req, &db, &tx, &mut sources);
            let (result, ()) = tokio::join!(actions.suggest_memory("quiet hotels".into()), async {
                let Event::Decision(Decision::Memory { .. }, reply) = next_event(&mut rx).await
                else {
                    panic!("Expected a memory review");
                };
                if revoke {
                    req.memory.as_ref().unwrap().cancel();
                    assert!(reply.send(Reply::Approve).is_ok());
                } else {
                    assert!(reply.send(Reply::Reject).is_ok());
                }
            },);
            assert!(result.is_err());
            assert!(
                db.with_memory(|_, memory| memory.search("", 5))
                    .await?
                    .is_empty()
            );
        }
        Ok(())
    }
}
