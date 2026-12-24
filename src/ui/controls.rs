use super::*;

impl Kohami {
    pub(super) fn toggle_history(&mut self, window: &Window, cx: &mut Context<Self>) {
        let compact = window.viewport_size().width < px(820.);
        self.set_history_open(compact, !self.history_open(compact), cx);
    }

    pub(super) fn history_open(&self, compact: bool) -> bool {
        if compact {
            self.compact_rail
        } else {
            !self.rail_hidden
        }
    }

    pub(super) fn set_history_open(&mut self, compact: bool, open: bool, cx: &mut Context<Self>) {
        let was_open = self.history_open(compact);
        if was_open == open {
            return;
        }
        let now = Instant::now();
        self.rail_motion =
            if cx.reduce_motion() || self.settings.as_ref().is_some_and(|s| s.reduced_motion) {
                None
            } else {
                let from = self
                    .rail_motion
                    .and_then(|motion| motion.progress(compact, was_open, now))
                    .unwrap_or(if was_open { 1. } else { 0. });
                Some(RailMotion {
                    compact,
                    open,
                    from,
                    start: now,
                })
            };
        if compact {
            self.compact_rail = open;
        } else {
            self.rail_hidden = !open;
        }
        cx.notify();
    }

    pub(super) fn switch_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.panel = if self.panel == panel {
            Panel::None
        } else {
            panel
        };
        cx.notify();
    }

    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queued_message = None;
        self.stop_audio();
        self.return_focus = window.focused(cx);
        self.surface = Surface::Search;
        self.panel = Panel::None;
        self.search.update(cx, |input, cx| input.focus(window, cx));
        self.schedule_search(window, cx);
        cx.notify();
    }

    pub(super) fn open_settings(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.queued_message = None;
        self.stop_audio();
        if self.surface != Surface::Settings {
            self.return_focus = window.focused(cx);
        }
        self.surface = Surface::Settings;
        self.panel = Panel::None;
        let focus = self.settings_focus.clone();
        window.defer(cx, move |window, cx| focus.focus(window, cx));
        self.section(section, window, cx);
    }

    pub(super) fn section(
        &mut self,
        section: Section,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_image_task = None;
        self.agent_avatar = None;
        self.section = section;
        if section == Section::Agent {
            self.load_agent_fields(window, cx);
        }
        if section == Section::Models {
            self.check_ollama(window, cx);
        }
        if section == Section::Memory {
            self.load_memories(window, cx);
        }
        if section == Section::Skills {
            self.scan_skills(window, cx);
        }
        cx.notify();
    }

    pub(super) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.take().is_some() {
            self.edit.update(cx, |i, cx| {
                i.set_masked(false, window, cx);
                i.set_value("", window, cx);
            });
            self.restore_focus(window, cx);
        } else if self.speech.active() {
            self.stop_audio();
            self.focus_composer(window, cx);
        } else if self.panel != Panel::None {
            self.panel = Panel::None;
            self.restore_focus(window, cx);
        } else if self.surface != Surface::Chat {
            self.agent_image_task = None;
            self.agent_avatar = None;
            self.surface = Surface::Chat;
            self.restore_focus(window, cx);
        } else if window.viewport_size().width < px(820.) && self.compact_rail {
            self.set_history_open(true, false, cx);
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.return_focus.take() {
            window.defer(cx, move |w, c| focus.focus(w, c));
        } else if let Some(setup) = &self.onboarding {
            let focus = setup.focus.clone();
            window.defer(cx, move |w, c| focus.focus(w, c));
        } else {
            self.focus_composer(window, cx);
        }
    }

    pub(super) fn open_modal(&mut self, modal: Modal, window: &mut Window, cx: &mut Context<Self>) {
        self.return_focus = window.focused(cx);
        self.panel = Panel::None;
        let value = match &modal {
            Modal::Rename(id) => self
                .pages
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.title.clone()),
            Modal::BraveKey => Some(String::new()),
            Modal::Memory(Some((id, _))) => self
                .memories
                .iter()
                .chain(&self.search_memories)
                .find(|m| m.id == *id)
                .map(|m| m.text.clone()),
            Modal::Memory(None) => Some(String::new()),
            _ => None,
        };
        if let Some(value) = value {
            let masked = matches!(modal, Modal::BraveKey);
            self.edit.update(cx, |i, cx| {
                i.set_masked(masked, window, cx);
                i.set_value(value, window, cx);
                i.focus(window, cx);
            });
        } else {
            let focus = self.modal_focus.clone();
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
        self.modal = Some(modal);
        cx.notify();
    }

    pub(super) fn load_agent_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &self.settings else {
            return;
        };
        self.agent_name
            .update(cx, |i, cx| i.set_value(s.name.clone(), window, cx));
        self.instructions
            .update(cx, |i, cx| i.set_value(s.system_prompt.clone(), window, cx));
        self.agent_avatar = s
            .avatar_png
            .as_ref()
            .zip(self.avatar.as_ref())
            .map(|(png, thumb)| Attachment {
                png: png.clone(),
                thumb: thumb.clone(),
            });
    }

    pub(super) fn save_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.agent_name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.show_toast(ToastKind::Error, "Enter an agent name.", cx);
            return;
        }
        let system_prompt = self.instructions.read(cx).value().to_string();
        let avatar = self.agent_avatar.as_ref().map(|a| a.png.clone());
        self.save_settings(
            move |s| {
                s.name = name;
                s.system_prompt = system_prompt;
                s.avatar_png = avatar;
            },
            window,
            cx,
        );
    }

    pub(super) fn change_theme(
        &mut self,
        theme: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_settings(move |s| s.theme = theme.into(), window, cx);
    }
    pub(super) fn change_font(
        &mut self,
        font: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_settings(move |s| s.font = font.into(), window, cx);
    }
    pub(super) fn toggle_reduced(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_settings(|s| s.reduced_motion = !s.reduced_motion, window, cx);
    }
    pub(super) fn toggle_web(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.as_ref().is_some_and(|s| s.web_search_enabled) {
            self.configure_web(false, window, cx);
        } else {
            self.open_modal(Modal::EnableWeb, window, cx);
        }
    }
    pub(super) fn configure_web(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.revoke_web();
        self.save_settings(move |s| s.web_search_enabled = enabled, window, cx);
    }
    pub(super) fn select_provider(
        &mut self,
        provider: Provider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.revoke_web();
        self.save_settings(
            move |s| {
                s.search_provider = provider.id().into();
                s.web_search_enabled = false;
            },
            window,
            cx,
        );
    }
    pub(super) fn revoke_web(&mut self) {
        self.web_epoch.cancel();
        self.web_epoch = CancellationToken::new();
        if let Some(active) = &mut self.active
            && active
                .approval
                .as_ref()
                .is_some_and(|p| matches!(p.detail, chat::Decision::Search { .. }))
        {
            active.approval = None;
        }
    }

    pub(super) fn store_key(&mut self, session: bool, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.edit.read(cx).value().trim().to_owned();
        let key = match BraveKey::new(key) {
            Ok(key) => key,
            Err(e) => {
                self.show_toast(ToastKind::Error, e.to_string(), cx);
                return;
            }
        };
        if session {
            self.revoke_web();
            self.brave_key_session = true;
            self.brave_key = Some(Arc::new(key));
            self.back(window, cx);
            return;
        }
        self.run(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    key.store()?;
                    Ok::<_, anyhow::Error>(key)
                })
                .await?
            },
            |s, r, window, cx| {
                match r {
                    Ok(key) => {
                        s.revoke_web();
                        s.brave_key_session = false;
                        s.brave_key = Some(Arc::new(key));
                        s.back(window, cx);
                    }
                    Err(e) => {
                        s.show_toast(
                            ToastKind::Error,
                            format!("Keyring unavailable: {e}. Use it for this session instead."),
                            cx,
                        );
                    }
                }
                cx.notify();
            },
        );
    }
    pub(super) fn remove_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revoke_web();
        self.brave_key = None;
        if std::mem::take(&mut self.brave_key_session) {
            cx.notify();
            return;
        }
        self.run(
            window,
            cx,
            async move { tokio::task::spawn_blocking(BraveKey::remove).await? },
            |s, r, _, cx| {
                if let Err(e) = r {
                    s.show_toast(ToastKind::Error, e.to_string(), cx);
                }
            },
        );
    }
    pub(super) fn toggle_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revoke_memory();
        self.save_settings(|s| s.memory_enabled = !s.memory_enabled, window, cx);
    }

    pub(super) fn revoke_memory(&mut self) {
        self.memory_epoch.cancel();
        self.memory_epoch = CancellationToken::new();
        if let Some(active) = &mut self.active
            && active
                .approval
                .as_ref()
                .is_some_and(|p| matches!(p.detail, chat::Decision::Memory { .. }))
        {
            active.approval = None;
        }
    }

    pub(super) fn schedule_search(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(db) = self.db.clone() else {
            return;
        };
        let query = self.search.read(cx).value().to_string();
        let runtime = self.runtime.clone();
        self.search_timer = Some(cx.spawn_in(window, async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(130))
                .await;
            let q = query.clone();
            let result = runtime
                .spawn(async move {
                    db.with_memory(move |c, memory| {
                        Ok((store::search(c, &q)?, memory.search(&q, 50)?))
                    })
                    .await
                })
                .await;
            if let Ok(result) = result {
                let _ = cx.update(|_, cx| {
                    weak.update(cx, |s, cx| {
                        if s.search.read(cx).value().as_ref() != query {
                            return;
                        }
                        match result {
                            Ok((hits, memories)) => {
                                s.search_hits = hits;
                                s.search_memories = memories;
                            }
                            Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                        }
                        cx.notify();
                    })
                });
            }
        }));
    }
    pub(super) fn load_memories(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(db) = self.db.clone() else {
            return;
        };
        let query = self.memory_search.read(cx).value().to_string();
        let q = query.clone();
        self.run(
            window,
            cx,
            async move {
                db.with_memory(move |_, memory| memory.search(&q, 100))
                    .await
            },
            move |s, r, _, cx| {
                if s.memory_search.read(cx).value().as_ref() != query {
                    return;
                }
                match r {
                    Ok(list) => s.memories = list,
                    Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn scan_skills(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.run(
            window,
            cx,
            async { tokio::task::spawn_blocking(SkillCatalog::discover).await },
            |s, r, _, cx| {
                match r {
                    Ok(Ok(catalog)) => s.catalog = Arc::new(catalog),
                    Ok(Err(e)) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                    Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn choose_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.queued_message = None;
        let id = self.page;
        self.panel = Panel::None;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a folder".into()),
        });
        let runtime = self.runtime.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let result = async {
                let Some(path) = picked.await??.and_then(|mut p| p.pop()) else {
                    return Ok(None);
                };
                runtime
                    .spawn_blocking(move || FileGrant::open(id, &path).map(Some))
                    .await?
            }
            .await;
            let _ = cx.update(|_, cx| {
                weak.update(cx, |s, cx| {
                    match result {
                        Ok(Some(grant)) => {
                            if id == s.page {
                                s.queued_message = None;
                            }
                            if let Some(view) = s.chats.get_mut(&id)
                                && let Some(old) = view.folder.replace(Arc::new(grant))
                            {
                                old.revoke();
                            }
                        }
                        Ok(None) => {}
                        Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                    }
                    cx.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn choose_image(
        &mut self,
        avatar: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.queued_message = None;
        let id = self.page;
        self.panel = Panel::None;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose a PNG or JPEG".into()),
        });
        let runtime = self.runtime.clone();
        let task = cx.spawn_in(window, async move |weak, cx| {
            let result = async {
                let Some(path) = picked.await??.and_then(|mut paths| paths.pop()) else {
                    return Ok(None);
                };
                runtime
                    .spawn_blocking(move || {
                        let len = std::fs::metadata(&path)?.len();
                        anyhow::ensure!(len <= 64 * 1024 * 1024, "Image file exceeds 64 MB.");
                        normalize_image(&std::fs::read(path)?, avatar).map(Some)
                    })
                    .await?
            }
            .await;
            let _ = cx.update(|_, cx| {
                weak.update(cx, |s, cx| {
                    if avatar {
                        s.agent_image_task = None;
                    }
                    s.image_result(id, avatar, result, cx);
                })
            });
        });
        if avatar {
            self.agent_image_task = Some(task);
        } else {
            task.detach();
        }
        cx.notify();
    }

    pub(super) fn pasted_image(
        &mut self,
        bytes: Vec<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.queued_message = None;
        let id = self.page;
        self.run(
            window,
            cx,
            async move {
                tokio::task::spawn_blocking(move || normalize_image(&bytes, false).map(Some))
                    .await?
            },
            move |s, r, _, cx| s.image_result(id, false, r, cx),
        );
    }

    fn image_result(
        &mut self,
        id: i64,
        avatar: bool,
        r: anyhow::Result<Option<Attachment>>,
        cx: &mut Context<Self>,
    ) {
        match r {
            Ok(Some(image)) if avatar => {
                if (self.surface == Surface::Settings && self.section == Section::Agent)
                    || self
                        .onboarding
                        .as_ref()
                        .is_some_and(|setup| setup.step == SetupStep::Agent)
                {
                    self.agent_avatar = Some(image);
                    if let Some(setup) = &mut self.onboarding {
                        setup.displayed_portrait = None;
                    }
                }
            }
            Ok(Some(image)) => {
                if let Some(view) = self.chats.get_mut(&id) {
                    if view.attachments.len() >= 4
                        || view.attachments.iter().map(|a| a.png.len()).sum::<usize>()
                            + image.png.len()
                            > 64 * 1024 * 1024
                    {
                        view.note =
                            Some("Attach up to four images, with at most 64 MB in total.".into());
                    } else {
                        if id == self.page {
                            self.queued_message = None;
                        }
                        view.attachments.push(image);
                        view.note = None;
                    }
                }
            }
            Ok(None) => {}
            Err(e) => self.show_toast(ToastKind::Error, e.to_string(), cx),
        }
        cx.notify();
    }

    pub(super) fn load_thumbs(
        &self,
        page: i64,
        message: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
        self.run(
            window,
            cx,
            async move {
                let images = db.call(move |c| store::images(c, message)).await?;
                tokio::task::spawn_blocking(move || {
                    images
                        .iter()
                        .map(|img| normalize_image(img, false).map(|a| a.thumb))
                        .collect::<anyhow::Result<Vec<_>>>()
                })
                .await?
            },
            move |s, r, _, cx| {
                match r {
                    Ok(thumbs) => {
                        if let Some(v) = s.chats.get_mut(&page)
                            && let Some(i) = v.rows.iter().position(|r| r.message.id == message)
                        {
                            v.rows[i].thumbs = Some(thumbs);
                            v.list.remeasure_items(i..i + 1);
                        }
                    }
                    Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn pin(
        &mut self,
        page: i64,
        value: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panel = Panel::None;
        let Some(db) = self.db.clone() else {
            return;
        };
        self.run(
            window,
            cx,
            async move { db.call(move |c| store::pin_page(c, page, value)).await },
            |s, r, w, c| {
                if let Err(e) = r {
                    s.show_toast(ToastKind::Error, e.to_string(), c);
                }
                s.reload_pages(w, c);
                c.notify();
            },
        );
        cx.notify();
    }

    pub(super) fn export(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(db) = self.db.clone() else {
            return;
        };
        self.panel = Panel::None;
        let dir = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("."));
        let filename = self
            .pages
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.title.as_str())
            .unwrap_or("Kohami chat")
            .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "-");
        let picked = cx.prompt_for_new_path(&dir, Some(&format!("{filename}.md")));
        let runtime = self.runtime.clone();
        cx.spawn_in(window, async move |weak, cx| {
            let r = async {
                let Some(path) = picked.await?? else {
                    return Ok(false);
                };
                runtime
                    .spawn(async move {
                        db.call(move |c| store::markdown::export(c, id, &path))
                            .await
                    })
                    .await??;
                Ok::<_, anyhow::Error>(true)
            }
            .await;
            let _ = cx.update(|_, cx| {
                weak.update(cx, |s, cx| match r {
                    Ok(true) => s.show_toast(ToastKind::Success, "Chat exported", cx),
                    Err(e) => s.show_toast(ToastKind::Error, e.to_string(), cx),
                    _ => {}
                })
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn confirm_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let input = self.edit.read(cx).value().to_string();
        self.restore_focus(window, cx);
        match modal {
            Modal::Rename(id) => {
                self.change_db(window, cx, move |c| store::rename_page(c, id, &input))
            }
            Modal::Delete(id) => {
                let Some(db) = self.db.clone() else {
                    return;
                };
                if id == self.page && self.speech.dictating() {
                    self.stop_audio();
                }
                if self.active.as_ref().is_some_and(|a| a.page == id) {
                    self.stop_turn();
                    self.active = None;
                }
                if let Some(v) = self.chats.remove(&id)
                    && let Some(f) = v.folder
                {
                    f.revoke();
                }
                self.run(
                    window,
                    cx,
                    async move { db.call(move |c| store::delete_page(c, id)).await },
                    move |s, r, w, c| {
                        match r {
                            Ok(next) => {
                                if s.page == id {
                                    s.show_page(next, None, w, c);
                                }
                                s.reload_pages(w, c);
                            }
                            Err(e) => s.show_toast(ToastKind::Error, e.to_string(), c),
                        }
                        c.notify();
                    },
                );
            }
            Modal::Memory(id) => self.change_memory(window, cx, move |memory| match id {
                Some((id, rev)) => memory.update(id, rev, &input),
                None => memory.save(&input).map(|_| ()),
            }),
            Modal::DeleteMemory(id, rev) => {
                self.change_memory(window, cx, move |memory| memory.forget(id, rev))
            }
            Modal::ClearMemory => self.change_memory(window, cx, store::MemoryFile::clear),
            Modal::EnableWeb => self.configure_web(true, window, cx),
            Modal::Busy => {
                self.deferred_send = true;
                self.stop_turn();
            }
            Modal::Close => self.close(window, cx),
            Modal::InstallVoice(pack) => self.install_voice(pack, window, cx),
            Modal::BraveKey => {}
        }
        cx.notify();
    }

    fn change_db(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut rusqlite::Connection) -> anyhow::Result<()> + Send + 'static,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
        self.run(window, cx, async move { db.call(f).await }, |s, r, w, c| {
            if let Err(e) = r {
                s.show_toast(ToastKind::Error, e.to_string(), c);
            } else {
                s.reload_pages(w, c);
            }
            c.notify();
        });
    }

    fn change_memory(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&store::MemoryFile) -> anyhow::Result<()> + Send + 'static,
    ) {
        let Some(db) = self.db.clone() else {
            return;
        };
        self.run(
            window,
            cx,
            async move { db.write_memory(f).await },
            |s, r, w, c| {
                match r {
                    Ok(()) => s.load_memories(w, c),
                    Err(e) => s.show_toast(ToastKind::Error, format!("{e:#}"), c),
                }
                c.notify();
            },
        );
    }

    pub(super) fn check_ollama(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ollama_install.is_some() || self.ollama_check == OllamaCheck::Checking {
            return;
        }
        if self.ollama.is_err() {
            self.ollama = Ollama::new().map(Arc::new);
        }
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            self.ollama_check = OllamaCheck::Unavailable;
            cx.notify();
            return;
        };
        self.ollama_check = OllamaCheck::Checking;
        self.run(
            window,
            cx,
            async move {
                let status = ollama.local_status().await?;
                let managed = if status == LocalStatus::Installed {
                    tokio::task::spawn_blocking(install::managed).await??
                } else {
                    None
                };
                Ok::<_, anyhow::Error>((status, managed))
            },
            |s, result, w, c| {
                if s.saving_before_close || s.closing {
                    return;
                }
                match result {
                    Ok((LocalStatus::Running, _)) => s.ollama_ready(w, c),
                    Ok((_, Some(path))) => s.setup_ollama(Some(path), w, c),
                    Ok((status, None)) => s.ollama_check = OllamaCheck::Checked(status),
                    Err(_) => s.ollama_check = OllamaCheck::Unavailable,
                }
                c.notify();
            },
        );
        cx.notify();
    }

    fn ollama_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ollama_check = OllamaCheck::Checked(LocalStatus::Running);
        self.refresh_models(window, cx);
        if self.onboarding.is_some()
            || (self.surface == Surface::Settings && self.section == Section::Models)
        {
            self.scan_fits(window, cx);
        }
    }

    pub(super) fn setup_ollama(
        &mut self,
        managed: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            return;
        };
        if self.ollama_install.is_some() || self.saving_before_close {
            return;
        }
        let initial = if managed.is_some() {
            if self
                .ollama_child
                .as_mut()
                .is_some_and(|child| !matches!(child.try_wait(), Ok(Some(_))))
            {
                self.ollama_check = OllamaCheck::StartFailed;
                return;
            }
            InstallStage::Starting
        } else {
            let Some(bundle) = install::bundle() else {
                return;
            };
            InstallStage::Downloading(0, bundle.bytes)
        };
        let token = CancellationToken::new();
        self.ollama_install = Some(token.clone());
        self.ollama_check = OllamaCheck::Installing(initial);
        let (send, mut recv) = tokio::sync::watch::channel(initial);
        let task = self.runtime.spawn(async move {
            let path = match managed {
                Some(path) => path,
                None => install::install(token.clone(), send.clone()).await?,
            };
            send.send_replace(InstallStage::Starting);
            install::start(&ollama, path, &token).await
        });
        cx.spawn_in(window, async move |weak, cx| {
            while recv.changed().await.is_ok() {
                let stage = *recv.borrow_and_update();
                let _ = weak.update(cx, |s, c| {
                    s.ollama_check = OllamaCheck::Installing(stage);
                    c.notify();
                });
            }
            let result = task.await;
            let _ = cx.update(|w, cx| {
                weak.update(cx, |s, c| {
                    let cancelled = s
                        .ollama_install
                        .take()
                        .is_some_and(|token| token.is_cancelled());
                    if cancelled {
                        s.ollama_check = OllamaCheck::Cancelled;
                    } else if let Ok(Ok(child)) = result {
                        s.ollama_child = child;
                        s.ollama_ready(w, c);
                    } else if s.ollama_check == OllamaCheck::Installing(InstallStage::Starting) {
                        s.ollama_check = OllamaCheck::StartFailed;
                    } else {
                        s.ollama_check = OllamaCheck::InstallFailed;
                    }
                    c.notify();
                })
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn decide(&mut self, approve: bool, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut().filter(|a| a.page == self.page) else {
            return;
        };
        let Some(p) = active.approval.take() else {
            return;
        };
        let answer = if !approve {
            chat::Reply::Reject
        } else if matches!(
            p.detail,
            chat::Decision::Search { .. }
                | chat::Decision::Memory {
                    proposed: Some(_),
                    ..
                }
        ) {
            let value = self.decision_input.read(cx).value().trim().to_owned();
            if matches!(p.detail, chat::Decision::Search { .. })
                && let Err(error) = crate::tools::search::validate_query(&value)
            {
                active.approval = Some(p);
                self.show_toast(ToastKind::Error, error.to_string(), cx);
                return;
            }
            chat::Reply::Edit(value)
        } else {
            chat::Reply::Approve
        };
        let _ = p.response.send(answer);
        cx.notify();
    }

    pub(super) fn retry_save(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(db), Some(view)) = (self.db.clone(), self.chats.get(&self.page)) else {
            return;
        };
        let (Some(&status), Some(text)) = (
            view.unsaved.get(&id),
            view.rows
                .iter()
                .find(|r| r.message.id == id)
                .map(|r| r.message.content.clone()),
        ) else {
            return;
        };
        let page = self.page;
        self.run(
            window,
            cx,
            async move {
                db.call(move |c| store::finish(c, id, text, status.into()))
                    .await
            },
            move |s, r, _, cx| {
                if let Some(v) = s.chats.get_mut(&page) {
                    match r {
                        Ok(()) => {
                            v.unsaved.remove(&id);
                            v.note = None;
                        }
                        Err(e) => v.note = Some(e.to_string()),
                    }
                }
                cx.notify();
            },
        );
    }
}
