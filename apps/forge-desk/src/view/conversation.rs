use super::*;
impl Desk {
    pub(super) fn transcript(&self, cx: &Context<Self>) -> impl IntoElement {
        let desk = cx.entity();
        list(self.transcript_list.clone(), move |ix, _, cx| {
            desk.read(cx).turn_row(ix, desk.clone()).into_any_element()
        })
        .w_full()
        .min_h_0()
        .flex_1()
    }

    fn turn_row(&self, ix: usize, desk: Entity<Self>) -> impl IntoElement {
        let active = ix == self.data.turns.len();
        let show_report = !self.report.model.is_empty()
            && (active
                || self
                    .data
                    .turns
                    .get(ix)
                    .is_some_and(|turn| turn.request == self.report_id));
        let activity_desk = desk.clone();
        let (question, answer) = match self.data.turns.get(ix) {
            Some(turn) => (turn.input.as_str(), turn.output.as_str()),
            None => (self.question.as_str(), self.partial.as_str()),
        };
        v_flex()
            .py_3()
            .w_full()
            .gap_3()
            .px_2()
            .child(
                div()
                    .rounded_lg()
                    .bg(rgb(CARD))
                    .p_4()
                    .child(question.to_string())
                    .when(active && self.job.is_none() && !self.loading, |el| {
                        let input = question.to_owned();
                        el.child(
                            Button::new("copy-task")
                                .small()
                                .ghost()
                                .icon(I::Copy)
                                .label("复制任务")
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(input.clone()))
                                }),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(icon(I::SquareTerminal, PEACH, 18.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Codex"))
                    .when(active, |el| {
                        el.child(div().text_color(rgb(DIM)).child(if self.cancelling {
                            "正在停止…".into()
                        } else if self.loading && self.notice.is_none() {
                            "已完成".into()
                        } else if self.job.is_none() {
                            "未完成".into()
                        } else {
                            self.status.clone()
                        }))
                    })
                    .child(div().flex_1())
                    .when(!answer.is_empty(), |el| {
                        el.child(
                            Button::new(("copy", ix))
                                .ghost()
                                .small()
                                .icon(I::Copy)
                                .tooltip("复制回复")
                                .on_click(move |_, _, cx| {
                                    let source = desk.read(cx);
                                    let text = source
                                        .data
                                        .turns
                                        .get(ix)
                                        .map(|t| &t.output)
                                        .unwrap_or(&source.partial)
                                        .clone();
                                    cx.write_to_clipboard(ClipboardItem::new_string(text))
                                }),
                        )
                    }),
            )
            .when(show_report, |el| el.child(self.activity(ix, activity_desk)))
            .when(!answer.is_empty(), |el| {
                el.child(
                    (if active {
                        TextView::new(&self.reply).stream_fade(self.job.is_some())
                    } else {
                        TextView::markdown(("answer", ix), answer.to_owned())
                    })
                    .scrollable(false)
                    .selectable(true)
                    .image_source(|_| ImageSource::from("icons/file.svg"))
                    .link(|_, _| None),
                )
            })
    }
}
impl Desk {
    pub(super) fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.job.is_some();
        let blocked = self.workspace.is_none()
            || self.picking
            || self.data.pending
            || self.loading
            || self.fetching;
        v_flex()
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .py_5()
            .when_some(self.notice.clone(), |el, msg| {
                el.child(div().text_color(rgb(PEACH)).child(msg))
            })
            .when(self.data.pending, |el| {
                el.child(
                    div()
                        .text_color(rgb(PEACH))
                        .child("会话状态未确认，已暂停发送。请先核对文件，再新建对话。"),
                )
            })
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .bg(rgb(CARD))
                    .border_1()
                    .border_color(rgb(if self.write { PEACH } else { LINE }))
                    .child(
                        Textarea::new(&self.input)
                            .appearance(false)
                            .bordered(false)
                            .h(px(84.))
                            .aria_label("编程任务")
                            .disabled(blocked || busy),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(self.model_trigger(busy || blocked, cx))
                            .child(
                                Button::new("permission")
                                    .small()
                                    .ghost()
                                    .disabled(busy || blocked)
                                    .icon(if self.write { I::FileText } else { I::Eye })
                                    .label(if self.write {
                                        "工作区可写"
                                    } else {
                                        "只读"
                                    })
                                    .tooltip(if self.write {
                                        "切回只读模式"
                                    } else {
                                        "允许 Codex 修改工作区文件并执行命令"
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.write = !s.write;
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1())
                            .when(!busy, |el| {
                                el.child(div().text_size(px(12.)).text_color(rgb(DIM)).child(
                                    if cfg!(target_os = "macos") {
                                        "⌘ Enter"
                                    } else {
                                        "Ctrl + Enter"
                                    },
                                ))
                                .child(
                                    Button::new("send")
                                        .disabled(blocked)
                                        .icon(I::ArrowUp)
                                        .label("发送")
                                        .on_click(cx.listener(|s, _, w, cx| s.send(w, cx))),
                                )
                            })
                            .when(busy, |el| {
                                el.child(
                                    Button::new("stop")
                                        .danger()
                                        .disabled(self.cancelling)
                                        .icon(I::Square)
                                        .label("停止")
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            if let Some(job) = &s.job {
                                                job.cancel();
                                                s.cancelling = true;
                                                cx.notify();
                                            }
                                        })),
                                )
                            }),
                    ),
            )
    }
}
