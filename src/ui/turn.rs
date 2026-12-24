use super::*;
use crate::store::Message;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct QueuedMessage {
    page: i64,
    revision: i64,
    origin: &'static str,
}

impl QueuedMessage {
    fn dispatch(intent: &mut Option<Self>, page: i64, revision: i64, safe: bool) -> Option<Self> {
        intent
            .take()
            .filter(|q| safe && q.page == page && q.revision == revision)
    }
}
impl ChatView {
    pub(super) fn plain_draft(&self) -> bool {
        self.attachments.is_empty() && self.folder.is_none() && self.skill.is_none()
    }
}
impl Kohami {
    pub(super) fn disarm_message(&mut self, cx: &mut Context<Self>) {
        if self.queued_message.take().is_some() {
            self.unsent(cx);
        }
    }
    fn unsent(&mut self, cx: &mut Context<Self>) {
        self.show_toast(
            ToastKind::Info,
            "Message not sent. Your draft is still here.",
            cx,
        );
    }
    pub(super) fn try_send_queued(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.queued_message.is_none() || self.model_selection.pending != 0 {
            return;
        }
        if self.current_model().is_none() {
            if self.downloads.active.is_none() {
                self.disarm_message(cx);
            }
            return;
        }
        let Some(view) = self.chats.get(&self.page) else {
            self.disarm_message(cx);
            return;
        };
        let safe = view.plain_draft()
            && !view.draft.trim().is_empty()
            && self.surface == Surface::Chat
            && self.modal.is_none()
            && self.active.is_none()
            && !self.loading_page
            && !self.closing
            && !self.saving_before_close
            && !self.speech.call_active()
            && !self.speech.dictating();
        if let Some(q) =
            QueuedMessage::dispatch(&mut self.queued_message, self.page, view.revision, safe)
        {
            self.start_turn(
                view.draft.clone(),
                q.origin,
                Some(q.revision),
                None,
                None,
                w,
                cx,
            );
        } else {
            self.unsent(cx);
        }
    }
}

impl Kohami {
    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading_page
            || self.queued_message.is_some()
            || self.closing
            || self.saving_before_close
            || self.surface != Surface::Chat
            || self.modal.is_some()
            || self.speech.call_active()
        {
            return;
        }
        let Some(chat) = self.chats.get(&self.page) else {
            return;
        };
        if chat.draft.trim().is_empty() && chat.attachments.is_empty() {
            return;
        }
        if !chat.attachments.is_empty() && self.current_model().is_some_and(|model| !model.vision) {
            return;
        }
        if let Some(a) = &self.active {
            if a.page != self.page {
                self.open_modal(Modal::Busy, window, cx);
            }
            return;
        }
        let origin = if self.speech.dictated {
            "dictated"
        } else {
            "typed"
        };
        let rev = chat.revision;
        if self.current_model().is_none() && self.downloads.active.is_some() {
            if chat.plain_draft() && !self.speech.dictating() {
                self.queued_message.get_or_insert(QueuedMessage {
                    page: self.page,
                    revision: rev,
                    origin,
                });
                cx.notify();
            }
            return;
        }
        self.start_turn(
            chat.draft.clone(),
            origin,
            Some(rev),
            None,
            None,
            window,
            cx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_turn(
        &mut self,
        text: String,
        origin: &'static str,
        revision: Option<i64>,
        retry: Option<i64>,
        speech: Option<mpsc::Sender<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(db), Ok(ollama), Some(settings), Some(view)) = (
            self.db.clone(),
            self.ollama.as_ref().cloned(),
            self.settings.as_ref(),
            self.chats.get(&self.page),
        ) else {
            return;
        };
        let Some(model) = self.current_model().map(|m| m.name.clone()) else {
            self.panel = Panel::Models;
            cx.notify();
            return;
        };
        let page = self.page;
        self.next_turn += 1;
        let id = self.next_turn;
        let cancel = CancellationToken::new();
        let (images, submitted_attachments) = if revision.is_some() {
            view.attachments
                .iter()
                .map(|a| (a.png.clone(), a.thumb.clone()))
                .unzip()
        } else {
            (Vec::new(), Vec::new())
        };
        let request = chat::Request {
            page,
            id,
            text: text.clone(),
            origin,
            model: model.clone(),
            name: settings.name.clone(),
            instructions: settings.system_prompt.clone(),
            images,
            revision,
            retry,
            skill: view.skill.clone(),
            catalog: self.catalog.clone(),
            folder: view.folder.clone(),
            search: chat::SearchPermission {
                provider: self.provider(),
                mode: if !settings.web_search_enabled {
                    chat::SearchMode::ExplicitOnly
                } else if settings.search_always_allow {
                    chat::SearchMode::AlwaysAllow
                } else {
                    chat::SearchMode::Review
                },
                key: self.brave_key.clone(),
                enabled: self.web_epoch.clone(),
            },
            memory: settings.memory_enabled.then(|| self.memory_epoch.clone()),
            cancel: cancel.clone(),
            speech,
        };
        self.active = Some(Active {
            page,
            id,
            answer: None,
            first_text_at: None,
            retry,
            model,
            origin,
            submitted: text,
            revision,
            submitted_attachments,
            cancel,
            approval: None,
            activities: Vec::new(),
        });
        self.panel = Panel::None;
        let (send, mut recv) = mpsc::channel(32);
        self.runtime.spawn(chat::run(request, db, ollama, send));
        cx.spawn_in(window, async move |weak, cx| {
            while let Some(event) = recv.recv().await {
                if cx
                    .update(|window, cx| {
                        weak.update(cx, |state, cx| state.turn_event(id, event, window, cx))
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn turn_event(
        &mut self,
        id: u64,
        event: chat::Event,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, chat::Event::Titled) {
            self.reload_pages(window, cx);
            return;
        }
        let Some(active) = self.active.as_mut().filter(|a| a.id == id) else {
            return;
        };
        let page = active.page;
        let shown = page == self.page && self.surface == Surface::Chat;
        let mut notify = shown;
        match event {
            chat::Event::Titled => unreachable!(),
            chat::Event::Committed {
                user,
                answer,
                omitted,
            } => {
                active.answer = Some(answer);
                let submitted_attachments = std::mem::take(&mut active.submitted_attachments);
                if let Some(v) = self.chats.get_mut(&page) {
                    if let Some(retry) = active.retry {
                        v.remove_message(retry);
                    } else {
                        v.append(Message {
                            id: user,
                            role: "user".into(),
                            content: std::mem::take(&mut active.submitted),
                            origin: active.origin.into(),
                            status: "complete".into(),
                            model: Some(active.model.clone()),
                            has_images: !submitted_attachments.is_empty(),
                        });
                    }
                    v.append(Message {
                        id: answer,
                        role: "assistant".into(),
                        content: String::new(),
                        origin: active.origin.into(),
                        status: "pending".into(),
                        model: Some(active.model.clone()),
                        has_images: false,
                    });
                    v.note =
                        omitted.then(|| "Earlier turns are outside this model's context.".into());
                    v.skill = None;
                    if let Some(revision) = active.revision {
                        v.remove_submitted_attachments(&submitted_attachments);
                        if v.revision == revision {
                            v.draft.clear();
                            if page == self.page {
                                self.updating_composer = true;
                                self.composer
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                self.updating_composer = false;
                            }
                        }
                    }
                }
                self.speech.dictated = false;
                self.reload_pages(window, cx);
            }
            chat::Event::Delta(delta) => {
                if let (Some(a), Some(v)) = (active.answer, self.chats.get_mut(&page)) {
                    if !shown && let Some(row) = v.rows.iter_mut().find(|r| r.message.id == a) {
                        row.markdown = None;
                    }
                    if !delta.is_empty() {
                        active.first_text_at.get_or_insert_with(Instant::now);
                    }
                    v.replace_reply(a, &delta, true, cx);
                }
            }
            chat::Event::Reset => {
                if let (Some(a), Some(v)) = (active.answer, self.chats.get_mut(&page)) {
                    v.replace_reply(a, "", false, cx);
                }
            }
            chat::Event::Decision(detail, response) => {
                if let chat::Decision::Search { query, .. } = &detail {
                    self.decision_input
                        .update(cx, |input, cx| input.set_value(query.clone(), window, cx));
                }
                if let chat::Decision::Memory {
                    proposed: Some(text),
                    ..
                } = &detail
                {
                    self.decision_input
                        .update(cx, |input, cx| input.set_value(text.clone(), window, cx));
                }
                active.approval = Some(Pending { detail, response });
                notify = true;
            }
            chat::Event::Activity(text) => {
                active.approval = None;
                active.activities.push(text);
            }
            chat::Event::Finished {
                answer,
                text,
                status,
                error,
                save_error,
                sources,
            } => {
                let activities = std::mem::take(&mut active.activities);
                let origin = active.origin;
                if let Some(v) = self.chats.get_mut(&page) {
                    if v.rows
                        .iter()
                        .find(|r| r.message.id == answer)
                        .is_some_and(|r| r.message.content != text)
                    {
                        v.replace_reply(answer, &text, false, cx);
                    }
                    if let Some(r) = v.rows.iter_mut().find(|r| r.message.id == answer) {
                        r.message.status = status.into();
                    }
                    if !sources.is_empty() {
                        v.sources.insert(answer, sources);
                    }
                    let notice = save_error.as_ref().map(|e| format!("Reply not saved: {e}"));
                    v.note = notice
                        .or(error)
                        .or_else(|| activities.last().cloned())
                        .or(v.note.take());
                    if save_error.is_some() {
                        v.unsaved.insert(answer, status);
                    }
                }
                self.active = None;
                if !shown {
                    self.unread.insert(page);
                }
                notify = true;
                if shown
                    && status == "complete"
                    && origin != "call"
                    && self.settings.as_ref().is_some_and(|s| s.speak_replies)
                {
                    self.autoplay_reply(answer, text, window, cx);
                }
                if status != "complete" && origin == "call" {
                    self.stop_audio();
                }
                if std::mem::take(&mut self.deferred_send) {
                    self.submit(window, cx);
                }
            }
            chat::Event::Rejected(error) => {
                let is_call = active.origin == "call";
                self.active = None;
                if let Some(v) = self.chats.get_mut(&page) {
                    v.note = Some(error);
                }
                if is_call {
                    self.stop_audio();
                }
                if std::mem::take(&mut self.deferred_send) {
                    self.submit(window, cx);
                }
                notify = true;
            }
        }
        if notify {
            cx.notify();
        }
    }

    pub(super) fn stop_turn(&mut self) {
        if let Some(active) = &mut self.active {
            active.cancel.cancel();
            active.approval = None;
        }
    }

    pub(super) fn provider(&self) -> Provider {
        self.settings
            .as_ref()
            .and_then(|s| {
                Provider::ALL
                    .into_iter()
                    .find(|p| p.id() == s.search_provider)
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::QueuedMessage;
    #[test]
    fn only_dispatch_once_to_original_unedited_chat() {
        let q = QueuedMessage {
            page: 3,
            revision: 4,
            origin: "dictated",
        };
        for (page, rev, safe) in [(2, 4, true), (3, 5, true), (3, 4, false), (3, 4, true)] {
            let mut slot = Some(q);
            assert_eq!(
                QueuedMessage::dispatch(&mut slot, page, rev, safe),
                (page == 3 && rev == 4 && safe).then_some(q)
            );
            assert_eq!(QueuedMessage::dispatch(&mut slot, 3, 4, true), None);
        }
    }
}
