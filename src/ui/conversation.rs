use super::*;
use crate::store::{ChatPage, Message};

pub(super) struct Row {
    pub(super) message: Message,
    pub(super) markdown: Option<Entity<TextViewState>>,
    pub(super) thumbs: Option<Vec<Arc<gpui_kit::Image>>>,
}

impl From<Message> for Row {
    fn from(message: Message) -> Self {
        Self {
            message,
            markdown: None,
            thumbs: None,
        }
    }
}

pub(super) struct ChatView {
    pub(super) draft: String,
    pub(super) revision: i64,
    pub(super) attachments: Vec<Attachment>,
    pub(super) rows: Vec<Row>,
    pub(super) list: ListState,
    pub(super) loading_older: bool,
    pub(super) older: bool,
    pub(super) gap_after: Option<i64>,
    pub(super) folder: Option<Arc<FileGrant>>,
    pub(super) skill: Option<String>,
    pub(super) note: Option<String>,
    pub(super) unsaved: HashMap<i64, &'static str>,
    pub(super) sources: HashMap<i64, Vec<crate::tools::search::SearchHit>>,
    pub(super) expanded: HashSet<i64>,
}

impl ChatView {
    fn new(data: ChatPage) -> Self {
        let list = ListState::new(data.messages.len(), ListAlignment::Top, px(220.));
        list.set_follow_mode(FollowMode::Tail);
        list.scroll_to_end();
        let older = data.messages.len() >= 50;
        Self {
            draft: data.draft,
            revision: data.draft_revision,
            attachments: Vec::new(),
            rows: data.messages.into_iter().map(Row::from).collect(),
            list,
            loading_older: false,
            older,
            gap_after: None,
            folder: None,
            skill: None,
            note: None,
            unsaved: HashMap::new(),
            sources: HashMap::new(),
            expanded: HashSet::new(),
        }
    }

    pub(super) fn append(&mut self, row: Message) {
        let end = self.rows.len();
        self.list.splice(end..end, 1);
        self.rows.push(row.into());
    }

    pub(super) fn remove_message(&mut self, id: i64) {
        if let Some(index) = self.rows.iter().position(|r| r.message.id == id) {
            self.rows.remove(index);
            self.list.splice(index..index + 1, 0);
        }
    }

    fn insert_messages(&mut self, index: usize, messages: Vec<Message>) {
        self.list.splice(index..index, messages.len());
        self.rows
            .splice(index..index, messages.into_iter().map(Row::from));
    }

    fn reveal(&mut self, target: Option<Vec<Message>>, reveal: Option<i64>) {
        if let Some(target) = target
            && !reveal.is_some_and(|mid| self.rows.iter().any(|r| r.message.id == mid))
        {
            self.gap_after = target
                .last()
                .map(|m| m.id)
                .filter(|end| self.rows.first().is_some_and(|row| row.message.id > *end));
            let mut rows: Vec<_> = target.into_iter().map(Row::from).collect();
            rows.append(&mut self.rows);
            rows.sort_unstable_by_key(|r| r.message.id);
            rows.dedup_by_key(|r| r.message.id);
            self.rows = rows;
            self.list.reset(self.rows.len());
            self.older = true;
        }
        if let Some(index) =
            reveal.and_then(|mid| self.rows.iter().position(|r| r.message.id == mid))
        {
            self.list.pause_following_tail();
            self.list.scroll_to_reveal_item(index);
        }
    }

    pub(super) fn replace_reply(&mut self, id: i64, text: &str, append: bool, cx: &mut App) {
        let Some(index) = self.rows.iter().position(|row| row.message.id == id) else {
            return;
        };
        let row = &mut self.rows[index];
        if append {
            row.message.content.push_str(text);
        } else {
            row.message.content.clear();
            row.message.content.push_str(text);
        }
        if let Some(state) = &row.markdown {
            state.update(cx, |state, cx| {
                if append {
                    state.push_str(text, cx);
                } else {
                    state.set_text(text, cx);
                }
            });
        }
        self.list.remeasure_items(index..index + 1);
    }

    pub(super) fn remove_submitted_attachments(&mut self, submitted: &[Arc<gpui_kit::Image>]) {
        self.attachments
            .retain(|a| !submitted.iter().any(|thumb| Arc::ptr_eq(&a.thumb, thumb)));
    }
}

impl Kohami {
    pub(super) fn install_view(&mut self, page: i64, data: ChatPage) {
        self.revision = self.revision.max(data.draft_revision);
        self.chats
            .entry(page)
            .or_insert_with(|| ChatView::new(data));
    }

    pub(super) fn restore_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self
            .chats
            .get(&self.page)
            .map(|v| v.draft.clone())
            .unwrap_or_default();
        self.updating_composer = true;
        self.composer
            .update(cx, |input, cx| input.set_value(draft, window, cx));
        self.updating_composer = false;
        self.focus_composer(window, cx);
    }

    pub(super) fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.composer.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx))
        });
    }

    pub(super) fn draft_changed(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get_mut(&self.page) else {
            return;
        };
        let text = self.composer.read(cx).value();
        if text.as_ref() == view.draft {
            return;
        }
        self.queued_message = None;
        self.revision += 1;
        view.draft = text.to_string();
        view.revision = self.revision;
        let page = self.page;
        self.draft_timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = weak.update(cx, |state, cx| state.flush_draft(page, cx));
        }));
        cx.notify();
    }

    fn flush_draft(&self, page: i64, cx: &mut Context<Self>) {
        let (Some(db), Some(chat)) = (self.db.clone(), self.chats.get(&page)) else {
            return;
        };
        let text = chat.draft.clone();
        let revision = chat.revision;
        let task = self.runtime.spawn(async move {
            db.call(move |c| store::save_draft(c, page, text, revision))
                .await
        });
        cx.spawn(async move |weak, cx| {
            if let Ok(Err(e)) = task.await {
                let _ = weak.update(cx, |state, cx| {
                    state.show_toast(ToastKind::Error, format!("Couldn't save draft: {e}"), cx);
                });
            }
        })
        .detach();
    }

    pub(super) fn show_page(
        &mut self,
        id: i64,
        reveal: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
        self.queued_message = None;
        if id != self.page || self.speech.dictating() {
            self.stop_audio();
        }
        if id != self.page {
            self.flush_draft(self.page, cx);
        }
        self.navigation += 1;
        let nav = self.navigation;
        self.panel = Panel::None;
        self.surface = Surface::Chat;
        self.compact_rail = false;
        self.unread.remove(&id);
        self.loading_page = true;
        self.run(
            window,
            cx,
            async move { db.call(move |c| store::open_page(c, id, reveal)).await },
            move |state, r, window, cx| {
                if state.navigation != nav {
                    return;
                }
                state.loading_page = false;
                match r {
                    Ok((data, target)) => {
                        state.page = id;
                        state.install_view(id, data);
                        if let Some(view) = state.chats.get_mut(&id) {
                            view.reveal(target, reveal);
                        }
                        state.restore_draft(window, cx);
                    }
                    Err(e) => state.show_toast(ToastKind::Error, e.to_string(), cx),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queued_message = None;
        let Some(db) = self.db.clone() else {
            return;
        };
        if self.speech.dictating() {
            self.stop_audio();
            cx.notify();
        }
        let current = self.page;
        let reuse = self
            .chats
            .get(&current)
            .is_some_and(|v| v.attachments.is_empty() && v.draft.trim().is_empty())
            && !self.active.as_ref().is_some_and(|a| a.page == current);
        self.flush_draft(current, cx);
        self.run(
            window,
            cx,
            async move { db.call(move |c| store::new_page(c, current, reuse)).await },
            |state, r, window, cx| {
                match r {
                    Ok(id) => {
                        state.show_page(id, None, window, cx);
                        state.reload_pages(window, cx);
                    }
                    Err(e) => state.show_toast(ToastKind::Error, e.to_string(), cx),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn reload_pages(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(db) = self.db.clone() else {
            return;
        };
        self.run(
            window,
            cx,
            async move { db.call(store::snapshot).await },
            |state, r, _, cx| {
                if let Ok(snapshot) = r {
                    state.pages = snapshot.pages;
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn load_older(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.page;
        let (Some(db), Some(v)) = (self.db.clone(), self.chats.get_mut(&id)) else {
            return;
        };
        let Some(first) = v.rows.first().map(|r| r.message.id) else {
            return;
        };
        if v.loading_older || !v.older {
            return;
        }
        v.loading_older = true;
        self.run(
            window,
            cx,
            async move { db.call(move |c| store::older_messages(c, id, first)).await },
            move |s, r, _, cx| {
                if let Some(v) = s.chats.get_mut(&id) {
                    v.loading_older = false;
                    match r {
                        Ok(rows) => {
                            v.older = rows.len() >= 50;
                            v.insert_messages(0, rows);
                        }
                        Err(e) => v.note = Some(e.to_string()),
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn bridge_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.page;
        let Some(db) = self.db.clone() else {
            return;
        };
        let Some(after) = self
            .chats
            .get_mut(&page)
            .and_then(|view| view.gap_after.take())
        else {
            return;
        };
        self.run(
            window,
            cx,
            async move {
                db.call(move |c| store::newer_messages(c, page, after))
                    .await
            },
            move |s, result, _, cx| {
                if let Some(view) = s.chats.get_mut(&page) {
                    let index = view.rows.partition_point(|row| row.message.id <= after);
                    match result {
                        Ok(mut batch) => {
                            let next = view.rows.get(index).map(|row| row.message.id);
                            if let Some(next) = next
                                && let Some(overlap) = batch.iter().position(|m| m.id >= next)
                            {
                                batch.truncate(overlap);
                            }
                            view.gap_after = batch
                                .last()
                                .map(|m| m.id)
                                .filter(|_| batch.len() == 50 && next.is_some());
                            view.insert_messages(index, batch);
                        }
                        Err(e) => {
                            view.gap_after = Some(after);
                            view.note = Some(e.to_string());
                        }
                    }
                    cx.notify();
                }
            },
        );
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{Attachment, ChatPage, ChatView, image_asset};
    use std::sync::Arc;

    #[test]
    fn committing_an_attachment_leaves_its_replacement_in_the_composer() {
        let mut view = ChatView::new(ChatPage {
            messages: Vec::new(),
            draft: String::new(),
            draft_revision: 0,
        });
        let attachment = || Attachment {
            png: Vec::new(),
            thumb: image_asset(Vec::new()),
        };
        view.attachments.extend([attachment(), attachment()]);
        let submitted: Vec<_> = view.attachments.iter().map(|a| a.thumb.clone()).collect();

        view.attachments.remove(0);
        let replacement = attachment();
        let replacement_thumb = replacement.thumb.clone();
        view.attachments.push(replacement);
        view.remove_submitted_attachments(&submitted);

        let [remaining] = view.attachments.as_slice() else {
            panic!("only the replacement should remain in the composer");
        };
        assert!(Arc::ptr_eq(&remaining.thumb, &replacement_thumb));
    }
}
