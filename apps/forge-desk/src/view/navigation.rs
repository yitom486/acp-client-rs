use super::*;
impl Desk {
    pub(super) fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = self.job.is_some() || self.picking || self.loading;
        let ws = self.workspace.as_ref();
        let path = ws
            .map(|s| s.scope.clone())
            .unwrap_or_else(|| "选择本地项目".into());
        let program = self.program.is_some();
        v_flex()
            .w(px(242.))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(SIDE))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                h_flex().h(px(68.)).pl_5().gap_3().child(logo()).child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(18.))
                        .child("ForgeDesk"),
                ),
            )
            .child(
                v_flex()
                    .px_3()
                    .gap_2()
                    .child(
                        Button::new("workspace")
                            .outline()
                            .w_full()
                            .h(px(38.))
                            .disabled(locked)
                            .icon(I::FolderOpen)
                            .tooltip(path)
                            .child(
                                div().flex_1().min_w_0().truncate().child(
                                    ws.map(Workspace::name)
                                        .unwrap_or_else(|| "打开工作区".into()),
                                ),
                            )
                            .child(icon(I::ChevronDown, DIM, 14.))
                            .on_click(cx.listener(|s, _, w, cx| s.choose(w, cx))),
                    )
                    .child(
                        Button::new("new")
                            .ghost()
                            .w_full()
                            .h(px(36.))
                            .disabled(locked || ws.is_none())
                            .icon(icon(I::Plus, PEACH, 17.))
                            .child(div().flex_1().child("新建对话"))
                            .on_click(cx.listener(|s, _, w, cx| s.select(fresh_id(), w, cx))),
                    ),
            )
            .child(self.parallel(cx))
            .child(
                div().px_3().child(
                    Button::new("terminal")
                        .ghost()
                        .w_full()
                        .disabled(ws.is_none())
                        .icon(icon(I::SquareTerminal, PEACH, 16.))
                        .child(div().flex_1().child("本机终端"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(ws) = &s.workspace {
                                terminal::Terminal::open(ws.root.clone(), cx)
                            }
                        })),
                ),
            )
            .child(
                h_flex()
                    .px_5()
                    .mt_3()
                    .mb_2()
                    .justify_between()
                    .text_size(px(12.))
                    .text_color(rgb(DIM))
                    .child("会话记录")
                    .child(self.data.sessions.len().to_string()),
            )
            .child(
                v_flex()
                    .id("sessions")
                    .overflow_y_scroll()
                    .flex_1()
                    .min_h_0()
                    .px_3()
                    .gap_1()
                    .when(self.data.sessions.is_empty(), |el| {
                        el.child(div().p_2().text_color(rgb(DIM)).text_size(px(13.)).child(
                            if self.loading {
                                "正在读取会话…"
                            } else {
                                "暂无会话"
                            },
                        ))
                    })
                    .children(
                        self.data
                            .sessions
                            .iter()
                            .enumerate()
                            .map(|(ix, (id, title))| {
                                let key = id.clone();
                                Button::new(("session", ix))
                                    .ghost()
                                    .disabled(locked)
                                    .w_full()
                                    .flex_shrink_0()
                                    .when(id == &self.selected, |b| b.bg(rgb(CARD)))
                                    .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                                    .on_click(
                                        cx.listener(move |s, _, w, cx| {
                                            s.select(key.clone(), w, cx)
                                        }),
                                    )
                            }),
                    ),
            )
            .child(
                v_flex()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .p_5()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(rgb(DIM))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().size(px(7.)).rounded_full().bg(rgb(if program {
                                GREEN
                            } else {
                                PEACH
                            })))
                            .child(if program {
                                "已检测到 Codex CLI"
                            } else {
                                "未找到 Codex CLI"
                            }),
                    )
                    .child("TurnForge  ·  本地会话存储"),
            )
    }

    pub(super) fn welcome(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_ws = self.workspace.is_some();
        let starters = [
            (
                I::Map,
                "梳理项目",
                "分析项目的目录结构、入口和数据流，列出关键文件和启动方式。",
            ),
            (
                I::Search,
                "审查变更",
                "审查当前 Git 变更，按严重程度列出潜在缺陷和遗漏的测试，标明文件和行号。",
            ),
            (
                I::SquareTerminal,
                "排查故障",
                "找到项目的测试入口，定位可能的故障原因，并提出最小修复方案。",
            ),
        ];
        v_flex()
            .flex_1()
            .w_full()
            .items_center()
            .justify_center()
            .pb_6()
            .gap_3()
            .child(icon(I::SquareTerminal, PEACH, 46.))
            .child(
                div()
                    .text_size(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if has_ws {
                        "今天想构建什么？"
                    } else {
                        "从一个项目开始"
                    }),
            )
            .child(div().text_color(rgb(DIM)).child(if has_ws {
                "选择一个起点，或直接在下方描述任务"
            } else {
                "选择受信任的本地目录，开始与 Codex 协作"
            }))
            .when(has_ws, |el| {
                el.child(
                    h_flex()
                        .gap_3()
                        .mt_4()
                        .children(starters.into_iter().enumerate().map(
                            |(ix, (glyph, label, prompt))| {
                                Button::new(("starter", ix))
                                    .outline()
                                    .h(px(44.))
                                    .px_4()
                                    .icon(icon(glyph, PEACH, 17.))
                                    .label(label)
                                    .disabled(self.data.pending || self.loading)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.input.update(cx, |i, cx| {
                                            i.set_value(prompt, w, cx);
                                            i.focus(w, cx)
                                        })
                                    }))
                            },
                        )),
                )
            })
            .when(!has_ws, |el| {
                el.child(
                    Button::new("open")
                        .mt_4()
                        .icon(I::FolderOpen)
                        .label("选择工作区")
                        .disabled(self.picking)
                        .on_click(cx.listener(|s, _, w, cx| s.choose(w, cx))),
                )
            })
    }
}
