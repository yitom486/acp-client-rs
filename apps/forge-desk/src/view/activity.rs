use super::*;
use crate::report::State;
use gpui_kit::component::progress::Progress;
impl Desk {
    pub(super) fn activity(&self, ix: usize, desk: Entity<Self>) -> impl IntoElement {
        let report = &self.report;
        let mut detail = v_flex()
            .gap_2()
            .text_size(px(12.))
            .text_color(rgb(DIM))
            .child(
                h_flex()
                    .gap_2()
                    .child(icon(I::Cpu, DIM, 14.))
                    .child(div().truncate().child(report.model.clone()))
                    .child(div().flex_1())
                    .when_some(report.context, |el, (used, total)| {
                        let percent = 100. * used as f32 / total as f32;
                        el.child(
                            div().w(px(80.)).child(
                                Progress::new("context")
                                    .small()
                                    .color(rgb(GREEN))
                                    .accessibility_label("上下文占用")
                                    .value(percent),
                            ),
                        )
                        .child(if used > 0 && percent < 0.1 {
                            format!("上下文  {used} / {total}  ·  <0.1%")
                        } else {
                            format!("上下文  {used} / {total}  ·  {percent:.1}%")
                        })
                    })
                    .when(report.context.is_none(), |el| el.child("上下文未报告")),
            )
            .when(report.verification_failed, |el| {
                el.child(
                    div()
                        .text_color(rgb(PEACH))
                        .child("未能核实服务端实际使用的模型或推理强度。已保留回复。"),
                )
            });
        if !report.steps.is_empty() {
            let failed = report
                .steps
                .iter()
                .filter(|s| s.state == State::Failed)
                .count();
            let running = report
                .steps
                .iter()
                .filter(|s| s.state == State::Running)
                .count();
            let mut summary = format!("工具调用  {}", report.steps.len());
            if report.omitted > 0 {
                summary = format!("最近 {} 次工具调用", report.steps.len());
            }
            if running > 0 {
                summary.push_str(&format!("  ·  {running} 进行中"))
            }
            if failed > 0 {
                summary.push_str(&format!("  ·  {failed} 失败"))
            }
            let expanded = self.expanded;
            detail = detail.child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("activity")
                            .small()
                            .ghost()
                            .icon(if expanded {
                                I::ChevronDown
                            } else {
                                I::ChevronRight
                            })
                            .label(summary)
                            .on_click(move |_, _, cx| {
                                desk.update(cx, |s, cx| {
                                    s.expanded = !s.expanded;
                                    s.transcript_list.remeasure_items(ix..ix + 1);
                                    cx.notify();
                                })
                            }),
                    )
                    .when(!expanded, |el| {
                        el.child(
                            div()
                                .truncate()
                                .child(report.steps.back().unwrap().label.clone()),
                        )
                    }),
            );
            if expanded {
                detail = detail.child(
                    v_flex()
                        .rounded_lg()
                        .bg(rgb(CARD))
                        .px_3()
                        .py_2()
                        .gap_1()
                        .children(report.steps.iter().enumerate().map(|(n, item)| {
                            let (status, color) = match item.state {
                                State::Running => ("进行中", PEACH),
                                State::Failed => ("失败或拒绝", 0xff9890),
                                State::Unconfirmed => ("结果未确认", DIM),
                                State::Done => ("已完成", GREEN),
                            };
                            h_flex()
                                .gap_3()
                                .child(format!("{:02}", n + 1))
                                .child(
                                    div()
                                        .truncate()
                                        .text_color(rgb(FG))
                                        .child(item.label.clone()),
                                )
                                .when_some(item.files, |el, n| el.child(format!("{n} 个文件")))
                                .child(div().flex_1())
                                .child(div().text_color(rgb(color)).child(status))
                        })),
                );
            }
        }
        detail
    }
}
