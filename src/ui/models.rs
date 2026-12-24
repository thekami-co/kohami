use super::*;
use crate::ollama::{PullOutcome, PullProgress};
use std::collections::VecDeque;

pub(super) enum FitScan {
    Idle,
    Checking,
    Ready(Vec<Candidate>),
    Failed,
}

#[derive(Default)]
pub(super) struct ModelSelection {
    pub(super) intended: Option<String>,
    pub(super) pending: usize,
}
impl ModelSelection {
    fn begin(&mut self, tag: &str) {
        self.intended = Some(tag.into());
        self.pending += 1;
    }
    pub(super) fn finished(&mut self, saved: bool) {
        self.pending -= 1;
        if self.pending == 0 && saved {
            self.intended = None;
        }
    }
}

pub(super) struct ActivePull {
    pub(super) candidate: Candidate,
    pub(super) cancel: CancellationToken,
    pub(super) progress: PullProgress,
}
#[derive(Default)]
pub(super) struct ModelDownloads {
    pub(super) waiting: VecDeque<Candidate>,
    pub(super) active: Option<ActivePull>,
    pub(super) failed: Vec<(Candidate, String)>,
}
fn installed(models: &[Model], tag: &str) -> bool {
    models.iter().any(|m| m.name == tag)
}
fn insert(models: &mut Vec<Model>, model: Model) {
    match models.binary_search_by(|m| m.name.cmp(&model.name)) {
        Ok(i) => models[i] = model,
        Err(i) => models.insert(i, model),
    }
}
impl ModelDownloads {
    pub(super) fn busy(&self, tag: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| a.candidate.tag() == tag)
            || self.waiting.iter().any(|c| c.tag() == tag)
    }
    pub(super) fn enqueue(&mut self, c: Candidate, models: &[Model]) {
        self.failed.retain(|(f, _)| f.tag() != c.tag());
        if !installed(models, c.tag()) && !self.busy(c.tag()) {
            self.waiting.push_back(c);
        }
    }
    fn next(&mut self, models: &[Model]) -> Option<&ActivePull> {
        if self.active.is_some() {
            return None;
        }
        while let Some(candidate) = self.waiting.pop_front() {
            if !installed(models, candidate.tag()) {
                self.active = Some(ActivePull {
                    candidate,
                    cancel: CancellationToken::new(),
                    progress: PullProgress {
                        status: "Starting download…".into(),
                        bytes: None,
                    },
                });
                break;
            }
        }
        self.active.as_ref()
    }
}

impl Kohami {
    pub(super) fn scan_fits(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !matches!(self.fit_scan, FitScan::Idle) {
            return;
        }
        self.fit_scan = FitScan::Checking;
        self.run(
            window,
            cx,
            async { tokio::task::spawn_blocking(crate::recommendations::detect).await },
            |s, result, _, cx| {
                s.fit_scan = match result {
                    Ok(Ok(list)) => FitScan::Ready(list),
                    _ => FitScan::Failed,
                };
                s.prune_selected(cx);
                cx.notify();
            },
        );
    }
    fn prune_selected(&mut self, cx: &mut Context<Self>) {
        let old = self.selected_downloads.len();
        self.selected_downloads.retain(|c| {
            !installed(&self.models, c.tag())
                && match &self.fit_scan {
                    FitScan::Ready(list) => list.contains(c),
                    FitScan::Failed => false,
                    _ => true,
                }
        });
        if old != self.selected_downloads.len() {
            self.show_toast(
                ToastKind::Info,
                "Some models are already installed or no longer available. Selection updated.",
                cx,
            );
        }
    }
    pub(super) fn can_download(&self) -> bool {
        self.ollama_check == OllamaCheck::Checked(LocalStatus::Running)
            && !self.refreshing
            && self.model_error.is_none()
            && matches!(self.fit_scan, FitScan::Ready(_))
            && !self.selected_downloads.is_empty()
    }
    pub(super) fn download_label(&self) -> String {
        format!(
            "Download selected ({}) · About {}",
            self.selected_downloads.len(),
            download_size(
                self.selected_downloads
                    .iter()
                    .map(Candidate::estimated_bytes)
                    .sum()
            )
        )
    }
    pub(super) fn download_selected(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.can_download() {
            return;
        }
        for c in self.selected_downloads.drain(..) {
            self.downloads.enqueue(c, &self.models);
        }
        self.start_next_pull(w, cx);
    }
    pub(super) fn start_next_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            return;
        };
        let Some(active) = self.downloads.next(&self.models) else {
            self.try_send_queued(window, cx);
            return;
        };
        let candidate = active.candidate.clone();
        let cancel = active.cancel.clone();
        let (tx, mut rx) = tokio::sync::watch::channel(active.progress.clone());
        let task=self.runtime.spawn(async move {
            match ollama.pull(&candidate,&cancel,|p| {tx.send_replace(p);}).await {
                Ok(PullOutcome::Cancelled)=>Ok(None),
                Err(_)=>Err(false),
                Ok(PullOutcome::Installed)=>{
                    tx.send_replace(PullProgress{status:"Verifying…".into(),bytes:None});
                    tokio::select!{ _=cancel.cancelled()=>Ok(None), result=ollama.validate(candidate.tag())=>result.map(Some).map_err(|_|true) }
                }
            }
        });
        cx.spawn_in(window,async move |weak,cx|{
            // Only this receiver can retire the active job, after draining its updates.
            while rx.changed().await.is_ok(){
                let progress=rx.borrow_and_update().clone();
                let _=weak.update(cx,|s,c|{if let Some(active)=&mut s.downloads.active {active.progress=progress;c.notify();}});
            }
            let result=task.await.unwrap_or(Err(false));
            let _=cx.update(|w,cx|weak.update(cx,|s,c|{
                let Some(active)=s.downloads.active.take() else{return;};
                if !active.cancel.is_cancelled(){match result {
                    Ok(Some(model))=>{
                        s.stale_inventory=s.refreshing;
                        let tag=model.name.clone();insert(&mut s.models,model);
                        if s.current_model().is_none() && s.model_selection.intended.is_none(){s.select_model(tag,w,c);}
                    }
                    Ok(None)=>{},
                    Err(verify)=>{let tag=active.candidate.tag();let error=if verify{format!("Couldn’t verify {tag} for local chat.")}else{format!("Couldn’t download {tag}. Check Ollama, your connection and free space.")};s.downloads.failed.push((active.candidate,error));}
                }}
                s.start_next_pull(w,c);c.notify();
            }));
        }).detach();
        cx.notify();
    }
    pub(super) fn refresh_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        let Ok(ollama) = self.ollama.as_ref().cloned() else {
            return;
        };
        self.refreshing = true;
        let pulling = self
            .downloads
            .active
            .as_ref()
            .map(|a| a.candidate.tag().to_owned());
        self.run(
            window,
            cx,
            async move { ollama.models().await },
            move |s, result, w, c| {
                s.refreshing = false;
                if std::mem::take(&mut s.stale_inventory) {
                    s.refresh_models(w, c);
                    return;
                }
                match result {
                    Ok((mut models, error)) => {
                        models.retain(|m| {
                            Some(m.name.as_str()) != pulling.as_deref()
                                && !s
                                    .downloads
                                    .active
                                    .as_ref()
                                    .is_some_and(|a| a.candidate.tag() == m.name)
                        });
                        if error.is_some() {
                            for model in models {
                                insert(&mut s.models, model);
                            }
                        } else {
                            s.models = models;
                        }
                        s.model_error = error;
                        s.downloads
                            .failed
                            .retain(|(f, _)| !installed(&s.models, f.tag()));
                        s.prune_selected(c);
                        if s.current_model().is_none()
                            && s.model_selection.intended.is_none()
                            && s.model_error.is_none()
                            && let Some(first) = s.models.first()
                        {
                            s.select_model(first.name.clone(), w, c);
                        } else if s.onboarding.is_none() {
                            s.clear_unsupported_reasoning();
                        }
                        s.try_send_queued(w, c);
                    }
                    Err(e) => s.model_error = Some(e.to_string()),
                }
                c.notify();
            },
        );
        cx.notify();
    }
    pub(super) fn current_model(&self) -> Option<&Model> {
        let tag = self
            .onboarding
            .as_ref()
            .and_then(|o| o.chosen_model.as_deref())
            .or_else(|| self.settings.as_ref()?.model.as_deref())?;
        self.models.iter().find(|m| m.name == tag)
    }
    pub(super) fn select_model(&mut self, name: String, w: &mut Window, cx: &mut Context<Self>) {
        if self.speech.call_active() || self.saving_before_close || !installed(&self.models, &name)
        {
            return;
        }
        self.panel = Panel::None;
        if let Some(setup) = &mut self.onboarding {
            setup.chosen_model = Some(name);
        } else {
            self.model_selection.begin(&name);
            self.settings_queue.push_back(SettingsEdit::Model(name));
            self.save_next_settings(w, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{Candidate, Model, ModelDownloads, ModelSelection, Purpose};
    #[test]
    fn fifo_skips_installed_and_duplicate_jobs_and_retries_at_tail() {
        let a = Candidate::fixture("a:1", Purpose::Coding);
        let b = Candidate::fixture("b:2", Purpose::Chat);
        let mut q = ModelDownloads::default();
        for c in [&a, &b, &a] {
            q.enqueue(c.clone(), &[]);
        }
        assert_eq!(q.next(&[]).unwrap().candidate, a);
        assert!(q.next(&[]).is_none());
        q.active.take().unwrap().cancel.cancel();
        q.failed.push((a.clone(), "offline".into()));
        q.enqueue(a.clone(), &[]);
        q.enqueue(b.clone(), &[]);
        assert!(q.failed.is_empty());
        assert_eq!(q.next(&[]).unwrap().candidate, b);
        q.active.take();
        assert_eq!(q.next(&[]).unwrap().candidate, a);
        q.active.take();
        assert!(q.next(&[]).is_none());
        let models = [Model::fixture(b.tag())];
        q.enqueue(b.clone(), &models);
        assert!(q.waiting.is_empty());
        q.enqueue(b, &[]);
        assert!(q.next(&models).is_none());
    }
    #[test]
    fn later_selection_survives_earlier_result_and_save_failure() {
        let mut s = ModelSelection::default();
        s.begin("a");
        s.begin("b");
        s.finished(true);
        assert_eq!(s.intended.as_deref(), Some("b"));
        s.finished(false);
        assert_eq!(s.intended.as_deref(), Some("b"));
        s.begin("b");
        s.finished(true);
        assert!(s.intended.is_none());
    }
}
