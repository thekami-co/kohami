mod controls;
mod render;
mod speech;
mod theme;
mod toast;
mod turn;

use crate::{
    chat,
    ollama::{LocalStatus, Model, Ollama},
    store::{self, ChatPage, Db, Memory, Message, Page, SearchHit, Settings},
    tools::{
        files::FileGrant,
        search::{BraveKey, Provider},
        skills::SkillCatalog,
    },
};
use gpui_kit::base::TextViewState;
use gpui_kit::{
    component::input::{InputEvent, InputState, TextareaState},
    *,
};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use theme::Palette;
use toast::ToastKind;

actions!(
    kohami,
    [NewChat, HistorySearch, OpenSettings, ToggleHistory, GoBack]
);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewChat, Some("Kohami")),
        KeyBinding::new("ctrl-f", HistorySearch, Some("Kohami")),
        KeyBinding::new("ctrl-k", HistorySearch, Some("Kohami")),
        KeyBinding::new("ctrl-,", OpenSettings, Some("Kohami")),
        KeyBinding::new("ctrl-b", ToggleHistory, Some("Kohami")),
        KeyBinding::new("escape", GoBack, Some("Kohami")),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Chat,
    Search,
    Settings,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Appearance,
    Agent,
    Models,
    Memory,
    Voice,
    Web,
    Skills,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Pinned,
    Recent,
    Memories,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    None,
    Models,
    Add,
    ChatOptions,
    Page(i64),
    Skills,
}

enum Modal {
    Rename(i64),
    Delete(i64),
    Busy,
    Memory(Option<(i64, i64)>),
    DeleteMemory(i64, i64),
    ClearMemory,
    InstallModel,
    EnableWeb,
    BraveKey,
    Close,
    InstallVoice(crate::voice::Pack),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SetupStep {
    Ollama,
    Agent,
    Voice,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownloadTarget {
    Windows,
    Mac,
    Linux,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OllamaCheck {
    Checking,
    Checked(LocalStatus),
    Unavailable,
}

struct Onboarding {
    step: SetupStep,
    target: DownloadTarget,
    ollama: OllamaCheck,
    focus: FocusHandle,
    transition: usize,
    error: Option<String>,
}

struct Attachment {
    png: Vec<u8>,
    thumb: Arc<gpui_kit::Image>,
}

struct Row {
    message: Message,
    markdown: Option<Entity<TextViewState>>,
    thumbs: Option<Vec<Arc<gpui_kit::Image>>>,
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
struct ChatView {
    draft: String,
    revision: i64,
    attachments: Vec<Attachment>,
    rows: Vec<Row>,
    list: ListState,
    loading_older: bool,
    older: bool,
    gap_after: Option<i64>,
    folder: Option<Arc<FileGrant>>,
    skill: Option<String>,
    note: Option<String>,
    unsaved: HashMap<i64, &'static str>,
    sources: HashMap<i64, Vec<crate::tools::search::SearchHit>>,
    expanded: HashSet<i64>,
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
    fn append(&mut self, row: Message) {
        let end = self.rows.len();
        self.list.splice(end..end, 1);
        self.rows.push(row.into());
    }
    fn replace_reply(&mut self, id: i64, text: &str, append: bool, cx: &mut App) {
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
}

struct Pending {
    detail: chat::Decision,
    response: oneshot::Sender<chat::Reply>,
}
struct Active {
    page: i64,
    id: u64,
    answer: Option<i64>,
    first_text_at: Option<Instant>,
    retry: Option<i64>,
    model: String,
    origin: &'static str,
    submitted: String,
    revision: Option<i64>,
    attachment_count: usize,
    cancel: CancellationToken,
    approval: Option<Pending>,
    activities: Vec<String>,
}

type SettingsEdit = Box<dyn FnOnce(&mut Settings) + Send>;

pub struct Kohami {
    runtime: tokio::runtime::Handle,
    db: Option<Db>,
    db_error: Option<String>,
    ollama: anyhow::Result<Arc<Ollama>>,
    settings: Option<Settings>,
    onboarding: Option<Onboarding>,
    settings_queue: std::collections::VecDeque<SettingsEdit>,
    saving_settings: bool,
    models: Vec<Model>,
    model_error: Option<String>,
    refreshing: bool,
    model_install: Option<CancellationToken>,
    model_progress: Option<String>,
    reasoning: Option<serde_json::Value>,
    pages: Vec<Page>,
    chats: HashMap<i64, ChatView>,
    page: i64,
    navigation: u64,
    loading_page: bool,
    revision: i64,
    window: AnyWindowHandle,
    unread: HashSet<i64>,
    active: Option<Active>,
    next_turn: u64,
    deferred_send: bool,
    surface: Surface,
    section: Section,
    panel: Panel,
    modal: Option<Modal>,
    modal_focus: FocusHandle,
    settings_focus: FocusHandle,
    filter: Filter,
    rail_hidden: bool,
    compact_rail: bool,
    return_focus: Option<FocusHandle>,
    closing: bool,
    saving_before_close: bool,
    composer: Entity<TextareaState>,
    model_query: Entity<InputState>,
    search: Entity<InputState>,
    edit: Entity<InputState>,
    agent_name: Entity<InputState>,
    instructions: Entity<TextareaState>,
    decision_input: Entity<TextareaState>,
    memory_search: Entity<InputState>,
    search_hits: Vec<SearchHit>,
    search_memories: Vec<Memory>,
    memories: Vec<Memory>,
    agent_avatar: Option<Attachment>,
    agent_image_task: Option<Task<()>>,
    avatar: Option<Arc<gpui_kit::Image>>,
    updating_composer: bool,
    draft_timer: Option<Task<()>>,
    search_timer: Option<Task<()>>,
    catalog: Arc<SkillCatalog>,
    skill_query: Entity<InputState>,
    skill_picker_focus: FocusHandle,
    web_epoch: CancellationToken,
    memory_epoch: CancellationToken,
    brave_key: Option<Arc<BraveKey>>,
    brave_key_session: bool,
    speech: speech::Speech,
}

impl Kohami {
    pub fn new(
        runtime: tokio::runtime::Handle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Message Kohami…")
                .submit_on_enter(true)
        });
        let model_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search models"));
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search conversations and memories…")
        });
        let edit = cx.new(|cx| InputState::new(window, cx));
        let memory_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search saved memories"));
        let agent_name = cx.new(|cx| InputState::new(window, cx).placeholder("Agent name"));
        let instructions = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder("Keep replies short and use examples.")
        });
        let decision_input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 5));
        let skill_query =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find a local skill"));
        cx.subscribe_in(
            &composer,
            window,
            |state, _, event, window, cx| match event {
                InputEvent::Change if !state.updating_composer => state.draft_changed(cx),
                InputEvent::PressEnter { shift: false, .. } => state.submit(window, cx),
                _ => {}
            },
        )
        .detach();
        cx.subscribe_in(&search, window, |state, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                state.schedule_search(window, cx);
            }
        })
        .detach();
        cx.subscribe_in(&memory_search, window, |state, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                state.load_memories(window, cx);
            }
        })
        .detach();
        cx.subscribe(&model_query, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&agent_name, |state, _, event, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(setup) = state.onboarding.as_mut()
                && setup.step == SetupStep::Agent
            {
                if !state.agent_name.read(cx).value().trim().is_empty() {
                    setup.error = None;
                }
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&skill_query, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.observe_window_appearance(window, |state, window, cx| state.apply_theme(window, cx))
            .detach();
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak.update(cx, |state, cx| state.request_close(window, cx))
                .unwrap_or(true)
        });
        let mut state = Self {
            runtime,
            db: None,
            db_error: None,
            ollama: Ollama::new().map(Arc::new),
            settings: None,
            onboarding: None,
            settings_queue: Default::default(),
            saving_settings: false,
            models: Vec::new(),
            model_error: None,
            refreshing: false,
            model_install: None,
            model_progress: None,
            reasoning: None,
            pages: Vec::new(),
            chats: HashMap::new(),
            page: 0,
            navigation: 0,
            loading_page: false,
            revision: 0,
            window: window.window_handle(),
            unread: HashSet::new(),
            active: None,
            next_turn: 0,
            deferred_send: false,
            surface: Surface::Chat,
            section: Section::Appearance,
            panel: Panel::None,
            modal: None,
            modal_focus: cx.focus_handle(),
            settings_focus: cx.focus_handle(),
            filter: Filter::All,
            rail_hidden: false,
            compact_rail: false,
            return_focus: None,
            closing: false,
            saving_before_close: false,
            composer,
            model_query,
            search,
            edit,
            agent_name,
            instructions,
            decision_input,
            memory_search,
            search_hits: Vec::new(),
            search_memories: Vec::new(),
            memories: Vec::new(),
            agent_avatar: None,
            agent_image_task: None,
            avatar: None,
            updating_composer: false,
            draft_timer: None,
            search_timer: None,
            catalog: Arc::new(SkillCatalog::default()),
            skill_query,
            skill_picker_focus: cx.focus_handle(),
            web_epoch: CancellationToken::new(),
            memory_epoch: CancellationToken::new(),
            brave_key: None,
            brave_key_session: false,
            speech: speech::Speech::new(),
        };
        state.apply_theme(window, cx);
        state.open_store(window, cx);
        state.scan_skills(window, cx);
        state.run(
            window,
            cx,
            async { tokio::task::spawn_blocking(BraveKey::load).await? },
            |state, result: anyhow::Result<Option<BraveKey>>, _, cx| {
                if state.brave_key.is_none() {
                    state.brave_key = result.ok().flatten().map(Arc::new);
                    cx.notify();
                }
            },
        );
        state.focus_composer(window, cx);
        state
    }

    fn run<R: Send + 'static>(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        future: impl Future<Output = R> + Send + 'static,
        apply: impl FnOnce(&mut Self, R, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let task = self.runtime.spawn(future);
        cx.spawn_in(window, async move |weak, cx| {
            if let Ok(value) = task.await {
                let _ = cx.update(|window, cx| {
                    weak.update(cx, |state, cx| apply(state, value, window, cx))
                });
            }
        })
        .detach();
    }

    fn apply_theme(&self, window: &mut Window, cx: &mut App) {
        let choice = self.settings.as_ref();
        Palette::resolve(
            choice.map_or("mocha", |s| s.theme.as_str()),
            window.appearance(),
        )
        .apply(
            choice.map_or("system", |s| s.font.as_str()),
            choice.is_some_and(|s| s.reduced_motion),
            window,
            cx,
        );
    }

    fn open_store(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.db_error = None;
        self.run(
            window,
            cx,
            async {
                let db = Db::open().await?;
                let data = db
                    .call(|c| {
                        let snapshot = store::snapshot(c)?;
                        let data = store::page(c, snapshot.settings.last_page_id)?;
                        Ok((snapshot, data))
                    })
                    .await?;
                Ok::<_, anyhow::Error>((db, data))
            },
            |state, result, window, cx| {
                match result {
                    Ok((db, (snapshot, data))) => {
                        let needs_onboarding = db.needs_onboarding();
                        state.db = Some(db);
                        state.pages = snapshot.pages;
                        state.page = snapshot.settings.last_page_id;
                        state.install_view(state.page, data);
                        state.avatar = snapshot
                            .settings
                            .avatar_png
                            .as_ref()
                            .map(|png| image_asset(png.clone()));
                        state.set_composer_name(&snapshot.settings.name, window, cx);
                        state.settings = Some(snapshot.settings);
                        state.apply_theme(window, cx);
                        state.restore_draft(window, cx);
                        if needs_onboarding {
                            state.begin_onboarding(window, cx);
                        } else {
                            state.refresh_models(window, cx);
                        }
                    }
                    Err(e) => state.db_error = Some(format!("{e:#}")),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn install_view(&mut self, page: i64, data: ChatPage) {
        self.revision = self.revision.max(data.draft_revision);
        self.chats
            .entry(page)
            .or_insert_with(|| ChatView::new(data));
    }

    fn restore_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.composer.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx))
        });
    }

    fn draft_changed(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.chats.get_mut(&self.page) else {
            return;
        };
        let text = self.composer.read(cx).value();
        if text.as_ref() == view.draft {
            return;
        }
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

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.closing {
            return true;
        }
        if self.saving_before_close {
            return false;
        }
        if self.speech.dictating() {
            self.stop_audio();
        }
        if self.chats.values().any(|c| !c.attachments.is_empty()) {
            self.open_modal(Modal::Close, window, cx);
            return false;
        }
        self.close(window, cx);
        false
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_settings {
            self.show_toast(
                ToastKind::Info,
                "Settings are still saving. Try closing again shortly.",
                cx,
            );
            return;
        }
        self.stop_turn();
        self.stop_audio();
        self.speech.cancel_dictation_install();
        self.speech.cancel_voice_install();
        self.web_epoch.cancel();
        self.memory_epoch.cancel();
        if let Some(token) = &self.model_install {
            token.cancel();
        }
        if let Some(db) = self.db.clone() {
            self.saving_before_close = true;
            let drafts: Vec<_> = self
                .chats
                .iter()
                .map(|(&id, c)| (id, c.draft.clone(), c.revision))
                .collect();
            self.run(
                window,
                cx,
                async move {
                    db.call(move |c| {
                        for (id, text, revision) in drafts {
                            store::save_draft(c, id, text, revision)?;
                        }
                        Ok(())
                    })
                    .await
                },
                |state, result, window, cx| match result {
                    Ok(()) => {
                        state.closing = true;
                        window.remove_window();
                        cx.quit();
                    }
                    Err(e) => {
                        state.saving_before_close = false;
                        state.show_toast(
                            ToastKind::Error,
                            format!("Couldn't save drafts: {e}"),
                            cx,
                        );
                    }
                },
            );
        } else {
            self.closing = true;
            window.remove_window();
            cx.quit();
        }
    }

    fn show_page(
        &mut self,
        id: i64,
        reveal: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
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
                            if let Some(target) = target
                                && !reveal.is_some_and(|mid| {
                                    view.rows.iter().any(|r| r.message.id == mid)
                                })
                            {
                                view.gap_after = target.last().map(|m| m.id).filter(|end| {
                                    view.rows.first().is_some_and(|row| row.message.id > *end)
                                });
                                let mut rows: Vec<_> = target.into_iter().map(Row::from).collect();
                                rows.append(&mut view.rows);
                                rows.sort_unstable_by_key(|r| r.message.id);
                                rows.dedup_by_key(|r| r.message.id);
                                view.rows = rows;
                                view.list.reset(view.rows.len());
                                view.older = true;
                            }
                            if let Some(index) = reveal
                                .and_then(|mid| view.rows.iter().position(|r| r.message.id == mid))
                            {
                                view.list.pause_following_tail();
                                view.list.scroll_to_reveal_item(index);
                            }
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

    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn reload_pages(&self, window: &Window, cx: &mut Context<Self>) {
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

    fn refresh_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            return;
        };
        self.refreshing = true;
        self.model_error = None;
        self.run(
            window,
            cx,
            async move { ollama.models().await },
            |state, r, window, cx| {
                state.refreshing = false;
                match r {
                    Ok((models, error)) => {
                        let previous = state.settings.as_ref().and_then(|s| s.model.clone());
                        let next = previous
                            .clone()
                            .filter(|name| models.iter().any(|m| &m.name == name))
                            .or_else(|| models.first().map(|m| m.name.clone()));
                        state.models = models;
                        state.model_error = error;
                        if state.onboarding.is_none() {
                            if previous != next && next.is_some() {
                                if !state.speech.call_active() {
                                    state.save_settings(move |s| s.model = next, window, cx);
                                }
                            } else {
                                state.load_reasoning(window, cx);
                            }
                        }
                    }
                    Err(e) => {
                        state.models.clear();
                        state.model_error = Some(e.to_string());
                    }
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn current_model(&self) -> Option<&Model> {
        let name = self.settings.as_ref()?.model.as_deref()?;
        self.models.iter().find(|m| m.name == name)
    }

    fn select_model(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.speech.call_active() {
            return;
        }
        self.panel = Panel::None;
        self.save_settings(move |s| s.model = name, window, cx);
    }

    fn load_reasoning(&self, window: &Window, cx: &mut Context<Self>) {
        let (Some(db), Some(model)) = (self.db.clone(), self.current_model().cloned()) else {
            return;
        };
        let name = model.name.clone();
        self.run(
            window,
            cx,
            async move {
                db.call(move |c| {
                    let value = store::reasoning(c, &model.name)?
                        .and_then(|s| serde_json::from_str(&s).ok());
                    if value.as_ref().is_some_and(|v| !model.reasoning.contains(v)) {
                        store::set_reasoning(c, &model.name, None)?;
                        return Ok(None);
                    }
                    Ok(value)
                })
                .await
            },
            move |state, r, _, cx| {
                if state.current_model().is_some_and(|m| m.name == name) {
                    state.reasoning = r.ok().flatten();
                    cx.notify();
                }
            },
        );
    }

    fn save_settings(
        &mut self,
        edit: impl FnOnce(&mut Settings) + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.db.is_none() || self.saving_before_close {
            return;
        }
        self.settings_queue.push_back(Box::new(edit));
        self.save_next_settings(window, cx);
    }

    fn save_next_settings(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.saving_settings {
            return;
        }
        let (Some(db), Some(edit)) = (self.db.clone(), self.settings_queue.pop_front()) else {
            return;
        };
        self.saving_settings = true;
        self.run(
            window,
            cx,
            async move { db.call(move |c| store::update_settings(c, edit)).await },
            |state, result, window, cx| {
                state.saving_settings = false;
                match result {
                    Ok(settings) => state.apply_saved_settings(settings, window, cx),
                    Err(e) => state.show_toast(
                        ToastKind::Error,
                        format!("Couldn't save settings: {e}"),
                        cx,
                    ),
                }
                state.save_next_settings(window, cx);
                cx.notify();
            },
        );
    }

    fn apply_saved_settings(
        &mut self,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = self.settings.as_ref() else {
            return;
        };
        let theme_changed = previous.theme != settings.theme
            || previous.font != settings.font
            || previous.reduced_motion != settings.reduced_motion;
        let model_changed = previous.model != settings.model;
        let voice_changed = previous.rvc_enabled != settings.rvc_enabled
            || (settings.rvc_enabled
                && (previous.rvc_model != settings.rvc_model
                    || previous.rvc_index != settings.rvc_index
                    || previous.rvc_tuning != settings.rvc_tuning));
        let name_changed = previous.name != settings.name;
        let avatar_changed = previous.avatar_png != settings.avatar_png;
        let agent_changed =
            name_changed || avatar_changed || previous.system_prompt != settings.system_prompt;
        let web_changed = previous.web_search_enabled != settings.web_search_enabled
            || previous.search_provider != settings.search_provider;
        let memory_changed = previous.memory_enabled != settings.memory_enabled;
        if avatar_changed {
            self.avatar = settings.avatar_png.clone().map(image_asset);
        }
        if name_changed {
            self.set_composer_name(&settings.name, window, cx);
        }
        self.settings = Some(settings);
        if agent_changed && self.onboarding.is_none() {
            self.show_toast(ToastKind::Success, "Agent saved", cx);
        }
        if web_changed {
            self.revoke_web();
        }
        if memory_changed {
            self.revoke_memory();
        }
        if theme_changed {
            self.apply_theme(window, cx);
        }
        if model_changed {
            self.reasoning = None;
            self.load_reasoning(window, cx);
        }
        if voice_changed {
            self.stop_audio();
        }
    }

    fn set_composer_name(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |i, cx| {
            i.set_placeholder(format!("Message {name}…"), window, cx);
        });
    }
}

fn image_asset(bytes: Vec<u8>) -> Arc<gpui_kit::Image> {
    Arc::new(gpui_kit::Image::from_bytes(
        gpui_kit::ImageFormat::Png,
        bytes,
    ))
}

fn normalize_image(bytes: &[u8], avatar: bool) -> anyhow::Result<Attachment> {
    use image::{GenericImageView, ImageFormat, ImageReader, Limits};
    use std::io::Cursor;
    let mut options = Limits::default();
    options.max_image_width = Some(32768);
    options.max_image_height = Some(32768);
    options.max_alloc = Some(128 * 1024 * 1024);
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    anyhow::ensure!(
        matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)),
        "Choose a PNG or JPEG image."
    );
    let (w, h) = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_dimensions()?;
    anyhow::ensure!(
        u64::from(w) * u64::from(h) <= 32_000_000,
        "Image exceeds 32 megapixels."
    );
    reader.limits(options);
    let mut img = reader.decode()?;
    if avatar {
        let (w, h) = img.dimensions();
        let side = w.min(h);
        img = img
            .crop_imm((w - side) / 2, (h - side) / 2, side, side)
            .thumbnail(256, 256);
    }
    let mut png = Cursor::new(Vec::new());
    img.write_to(&mut png, ImageFormat::Png)?;
    let mut thumb = Cursor::new(Vec::new());
    img.thumbnail(240, 160)
        .write_to(&mut thumb, ImageFormat::Png)?;
    Ok(Attachment {
        png: png.into_inner(),
        thumb: image_asset(thumb.into_inner()),
    })
}
