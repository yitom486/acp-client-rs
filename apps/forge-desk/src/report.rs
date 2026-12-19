use acp_client::adapters::codex::{ToolActivity, ToolEvent, ToolInfo};
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub model: String,
    pub effort: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Done,
    Failed,
    Unconfirmed,
}

#[derive(Clone)]
pub struct Step {
    id: String,
    pub label: String,
    pub state: State,
    pub files: Option<usize>,
}

fn label(info: &ToolInfo) -> String {
    match info.kind.as_str() {
        "commandExecution" => "运行命令".into(),
        "fileChange" => "修改文件".into(),
        "webSearch" => "搜索资料".into(),
        "imageView" => "查看图片".into(),
        "imageGeneration" => "生成图片".into(),
        "collabAgentToolCall" => "协作任务".into(),
        "sleep" => "等待".into(),
        _ => {
            let parts = [info.server.as_deref(), info.tool.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            if parts.is_empty() {
                return "调用工具".into();
            }
            parts
                .join(" / ")
                .chars()
                .filter(|c| !c.is_control())
                .take(80)
                .collect()
        }
    }
}

#[derive(Clone, Default)]
pub struct Report {
    pub model: String,
    pub context: Option<(u64, u64)>,
    pub steps: VecDeque<Step>,
    pub omitted: usize,
    pub verification_failed: bool,
}
impl Report {
    pub fn record(&mut self, event: ToolEvent) {
        let (name, state, files) = match event.activity {
            ToolActivity::Started(info) => (label(&info), State::Running, None),
            ToolActivity::Completed(info) => {
                let state = match info.status.as_deref() {
                    Some("failed" | "declined" | "cancelled" | "canceled" | "interrupted") => {
                        State::Failed
                    }
                    Some("completed" | "success" | "succeeded") => State::Done,
                    _ => State::Unconfirmed,
                };
                (label(&info), state, None)
            }
            ToolActivity::PatchUpdated(n) => ("修改文件".into(), State::Running, Some(n)),
            _ => return,
        };
        if let Some(step) = self.steps.iter_mut().find(|s| s.id == event.item_id) {
            if files.is_some() {
                step.files = files;
            }
            if step.state == State::Running && state != State::Running {
                step.state = state;
                if name != "调用工具" {
                    step.label = name;
                }
            }
        } else {
            if self.steps.len() == 64 {
                self.steps.pop_front();
                self.omitted += 1;
            }
            self.steps.push_back(Step {
                id: event.item_id,
                label: name,
                state,
                files,
            });
        }
    }
    pub fn finish(&mut self) {
        for step in &mut self.steps {
            if step.state == State::Running {
                step.state = State::Unconfirmed;
            }
        }
    }
}
