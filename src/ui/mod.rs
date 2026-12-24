mod controls;
mod conversation;
mod models;
mod render;
mod speech;
mod syntax;
mod theme;
mod toast;
mod turn;
mod updates;

use crate::{
    chat,
    ollama::{
        LocalStatus, Model, Ollama,
        install::{self, InstallStage},
    },
    recommendations::{Candidate, Purpose},
    store::{self, Db, Memory, Page, SearchHit, Settings},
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

use conversation::ChatView;
use models::{FitScan, ModelDownloads, ModelSelection};
use theme::Palette;
use toast::ToastKind;
use turn::QueuedMessage;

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
    Updates,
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
    Idle,
    Checking,
    Checked(LocalStatus),
    Unavailable,
    Installing(InstallStage),
    InstallFailed,
    StartFailed,
    Cancelled,
}

struct Onboarding {
    step: SetupStep,
    skip_agent: bool,
    initial_portrait: Option<usize>,
    displayed_portrait: Option<usize>,
    chosen_model: Option<String>,
    voice_offer: Result<(u64, u64), &'static str>,
    voice_error: Option<&'static str>,
    focus: FocusHandle,
    transition: usize,
    portrait_motion_at: Option<Instant>,
    error: Option<String>,
}

struct Attachment {
    png: Vec<u8>,
    thumb: Arc<gpui_kit::Image>,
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
    submitted_attachments: Vec<Arc<gpui_kit::Image>>,
    cancel: CancellationToken,
    approval: Option<Pending>,
    activities: Vec<String>,
}

enum SettingsEdit {
    Change(Box<dyn FnOnce(&mut Settings) + Send>),
    Model(String),
}

const DEFAULT_RAIL_WIDTH: Pixels = px(248.);

#[derive(Clone, Copy)]
struct RailMotion {
    compact: bool,
    open: bool,
    from: f32,
    start: Instant,
}

impl RailMotion {
    const DURATION: Duration = Duration::from_millis(220);

    fn progress(self, compact: bool, open: bool, now: Instant) -> Option<f32> {
        let elapsed = now.saturating_duration_since(self.start);
        if self.compact != compact || self.open != open || elapsed >= Self::DURATION {
            return None;
        }
        let t = elapsed.as_secs_f32() / Self::DURATION.as_secs_f32();
        let eased = ease_in_out(t);
        let end = if open { 1. } else { 0. };
        Some(self.from + (end - self.from) * eased)
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

pub struct Kohami {
    runtime: tokio::runtime::Handle,
    db: Option<Db>,
    db_error: Option<String>,
    ollama: anyhow::Result<Arc<Ollama>>,
    ollama_check: OllamaCheck,
    ollama_install: Option<CancellationToken>,
    ollama_child: Option<tokio::process::Child>,
    settings: Option<Settings>,
    onboarding: Option<Onboarding>,
    settings_queue: std::collections::VecDeque<SettingsEdit>,
    saving_settings: bool,
    models: Vec<Model>,
    model_error: Option<String>,
    refreshing: bool,
    stale_inventory: bool,
    model_selection: ModelSelection,
    purpose: Purpose,
    fit_scan: FitScan,
    selected_downloads: Vec<Candidate>,
    downloads: ModelDownloads,
    queued_message: Option<QueuedMessage>,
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
    rail_motion: Option<RailMotion>,
    rail_width: Pixels,
    rail_grab_offset: Pixels,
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
    updates: updates::Updates,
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
            ollama_check: OllamaCheck::Idle,
            ollama_install: None,
            ollama_child: None,
            settings: None,
            onboarding: None,
            settings_queue: Default::default(),
            saving_settings: false,
            models: Vec::new(),
            model_error: None,
            refreshing: false,
            stale_inventory: false,
            model_selection: ModelSelection::default(),
            purpose: Purpose::Chat,
            fit_scan: FitScan::Idle,
            selected_downloads: Vec::new(),
            downloads: ModelDownloads::default(),
            queued_message: None,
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
            rail_motion: None,
            rail_width: DEFAULT_RAIL_WIDTH,
            rail_grab_offset: px(0.),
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
            updates: updates::Updates::default(),
        };
        state.watch_voice_compute(window, cx);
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

    fn palette(&self, window: &Window) -> Palette {
        Palette::resolve(
            self.settings
                .as_ref()
                .map_or("system", |s| s.theme.as_str()),
            window.appearance(),
        )
    }

    fn apply_theme(&self, window: &mut Window, cx: &mut App) {
        let choice = self.settings.as_ref();
        self.palette(window).apply(
            choice.map_or("geist", |s| s.font.as_str()),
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
                let managed = tokio::task::spawn_blocking(install::managed)
                    .await?
                    .is_ok_and(|path| path.is_some());
                Ok::<_, anyhow::Error>((db, data, managed))
            },
            |state, result, window, cx| {
                match result {
                    Ok((db, (snapshot, data), managed)) => {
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
                            if managed {
                                state.check_ollama(window, cx);
                            } else {
                                state.refresh_models(window, cx);
                            }
                            state.configure_updates(window, cx);
                        }
                    }
                    Err(e) => state.db_error = Some(format!("{e:#}")),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.queued_message = None;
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
        self.updates.cancel();
        if let Some(cancel) = &self.ollama_install {
            cancel.cancel();
        }
        self.web_epoch.cancel();
        self.memory_epoch.cancel();
        self.downloads.waiting.clear();
        if let Some(active) = &self.downloads.active {
            active.cancel.cancel();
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
                        state.ollama_child = None;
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

    fn clear_unsupported_reasoning(&self) {
        let (Some(db), Some(model)) = (self.db.clone(), self.current_model()) else {
            return;
        };
        let name = model.name.clone();
        let allowed = model.reasoning.clone();
        self.runtime.spawn(async move {
            let _ = db
                .call(move |c| {
                    let value =
                        store::reasoning(c, &name)?.and_then(|s| serde_json::from_str(&s).ok());
                    if value.as_ref().is_some_and(|v| !allowed.contains(v)) {
                        store::set_reasoning(c, &name, None)?;
                    }
                    Ok(())
                })
                .await;
        });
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
        self.settings_queue
            .push_back(SettingsEdit::Change(Box::new(edit)));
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
        let choosing = matches!(edit, SettingsEdit::Model(_));
        self.run(
            window,
            cx,
            async move {
                db.call(move |c| {
                    store::update_settings(c, |s| match edit {
                        SettingsEdit::Change(change) => change(s),
                        SettingsEdit::Model(tag) => s.model = Some(tag),
                    })
                })
                .await
            },
            move |state, result, window, cx| {
                state.saving_settings = false;
                if choosing {
                    state.model_selection.finished(result.is_ok());
                }
                match result {
                    Ok(settings) => state.apply_saved_settings(settings, window, cx),
                    Err(e) => {
                        if choosing {
                            state.disarm_message(cx);
                        }
                        state.show_toast(
                            ToastKind::Error,
                            format!("Couldn't save settings: {e}"),
                            cx,
                        );
                    }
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
            || previous.search_always_allow != settings.search_always_allow
            || previous.search_provider != settings.search_provider;
        let memory_changed = previous.memory_enabled != settings.memory_enabled;
        let updates_changed = previous.auto_updates != settings.auto_updates;
        if avatar_changed {
            self.avatar = settings.avatar_png.clone().map(image_asset);
        }
        if name_changed {
            self.set_composer_name(&settings.name, window, cx);
        }
        self.settings = Some(settings);
        if updates_changed {
            self.configure_updates(window, cx);
        }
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
            self.clear_unsupported_reasoning();
        }
        if voice_changed {
            self.stop_audio();
        }
        self.try_send_queued(window, cx);
    }

    fn set_composer_name(&self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |i, cx| {
            i.set_placeholder(format!("Message {name}…"), window, cx);
        });
    }
}

fn download_size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.1} KB", bytes as f64 / 1_000.),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1_000_000.),
        _ => format!("{:.2} GB", bytes as f64 / 1_000_000_000.),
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
