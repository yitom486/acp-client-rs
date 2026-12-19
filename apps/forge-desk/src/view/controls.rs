use super::*;
use crate::agent::discover;
use crate::report::Selection;

impl Desk {
    fn load_models(&mut self, cx: &mut Context<Self>) {
        if self.job.is_some() || self.fetching {
            return;
        }
        let Some(ws) = &self.workspace else { return };
        let Some(program) = self.program.clone() else {
            self.notice = Some("未找到 Codex CLI，请检查 PATH。".into());
            cx.notify();
            return;
        };
        let cwd = ws.root.clone();
        self.fetching = true;
        self.catalog = Some(Ok(Vec::new()));
        let load = cx.background_spawn(async move { discover(program, cwd) });
        cx.spawn(async move |this, cx| {
            let result = load.await;
            let _ = this.update(cx, |s, cx| {
                s.fetching = false;
                if s.catalog.is_some() {
                    s.catalog = Some(result.map_err(|e| e.to_string()));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn model_trigger(&self, disabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let label = match &self.selection {
            Some(choice) => format!(
                "{}{}",
                choice.model,
                choice
                    .effort
                    .as_ref()
                    .map(|e| format!(" · {e}"))
                    .unwrap_or_default()
            ),
            None => "Codex 默认".into(),
        };
        Button::new("models")
            .small()
            .ghost()
            .disabled(disabled || self.fetching)
            .icon(I::Cpu)
            .tooltip(format!("切换模型和推理强度 · {label}"))
            .child(div().truncate().max_w(px(165.)).child(label))
            .child(icon(I::ChevronDown, DIM, 13.))
            .on_click(cx.listener(|s, _, _, cx| s.load_models(cx)))
    }

    pub(super) fn model_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut rows = v_flex()
            .id("available-models")
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .gap_2();
        match &self.catalog {
            _ if self.fetching => rows = rows.child("正在读取 Codex 模型列表…"),
            Some(Err(e)) => {
                rows = rows.child(
                    div()
                        .text_color(rgb(PEACH))
                        .child(format!("读取失败 · {e}")),
                )
            }
            Some(Ok(models)) if models.is_empty() => rows = rows.child("当前服务未提供可选模型。"),
            Some(Ok(models)) => {
                let mut level_id = 0usize;
                for m in models {
                    let mut levels = h_flex().gap_1().flex_wrap();
                    let options = if m.efforts.is_empty() {
                        vec![None]
                    } else {
                        m.efforts.iter().cloned().map(Some).collect()
                    };
                    for effort in options {
                        level_id += 1;
                        let choice = Selection {
                            model: m.model.clone(),
                            effort,
                        };
                        let selected = self.selection.as_ref() == Some(&choice);
                        let mut label = choice.effort.clone().unwrap_or_else(|| "使用模型".into());
                        if selected {
                            label.push_str(" ✓");
                        }
                        levels = levels.child(
                            Button::new(("level", level_id))
                                .small()
                                .outline()
                                .label(label)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.selection = Some(choice.clone());
                                    s.catalog = None;
                                    cx.notify();
                                })),
                        );
                    }
                    rows = rows.child(
                        v_flex()
                            .flex_shrink_0()
                            .gap_2()
                            .p_4()
                            .bg(rgb(CARD))
                            .rounded_lg()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(icon(I::Cpu, PEACH, 16.))
                                    .child(m.display_name.clone())
                                    .when(m.display_name != m.model, |el| {
                                        el.child(
                                            div()
                                                .truncate()
                                                .text_color(rgb(DIM))
                                                .child(m.model.clone()),
                                        )
                                    }),
                            )
                            .child(levels),
                    );
                }
            }
            None => {}
        }
        v_flex()
            .w_full()
            .max_w(px(850.))
            .min_h_0()
            .flex_1()
            .p_6()
            .gap_4()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("models-close")
                            .ghost()
                            .icon(I::ArrowLeft)
                            .label("返回对话")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.catalog = None;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("models-reset")
                            .outline()
                            .label("使用 Codex 默认配置")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.selection = None;
                                s.catalog = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("models-refresh")
                            .outline()
                            .disabled(self.fetching)
                            .icon(I::RefreshCw)
                            .label("刷新")
                            .on_click(cx.listener(|s, _, _, cx| s.load_models(cx))),
                    ),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(19.))
                    .child("模型与推理强度"),
            )
            .child(
                div()
                    .text_color(rgb(DIM))
                    .child("选择从下一轮生效，切换会话后恢复默认。不会修改 CLI 的全局配置。"),
            )
            .child(rows)
    }
}
