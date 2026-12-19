mod conversation;
mod navigation;
use super::*;
use gpui::prelude::FluentBuilder as _;
use gpui_kit::component::{
    Disableable, Icon, IconName as I, Sizable,
    button::{Button, ButtonVariants},
    h_flex,
    input::Textarea,
    text::TextView,
    v_flex,
};

const INK: u32 = 0x18191d;
const SIDE: u32 = 0x131418;
const CARD: u32 = 0x212329;
const LINE: u32 = 0x33353d;
const FG: u32 = 0xedece9;
const DIM: u32 = 0x9fa1ae;
const PEACH: u32 = 0xffb783;
const GREEN: u32 = 0x75d6b4;

fn icon(name: I, color: u32, sz: f32) -> Icon {
    Icon::new(name).with_size(px(sz)).text_color(rgb(color))
}
fn logo() -> Div {
    h_flex()
        .size(px(30.))
        .justify_center()
        .rounded_lg()
        .bg(rgb(PEACH))
        .child(icon(I::SquareTerminal, SIDE, 20.))
}

impl Desk {
    fn diff_view(&self, diff: &str, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .min_h_0()
            .flex_1()
            .p_5()
            .gap_3()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("back")
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("返回对话")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.changes = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_color(rgb(DIM))
                            .child("本地 Git 变更 · 包含已有修改"),
                    ),
            )
            .child(
                v_flex()
                    .id("patch")
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .bg(rgb(SIDE))
                    .rounded_lg()
                    .font_family(if cfg!(target_os = "windows") {
                        "Consolas"
                    } else if cfg!(target_os = "macos") {
                        "Menlo"
                    } else {
                        "DejaVu Sans Mono"
                    })
                    .text_size(px(13.))
                    .children(diff.lines().take(1200).map(|line| {
                        let color = if line.starts_with('+') {
                            GREEN
                        } else if line.starts_with('-') {
                            0xff9890
                        } else if line.starts_with("diff ") || line.starts_with("@@") {
                            PEACH
                        } else {
                            FG
                        };
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(color))
                            .child(line.chars().take(1000).collect::<String>())
                            .when(line.chars().nth(1000).is_some(), |el| el.child("…"))
                    }))
                    .when(diff.lines().nth(1200).is_some(), |el| {
                        el.child("… 仅显示前 1200 行。")
                    }),
            )
    }
}

impl Render for Desk {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .data
            .sessions
            .iter()
            .find(|(id, _)| id == &self.selected)
            .map(|(_, t)| t.clone())
            .unwrap_or_else(|| "新对话".into());
        h_flex()
            .size_full()
            .bg(rgb(INK))
            .text_color(rgb(FG))
            .text_size(px(14.))
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                let key = &e.keystroke;
                if key.key == "enter" && (key.modifiers.control || key.modifiers.platform) {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.send(w, cx);
                }
            }))
            .child(self.sidebar(cx))
            .child(
                v_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(58.))
                            .flex_shrink_0()
                            .px_6()
                            .gap_3()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(icon(I::GalleryVerticalEnd, DIM, 16.))
                            .child(div().truncate().child(title))
                            .child(div().flex_1())
                            .when_some(self.workspace.as_ref(), |el, ws| {
                                el.child(icon(I::Folder, DIM, 15.))
                                    .child(div().truncate().text_color(rgb(DIM)).child(ws.name()))
                                    .child(
                                        Button::new("changes")
                                            .outline()
                                            .small()
                                            .disabled(self.job.is_some() || self.loading_changes)
                                            .icon(if self.changes.is_some() {
                                                I::RefreshCw
                                            } else {
                                                I::FileText
                                            })
                                            .label(if self.changes.is_some() {
                                                "刷新"
                                            } else {
                                                "查看变更"
                                            })
                                            .on_click(cx.listener(|s, _, _, cx| s.preview(cx))),
                                    )
                            }),
                    )
                    .when_some(self.changes.as_deref(), |el, diff| {
                        el.child(self.diff_view(diff, cx))
                    })
                    .when(self.changes.is_none(), |el| {
                        el.child(
                            v_flex()
                                .w_full()
                                .max_w(px(880.))
                                .flex_1()
                                .min_h_0()
                                .px_6()
                                .map(|el| {
                                    if self.data.turns.is_empty() && self.question.is_empty() {
                                        el.child(self.welcome(cx))
                                    } else {
                                        el.child(self.transcript(cx))
                                    }
                                })
                                .child(self.composer(cx)),
                        )
                    }),
            )
    }
}
