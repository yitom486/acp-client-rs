use super::*;

#[derive(Default)]
pub(crate) struct Tasks(Vec<Running>);
impl Global for Tasks {}

struct Running {
    window: AnyWindowHandle,
    id: String,
    root: PathBuf,
    topic: String,
    write: bool,
    title: String,
}
impl Tasks {
    pub fn check(&self, root: &Path, topic: &str, write: bool) -> Result<(), &'static str> {
        for running in &self.0 {
            compatible(
                &running.root,
                &running.topic,
                running.write,
                root,
                topic,
                write,
            )?;
        }
        Ok(())
    }
    pub fn stop_tracking(id: &str, cx: &mut App) {
        cx.update_global::<Self, _>(|tasks, _| tasks.0.retain(|r| r.id != id));
    }
}
impl Desk {
    pub(crate) fn track(&self, w: &Window, cx: &mut Context<Self>) {
        let Some(ws) = &self.workspace else { return };
        let item = Running {
            window: w.window_handle(),
            id: self.report_id.clone(),
            root: ws.root.clone(),
            topic: self.selected.clone(),
            write: self.write,
            title: self
                .question
                .trim()
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(45)
                .collect(),
        };
        cx.update_global::<Tasks, _>(|tasks, _| tasks.0.push(item));
    }
    pub(super) fn parallel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let new = Button::new("parallel")
            .ghost()
            .w_full()
            .icon(icon(I::WindowMaximize, PEACH, 16.))
            .child(div().flex_1().child("新建智能体窗口"))
            .on_click(cx.listener(|s, _, _, cx| {
                open_desk(
                    s.db.clone(),
                    s.workspace.as_ref().map(|ws| ws.root.clone()),
                    cx,
                )
            }));
        let tasks = &cx.global::<Tasks>().0;
        v_flex()
            .gap_1()
            .px_3()
            .child(new)
            .when(!tasks.is_empty(), |el| {
                el.child(
                    div()
                        .px_2()
                        .pt_2()
                        .text_color(rgb(DIM))
                        .text_size(px(12.))
                        .child(format!("执行中  ·  {}", tasks.len())),
                )
                .child(
                    v_flex()
                        .id("running")
                        .overflow_y_scroll()
                        .max_h(px(114.))
                        .children(tasks.iter().enumerate().map(|(i, r)| {
                            let window = r.window;
                            Button::new(("running", i))
                                .small()
                                .ghost()
                                .flex_shrink_0()
                                .w_full()
                                .icon(icon(
                                    I::SquareTerminal,
                                    if r.write { PEACH } else { GREEN },
                                    15.,
                                ))
                                .tooltip(format!(
                                    "{} · {}",
                                    r.root.display(),
                                    if r.write { "可写" } else { "只读" }
                                ))
                                .child(div().truncate().flex_1().child(r.title.clone()))
                                .on_click(move |_, w, cx| {
                                    if w.window_handle() != window {
                                        cx.defer(move |cx| {
                                            let _ =
                                                window.update(cx, |_, w, _| w.activate_window());
                                        });
                                    }
                                })
                        })),
                )
            })
    }
}

fn compatible(
    active_root: &Path,
    active_topic: &str,
    active_write: bool,
    root: &Path,
    topic: &str,
    write: bool,
) -> Result<(), &'static str> {
    if active_root == root && active_topic == topic {
        return Err("此会话已在另一个窗口执行。");
    }
    if write && active_write && (root.starts_with(active_root) || active_root.starts_with(root)) {
        return Err("另一个智能体正在修改此工作区。可以切换到只读，或选择其他目录。");
    }

    Ok(())
}
#[cfg(test)]
mod tests {
    use super::{Path, compatible};
    #[test]
    fn parallel_sessions_do_not_collide() {
        let active = Path::new("repo");
        let nested = active.join("sub");
        let other = Path::new("repo-next");
        assert!(compatible(active, "a", false, active, "a", false).is_err());
        assert!(compatible(active, "a", false, active, "b", false).is_ok());
        assert!(compatible(active, "a", true, active, "b", false).is_ok());
        assert!(compatible(active, "a", true, &nested, "b", true).is_err());
        assert!(compatible(&nested, "a", true, active, "b", true).is_err());
        assert!(compatible(active, "a", true, other, "b", true).is_ok());
    }
}
