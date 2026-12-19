use super::*;
use gpui_kit::component::diff::{Diff, DiffMode, DiffState};

pub(crate) struct Review {
    tabs: Vec<Tab>,
    index: usize,
    split: bool,
}
struct Tab {
    name: &'static str,
    content: Body,
    truncated: bool,
}
enum Body {
    Patch(Entity<DiffState>),
    Text(String),
}

impl Review {
    pub fn message(text: String) -> Self {
        Self {
            tabs: vec![Tab {
                name: "提示",
                content: Body::Text(text),
                truncated: false,
            }],
            index: 0,
            split: false,
        }
    }
    pub fn new(sections: Vec<changes::Section>, cx: &mut Context<Desk>) -> Self {
        if sections.is_empty() {
            return Self::message("当前目录没有可显示的变更。".into());
        }
        let tabs = sections
            .into_iter()
            .map(|section| {
                let content = match section.content {
                    changes::Body::Files(files) => {
                        Body::Patch(cx.new(|cx| DiffState::new(files, cx)))
                    }
                    changes::Body::Text(text) => Body::Text(text),
                };
                Tab {
                    name: section.name,
                    content,
                    truncated: section.truncated,
                }
            })
            .collect();
        Self {
            tabs,
            index: 0,
            split: false,
        }
    }
}

impl Desk {
    pub(super) fn diff_view(&self, review: &Review, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = &review.tabs[review.index];
        let mut panel = v_flex()
            .w_full()
            .min_h_0()
            .flex_1()
            .p_4()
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
                    )
                    .child(div().flex_1())
                    .when(matches!(tab.content, Body::Patch(_)), |el| {
                        el.child(
                            Button::new("layout")
                                .small()
                                .outline()
                                .icon(I::PanelRight)
                                .label(if review.split {
                                    "统一视图"
                                } else {
                                    "并排对比"
                                })
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some(review) = &mut s.changes {
                                        review.split = !review.split;
                                        let mode = if review.split {
                                            DiffMode::Split
                                        } else {
                                            DiffMode::Unified
                                        };
                                        for tab in &review.tabs {
                                            if let Body::Patch(state) = &tab.content {
                                                state.update(cx, |state, cx| {
                                                    state.set_mode(mode, cx)
                                                });
                                            }
                                        }
                                        cx.notify();
                                    }
                                })),
                        )
                    }),
            )
            .when(review.tabs.len() > 1, |el| {
                el.child(
                    h_flex()
                        .gap_2()
                        .children(review.tabs.iter().enumerate().map(|(i, t)| {
                            Button::new(("group", i))
                                .small()
                                .ghost()
                                .label(t.name)
                                .when(i == review.index, |b| b.bg(rgb(LINE)))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(review) = &mut s.changes {
                                        review.index = i;
                                        cx.notify();
                                    }
                                }))
                        })),
                )
            })
            .when(tab.truncated, |el| {
                el.child(
                    div()
                        .text_color(rgb(PEACH))
                        .child("仅预览前 128 KiB，完整变更请在 Git 中查看。"),
                )
            });
        panel = match &tab.content {
            Body::Patch(state) => panel.child(
                div().flex_1().min_h_0().w_full().child(
                    Diff::new(state)
                        .size_full()
                        .syntax_highlight(true)
                        .soft_wrap(true),
                ),
            ),
            Body::Text(text) => panel.child(
                div()
                    .id(("raw", review.index))
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .rounded_lg()
                    .bg(rgb(SIDE))
                    .p_3()
                    .text_size(px(13.))
                    .child(text.clone()),
            ),
        };
        panel
    }
}
