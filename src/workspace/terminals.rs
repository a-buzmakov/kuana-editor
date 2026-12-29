//! Terminal tabs in panes: opening, showing, hiding, and what their shells report.

use super::*;

impl Workspace {
    // ---- Terminal -------------------------------------------------------------------

    /// Whether the active item is a terminal (the activity bar's lit state).
    pub(super) fn shows_terminal(&self, cx: &App) -> bool {
        matches!(self.active_item(cx), Some(PaneItem::Terminal(_)))
    }

    /// ⌥F12: shows and focuses a terminal, or switches a shown terminal
    /// away to another tab in its pane.
    pub(super) fn toggle_terminal(&mut self, _: &ToggleTerminal, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_terminal(cx) {
            self.hide_terminal(window, cx);
        } else {
            self.show_terminal(window, cx);
        }
    }

    /// Shows the terminal (the active one, else one in this pane, else any,
    /// else a new one) or switches the current terminal tab away.
    pub(super) fn set_terminal_shown(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        if show {
            self.show_terminal(window, cx);
        } else {
            self.hide_terminal(window, cx);
        }
    }

    /// Focuses the active terminal, else a terminal tab in the active pane,
    /// else a terminal tab in any pane, else starts a new one.
    fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.active_terminal(cx) {
            window.focus(&terminal.focus_handle(cx), cx);
            cx.notify();
            return;
        }
        let in_active = self.active_pane.read(cx).tabs().iter().find_map(|item| item.terminal().cloned());
        if let Some(terminal) = in_active.or_else(|| self.all_terminals(cx).into_iter().next()) {
            self.activate_terminal(&terminal, window, cx);
            cx.notify();
            return;
        }
        self.new_terminal(&NewTerminal, window, cx);
    }

    /// Switches the current terminal tab to another tab in its pane. A
    /// terminal alone in its pane stays: hiding it would close the pane.
    fn hide_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shows_terminal(cx) {
            return;
        }
        let pane = self.active_pane.clone();
        let ix = pane.read(cx).active_ix();
        let tabs = pane.read(cx).tabs();
        // The nearest tab before it that isn't a terminal, else the first after.
        let target = (0..ix).rev().find(|&i| !matches!(tabs[i], PaneItem::Terminal(_)))
            .or_else(|| (ix + 1..tabs.len()).find(|&i| !matches!(tabs[i], PaneItem::Terminal(_))));
        if let Some(target) = target {
            self.activate_in(&pane, target, window, cx);
        }
        cx.notify();
    }

    /// Every Git Log tab, in pane order.
    pub(super) fn git_logs(&self, cx: &App) -> Vec<Entity<GitLog>> {
        self.items(cx).into_iter().filter_map(|item| item.git_log().cloned()).collect()
    }

    /// Re-reads every open Git Log tab after commits, fetches and checkouts.
    pub(super) fn reload_git_logs(&mut self, cx: &mut Context<Self>) {
        for log in self.git_logs(cx) {
            log.update(cx, |l, cx| l.reload(cx));
        }
    }

    /// An open Git Log tab to bring forward: the active one, else one in the
    /// active pane, else the first open.
    fn existing_git_log(&self, cx: &App) -> Option<Entity<GitLog>> {
        if let Some(PaneItem::GitLog(log)) = self.active_item(cx) {
            return Some(log);
        }
        self.active_pane
            .read(cx)
            .tabs()
            .iter()
            .find_map(|item| item.git_log().cloned())
            .or_else(|| self.git_logs(cx).into_iter().next())
    }

    /// A new Git Log tab: the workspace hears its menu, diff and close.
    pub(super) fn add_git_log_tab(&mut self, log: &Entity<GitLog>, window: &mut Window, cx: &mut Context<Self>) {
        let subscription = cx.subscribe_in(log, window, |ws, log, event: &GitLogEvent, window, cx| match event {
            GitLogEvent::OpenDiff(source) => {
                ws.show_diff(source.clone(), window, cx);
            }
            GitLogEvent::Menu { entry, position } => ws.open_commit_menu(entry.clone(), *position, window, cx),
            GitLogEvent::Close => ws.remove_item(&PaneItem::GitLog(log.clone()), window, cx),
        });
        // Dropped with the tab (see `remove_item`).
        self.tab_subscriptions.insert(log.entity_id(), vec![subscription]);
    }

    /// Git Log as a tab (⌘9 / Alt+9): closes the active one, else brings an
    /// open one forward (whole log), else opens one.
    pub(super) fn toggle_git_log(&mut self, _: &ToggleGitLog, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(PaneItem::GitLog(log)) = self.active_item(cx) {
            self.close_item(&PaneItem::GitLog(log), window, cx);
            return;
        }
        if let Some(log) = self.existing_git_log(cx) {
            let repo = self.repo(cx);
            log.update(cx, |l, cx| {
                let repo_changed = l.set_repo(repo, cx);
                let path_changed = l.show_path(None, cx);
                if !repo_changed && !path_changed {
                    l.reload(cx);
                }
            });
            self.activate_item(&PaneItem::GitLog(log.clone()), window, cx);
            log.update(cx, |l, cx| l.focus_filter(window, cx));
            self.schedule_session_save(cx);
            cx.notify();
            return;
        }
        self.open_git_log(window, cx);
    }

    /// The active file's commits (Git → Show History).
    pub(super) fn show_file_history(&mut self, _: &ShowFileHistory, window: &mut Window, cx: &mut Context<Self>) {
        let rel = self.active_editor(cx).and_then(|e| {
            let path = e.read(cx).doc.read(cx).path.clone()?;
            Some(path.strip_prefix(self.repo(cx).as_ref()?).ok()?.to_string_lossy().replace('\\', "/"))
        });
        let Some(rel) = rel else {
            self.toast(ToastKind::Info, "This file isn't in a Git repository", None, cx);
            return;
        };
        self.show_history_of(rel, window, cx);
    }

    /// The commits touching `rel` (repository-relative) in a Git Log tab.
    pub(super) fn show_history_of(&mut self, rel: String, window: &mut Window, cx: &mut Context<Self>) {
        let repo = self.repo(cx);
        if let Some(log) = self.existing_git_log(cx) {
            log.update(cx, |l, cx| {
                let repo_changed = l.set_repo(repo, cx);
                let path_changed = l.show_path(Some(rel), cx);
                if !repo_changed && !path_changed {
                    l.reload(cx);
                }
            });
            self.activate_item(&PaneItem::GitLog(log.clone()), window, cx);
            log.update(cx, |l, cx| l.focus_filter(window, cx));
        } else {
            if repo.is_none() {
                self.toast(ToastKind::Info, "Not a Git repository", None, cx);
                return;
            }
            let log = cx.new(|cx| GitLog::for_tab(repo, Some(rel), cx));
            self.add_tab(PaneItem::GitLog(log.clone()), window, cx);
            log.update(cx, |l, cx| l.focus_filter(window, cx));
        }
        self.schedule_session_save(cx);
        cx.notify();
    }

    pub(super) fn open_git_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_repo(cx) {
            self.toast(ToastKind::Info, "Not a Git repository", None, cx);
            return;
        }
        let repo = self.repo(cx);
        if let Some(log) = self.existing_git_log(cx) {
            log.update(cx, |l, cx| {
                let repo_changed = l.set_repo(repo, cx);
                let path_changed = l.show_path(None, cx);
                if !repo_changed && !path_changed {
                    l.reload(cx);
                }
            });
            self.activate_item(&PaneItem::GitLog(log.clone()), window, cx);
            log.update(cx, |l, cx| l.focus_filter(window, cx));
        } else {
            let log = cx.new(|cx| GitLog::for_tab(repo, None, cx));
            self.add_tab(PaneItem::GitLog(log.clone()), window, cx);
            log.update(cx, |l, cx| l.focus_filter(window, cx));
        }
        self.schedule_session_save(cx);
        cx.notify();
    }

    /// The active pane's current tab, if it's a terminal.
    pub(super) fn active_terminal(&self, cx: &App) -> Option<Entity<TerminalView>> {
        self.active_item(cx)?.terminal().cloned()
    }

    /// Every terminal tab, in pane order.
    pub(super) fn all_terminals(&self, cx: &App) -> Vec<Entity<TerminalView>> {
        self.items(cx).into_iter().filter_map(|item| item.terminal().cloned()).collect()
    }

    /// The pane holding a terminal and its tab index there.
    pub(super) fn terminal_position(&self, terminal: &Entity<TerminalView>, cx: &App) -> Option<(Entity<Pane>, usize)> {
        self.locate(terminal.entity_id(), cx)
    }

    /// Shows a terminal's tab in its pane and focuses it.
    pub(super) fn activate_terminal(&mut self, terminal: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((pane, ix)) = self.locate(terminal.entity_id(), cx) {
            self.activate_in(&pane, ix, window, cx);
        }
    }

    /// Where a new shell starts: the current file's project folder (else the
    /// primary one; without a project, the file's own folder).
    pub(super) fn terminal_cwd(&self, cx: &App) -> PathBuf {
        self.active_folder(cx)
            .or_else(|| self.active_editor(cx).and_then(|e| e.read(cx).doc.read(cx).path.as_deref()?.parent().map(Path::to_path_buf)))
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    /// Starts a shell in a new tab of the active pane, after its current
    /// tab, and focuses it.
    pub(super) fn new_terminal(&mut self, _: &NewTerminal, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.active_pane.clone();
        self.new_terminal_in_pane(&pane, window, cx);
    }

    /// Starts a shell in a new tab of `pane` and focuses it.
    pub(super) fn new_terminal_in_pane(&mut self, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.terminal_cwd(cx);
        let terminal = TerminalView::create(cwd, None, cx);
        let ix = self.insert_tab_in_pane(pane, PaneItem::Terminal(terminal), false, None, window, cx);
        self.activate_in(pane, ix, window, cx);
        cx.notify();
    }

    /// A terminal tab: the workspace hears its title, shell, links and menu.
    pub(super) fn add_terminal_tab(&mut self, terminal: &Entity<TerminalView>, window: &mut Window, cx: &mut Context<Self>) {
        let subscription = cx.subscribe_in(terminal, window, |ws, terminal, event: &TerminalEvent, window, cx| match event {
            TerminalEvent::TitleChanged => {
                ws.schedule_session_save(cx);
                cx.notify();
            }
            TerminalEvent::Exited if terminal.read(cx).run().is_some() => {
                // A Run tab stays open, showing how its program went.
                ws.collect_run_problems(terminal, cx);
                ws.update_running(cx);
                cx.notify();
            }
            TerminalEvent::Exited => ws.remove_item(&PaneItem::Terminal(terminal.clone()), window, cx),
            TerminalEvent::Failed(error) => ws.terminal_failed(terminal, error.clone(), window, cx),
            TerminalEvent::OpenFile { path, line, column } => ws.open_at(path.clone(), *line, *column, window, cx),
            TerminalEvent::ContextMenu(position) => ws.open_terminal_menu(terminal.clone(), *position, window, cx),
        });
        // Dropped with the tab (see `remove_item`).
        self.tab_subscriptions.insert(terminal.entity_id(), vec![subscription]);
    }

    /// A terminal's shell couldn't start: its tab goes, with a message.
    pub(super) fn terminal_failed(&mut self, terminal: &Entity<TerminalView>, error: String, window: &mut Window, cx: &mut Context<Self>) {
        self.remove_item(&PaneItem::Terminal(terminal.clone()), window, cx);
        self.toast(ToastKind::Error, "Couldn't start the terminal", Some(error), cx);
    }

    /// A Run tab finished: what its output reports goes to Problems (a run
    /// without problems clears the last one's), and a test runner's results
    /// to the Find panel and the gutter.
    pub(super) fn collect_run_problems(&mut self, terminal: &Entity<TerminalView>, cx: &mut Context<Self>) {
        let Some((target, _)) = terminal.read(cx).run().cloned() else { return };
        let output = terminal.read(cx).output();
        let framework = crate::test_run::Framework::of(&target.command);
        let task = cx.spawn(async move |ws, cx| {
            let cwd = target.cwd.clone();
            let (problems, tests) = cx
                .background_executor()
                .spawn(async move {
                    let text = output.text();
                    let tests = framework.map(|f| crate::test_run::parse(f, &text, &cwd)).filter(|t| !t.results.is_empty());
                    (run::output_problems(&text, &cwd), tests)
                })
                .await;
            ws.update(cx, |ws, cx| {
                if let Some(tests) = tests {
                    ws.show_test_run(target.clone(), tests, cx);
                }
                let run = (!problems.is_empty()).then_some((target.name, problems));
                ws.problems.update(cx, |p, cx| p.set_run(run, cx));
                cx.notify();
            })
            .ok();
        });
        task.detach();
        cx.notify();
    }

    /// Open files may have a language now, or one with a grammar.
    /// The folder trust decides about: the project, else the active file's.
    /// The folder trust is about: a project folder that isn't trusted (the
    /// first), else the primary one; without a project, the file's folder.
    pub(super) fn trust_folder(&self, cx: &App) -> Option<PathBuf> {
        if let Some(project) = &self.folders {
            let untrusted = project.folders().iter().find(|f| !crate::trust::is_trusted(f));
            return Some(untrusted.map_or_else(|| project.primary().to_path_buf(), Clone::clone));
        }
        self.active_editor(cx)?.read(cx).doc.read(cx).path.as_deref()?.parent().map(Path::to_path_buf)
    }

    pub(super) fn restricted(&self, cx: &App) -> bool {
        self.trust_folder(cx).is_some_and(|f| !crate::trust::is_trusted(&f))
    }

    pub(super) fn project_trust(&mut self, _: &ProjectTrust, window: &mut Window, cx: &mut Context<Self>) {
        self.open_trust_dialog(window, cx);
    }

    pub(super) fn open_trust_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.trust_folder(cx) else {
            self.toast(ToastKind::Info, "Open a folder to trust it", None, cx);
            return;
        };
        self.trust_waits = false;
        self.close_modal(window, cx);
        let dialog = cx.new(|cx| crate::trust_dialog::TrustDialog::new(folder, window, cx));
        let subscription = cx.subscribe_in(&dialog, window, |ws, _, event: &crate::trust_dialog::TrustDialogEvent, window, cx| {
            use crate::trust_dialog::TrustDialogEvent;
            match event {
                TrustDialogEvent::Trust(folder) => {
                    ws.close_modal(window, cx);
                    crate::trust::trust(folder, cx);
                }
                TrustDialogEvent::Untrust(folder) => {
                    ws.close_modal(window, cx);
                    crate::trust::untrust(folder, cx);
                }
                TrustDialogEvent::Dismissed => ws.close_modal(window, cx),
            }
        });
        self.modals.open(Modal::Trust(dialog), subscription);
        cx.notify();
    }

    /// Asks the trust question Welcome Setup held back, once nothing covers
    /// the project. Deferred: what closed Welcome Setup or a dialog may be
    /// opening another (its settings link opens Preferences, asked after).
    pub(super) fn ask_waiting_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.trust_waits {
            return;
        }
        cx.defer_in(window, |ws, window, cx| {
            if ws.trust_waits && ws.onboarding.is_none() && ws.modals.current.is_none() {
                ws.trust_waits = false;
                if ws.restricted(cx) {
                    ws.open_trust_dialog(window, cx);
                }
            }
        });
    }

    /// Starts what trust allows, or stops it.
    pub(super) fn trust_changed(&mut self, cx: &mut Context<Self>) {
        if self.restricted(cx) {
            self.lsp.update(cx, |s, _| s.shutdown_all());
        }
        for editor in self.shown_editors(cx) {
            editor.update(cx, |e, cx| e.trust_changed(cx));
            // Starts its server when trusted now.
            self.lsp.update(cx, |s, cx| s.register(&editor, cx));
        }
        self.refresh_git(cx);
        // Gemini CLI is told whether the project is trusted.
        self.schedule_agent_context(cx);
        cx.notify();
    }

    pub(super) fn extensions_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_extension_views(cx);
        for editor in self.shown_editors(cx) {
            if editor.update(cx, |e, cx| e.refresh_language(cx)) {
                self.servers_follow_language(&editor, cx);
            }
        }
        if let Some(message) = cx.global::<extensions::ExtensionsChanged>().message.clone() {
            self.toast(ToastKind::Info, message, None, cx);
        }
        self.offer_wasi_sdk(window, cx);
        cx.notify();
    }

    /// Grammars are waiting for the WebAssembly toolchain: asks to download
    /// it, once per reload of the extensions (in one window).
    pub(super) fn offer_wasi_sdk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let waiting = extensions::waiting_for_toolchain();
        let generation = cx.global::<extensions::ExtensionsChanged>().generation;
        let Some(mb) = crate::wasi_sdk::download_mb() else { return };
        if waiting.is_empty() || crate::wasi_sdk::installing() || ASKED.swap(generation, std::sync::atomic::Ordering::SeqCst) == generation {
            return;
        }
        let detail = format!(
            "Extensions' grammars ({}) are compiled to WebAssembly, which runs them sandboxed. The compiler, wasi-sdk, is a {mb} MB download (about 170 MB on disk, in Kuana's config folder).",
            waiting.join(", ")
        );
        let rx = window.prompt(PromptLevel::Info, "Download the WebAssembly toolchain?", Some(&detail), &["Download", "Not Now"], cx);
        cx.spawn_in(window, async move |this, cx| {
            if rx.await != Ok(0) {
                return;
            }
            let result = cx.background_executor().spawn(async { crate::wasi_sdk::install() }).await;
            this.update(cx, |ws, cx| match result {
                Ok(()) => {
                    ws.toast(ToastKind::Success, "wasi-sdk installed; building grammars", None, cx);
                    extensions::reload(cx);
                }
                Err(err) => ws.toast(ToastKind::Error, "Couldn't install wasi-sdk", Some(err), cx),
            })
            .ok();
        })
        .detach();
    }
}
