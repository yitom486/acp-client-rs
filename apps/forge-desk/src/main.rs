#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
extern crate gpui_kit as gpui;
mod agent;
mod changes;
mod files;
mod report;
mod shell;
mod store;
#[cfg(test)]
mod tests;
mod view;
use agent::{Job, Request};
use gpui_kit::{
    component::{Theme, ThemeMode, input::TextareaState, text::TextViewState},
    *,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use store::{Snapshot, Workspace, fresh_id};
use uuid::Uuid;

struct Desk {
    db: PathBuf,
    program: Option<PathBuf>,
    workspace: Option<Workspace>,
    selected: String,
    data: Snapshot,
    input: Entity<TextareaState>,
    transcript_list: ListState,
    reply: Entity<TextViewState>,
    write: bool,
    job: Option<Job>,
    cancelling: bool,
    question: String,
    partial: String,
    status: String,
    selection: Option<report::Selection>,
    report: report::Report,
    report_id: String,
    expanded: bool,
    catalog: Option<Result<Vec<acp_client::adapters::codex::Model>, String>>,
    fetching: bool,
    notice: Option<String>,
    loading: bool,
    picking: bool,
    changes: Option<view::Review>,
    loading_changes: bool,
}

impl Desk {
    fn new(
        db: PathBuf,
        initial: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_global::<view::Tasks>(|s, cx| {
            if s.job.is_none() && !s.loading && s.data.pending {
                s.reload(false, cx);
            }
            cx.notify();
        })
        .detach();
        cx.on_release(|s, cx| {
            if let Some(job) = s.job.take() {
                drop(job);
                view::Tasks::stop_tracking(&s.report_id, cx);
            }
        })
        .detach();
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("描述任务、粘贴报错或提出代码问题…")
                .rows(3)
        });
        let mut desk = Self {
            db,
            program: acp_client::adapters::runtime::find_program("codex"),
            workspace: None,
            selected: fresh_id(),
            data: Snapshot::default(),
            input,
            transcript_list: ListState::new(0, ListAlignment::Top, px(300.)),
            reply: cx.new(|cx| TextViewState::markdown("", cx)),
            write: false,
            job: None,
            cancelling: false,
            question: String::new(),
            partial: String::new(),
            status: String::new(),
            selection: None,
            report: Default::default(),
            report_id: String::new(),
            expanded: false,
            catalog: None,
            fetching: false,
            notice: None,
            loading: false,
            picking: false,
            changes: None,
            loading_changes: false,
        };
        if let Some(path) = initial {
            desk.set_workspace(&path, window, cx);
        }
        desk
    }

    fn set_workspace(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        match Workspace::open(path) {
            Ok(ws) => {
                self.workspace = Some(ws);
                self.select(fresh_id(), window, cx);
            }
            Err(e) => self.notice = Some(e.to_string()),
        }
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() || self.picking || self.loading {
            return;
        }
        self.picking = true;
        let dialog = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择受信任的项目目录".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = dialog.await;
            let _ = this.update_in(cx, |s, w, cx| {
                s.picking = false;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            s.set_workspace(path, w, cx);
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        s.notice =
                            Some("无法启动文件选择器。可以用 forge-desk <项目路径> 启动。".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn select(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some() {
            return;
        }
        self.changes = None;
        self.write = false;
        self.selected = id;
        self.report = report::Report::default();
        self.expanded = false;
        self.selection = None;
        self.catalog = None;
        self.question.clear();
        self.partial.clear();
        self.notice = None;
        self.data = Snapshot::default();
        self.transcript_list.reset(0);
        self.reply = cx.new(|cx| TextViewState::markdown("", cx));
        self.reload(false, cx);
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        cx.notify();
    }

    fn reload(&mut self, completed: bool, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let db = self.db.clone();
        let id = self.selected.clone();
        self.loading = true;
        let task = cx.background_spawn(async move { ws.load(&db, &id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.loading = false;
                match result {
                    Ok(data) => {
                        if completed {
                            s.question.clear();
                            s.partial.clear();
                            s.reply = cx.new(|cx| TextViewState::markdown("", cx));
                        }
                        s.data = data;
                        let rows = s.data.turns.len() + usize::from(!s.question.is_empty());
                        // A committed turn replaces the streaming row in place.
                        // Preserve the reader's scroll anchor across that handoff.
                        if s.transcript_list.item_count() != rows {
                            s.transcript_list.reset(rows);
                            s.transcript_list.set_follow_mode(FollowMode::Tail);
                        } else if rows > 0 {
                            s.transcript_list.remeasure_items(rows - 1..rows);
                        }
                    }
                    Err(e) => {
                        s.notice = Some(format!("无法读取记录 · {e}"));
                        s.data.pending = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.job.is_some()
            || self.loading
            || self.data.pending
            || self.picking
            || self.catalog.is_some()
            || self.fetching
            || self.changes.is_some()
        {
            return;
        }
        let Some(ws) = &self.workspace else {
            self.choose(window, cx);
            return;
        };
        let input = self.input.read(cx).value().to_string();
        if input.trim().is_empty() {
            self.input.update(cx, |i, cx| i.focus(window, cx));
            return;
        }
        if input.len() > 1024 * 1024 {
            self.notice = Some("单次输入最多 1 MiB，请改用工作区内的文件路径。".into());
            cx.notify();
            return;
        }
        let Some(program) = self.program.clone() else {
            self.notice = Some("找不到 Codex CLI，请安装并登录后重新启动 ForgeDesk。".into());
            cx.notify();
            return;
        };
        if let Err(message) = cx
            .global::<view::Tasks>()
            .check(&ws.root, &self.selected, self.write)
        {
            self.notice = Some(message.to_owned());
            cx.notify();
            return;
        }
        let request = Request {
            db: self.db.clone(),
            cwd: ws.root.clone(),
            key: ws.key(&self.selected),
            program,
            write: self.write,
            selection: self.selection.clone(),
            input: input.clone(),
            id: Uuid::new_v4().to_string(),
        };
        let id = request.id.clone();
        let (job, mut events) = match Job::start(request) {
            Err(e) => {
                self.notice = Some(e.to_string());
                cx.notify();
                return;
            }
            Ok(pair) => pair,
        };
        self.job = Some(job);
        self.report_id = id;
        self.reply = cx.new(|cx| TextViewState::markdown("", cx));
        self.notice = None;
        self.question = input;
        self.track(window, cx);
        self.report = report::Report::default();
        self.expanded = false;
        self.partial.clear();
        self.cancelling = false;
        self.status = "正在连接 Codex".into();
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
        let index = self.data.turns.len();
        self.transcript_list
            .splice(index..self.transcript_list.item_count(), 1);
        self.transcript_list.set_follow_mode(FollowMode::Tail);
        cx.spawn(async move |this, cx| {
            while events.recv().await.is_some() {
                if this.update(cx, |desk, cx| desk.apply_progress(cx)).is_err() {
                    return;
                }
                // Paint the first chunk immediately, then batch bursts into frames.
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
            }
            // The worker owns every sender. Closure also covers replay, setup
            // failures and tasks which produced no text at all.
            let _ = this.update(cx, |desk, cx| desk.finish_turn(cx));
        })
        .detach();
        cx.notify();
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        if self.loading_changes || self.job.is_some() {
            return;
        }
        let Some(root) = self.workspace.as_ref().map(|s| s.root.clone()) else {
            return;
        };
        self.loading_changes = true;
        self.changes = Some(view::Review::message("正在读取本地变更…".into()));
        let task = cx.background_spawn(async move { changes::read(&root) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.loading_changes = false;
                if s.changes.is_some() {
                    s.changes = Some(match result {
                        Ok(sections) => view::Review::new(sections, cx),
                        Err(e) => view::Review::message(e.to_string()),
                    });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_progress(&mut self, cx: &mut Context<Self>) {
        let Some(job) = &self.job else { return };
        let update = job.progress();
        if update.status.is_empty() && update.text.is_empty() && update.report.is_none() {
            return;
        }
        if let Some(report) = update.report {
            self.report = report;
            let ix = self.data.turns.len();
            self.transcript_list.remeasure_items(ix..ix + 1);
        }
        if !update.status.is_empty() {
            self.status = update.status;
        }
        if !update.text.is_empty() {
            self.partial.push_str(&update.text);
            self.reply
                .update(cx, |state, cx| state.push_str(&update.text, cx));
            let ix = self.data.turns.len();
            self.transcript_list.remeasure_items(ix..ix + 1);
        }
        cx.notify();
    }

    fn finish_turn(&mut self, cx: &mut Context<Self>) {
        self.apply_progress(cx);
        let Some(job) = self.job.take() else {
            return;
        };
        self.cancelling = false;
        self.report.finish();
        self.status.clear();
        let result = job.finish();
        view::Tasks::stop_tracking(&self.report_id, cx);
        let completed = result.is_ok();
        self.notice = result.err();
        self.reload(completed, cx);
        cx.notify();
    }
}

fn main() -> anyhow::Result<()> {
    let db = store::database()?;
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            cx.set_global(view::Tasks::default());
            open_desk(db, path, cx);
        });
    Ok(())
}
fn window_options(title: &'static str, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1152.), px(768.)),
            cx,
        ))),
        window_min_size: Some(size(px(870.), px(630.))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}
fn open_desk(db: PathBuf, path: Option<PathBuf>, cx: &mut App) {
    let options = window_options("ForgeDesk", cx);
    gpui_kit::open_window(options, cx, move |w, cx| {
        cx.new(|cx| Desk::new(db, path, w, cx))
    })
    .detach_and_log_err(cx);
}
