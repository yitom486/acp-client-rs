use super::*;
use crate::files::{Document, Entry, scan};
use gpui_kit::component::{
    input::{Editor, EditorState},
    list::ListItem,
    tree::{TreeItem, TreeState, tree},
};

pub(super) struct Project {
    root: PathBuf,
    writable: bool,
    tree: Entity<TreeState>,
    editor: Entity<EditorState>,
    file: Option<Document>,
    message: String,
    discard_armed: bool,
    scanning: bool,
}

fn nodes<'a>(
    items: &mut std::iter::Peekable<impl Iterator<Item = &'a Entry>>,
    depth: usize,
) -> Vec<TreeItem> {
    let mut result = vec![];
    while let Some(entry) = items.peek() {
        if entry.path.components().count() <= depth {
            break;
        }
        let e = items.next().unwrap();
        let mut item = TreeItem::new(
            e.path.to_string_lossy().into_owned(),
            e.path.file_name().unwrap().to_string_lossy().into_owned(),
        );
        if e.folder {
            item = item.folder(true).children(nodes(items, depth + 1));
        }
        result.push(item);
    }
    result.sort_by_key(|i| !i.is_folder());
    result
}

impl Project {
    pub fn open(root: PathBuf, writable: bool, cx: &mut App) {
        let options = window_options("ForgeDesk · 项目文件", cx);
        gpui_kit::open_window(options, cx, move |w, cx| {
            cx.new(|cx| {
                let weak = cx.weak_entity();
                w.on_window_should_close(cx, move |_, cx| {
                    weak.update(cx, |this: &mut Self, cx| {
                        if this.dirty(cx) {
                            this.message = "有未保存的编辑，请保存或放弃修改后再关闭。".into();
                            cx.notify();
                            false
                        } else {
                            true
                        }
                    })
                    .unwrap_or(true)
                });
                let mut project = Self {
                    root,
                    writable,
                    tree: cx.new(|cx| TreeState::new(cx)),
                    editor: cx.new(|cx| EditorState::new(w, cx)),
                    file: None,
                    message: String::new(),
                    scanning: false,
                    discard_armed: false,
                };
                project.refresh(cx);
                project
            })
        })
        .detach_and_log_err(cx);
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let path = self.root.clone();
        self.scanning = true;
        let job = cx.background_spawn(async move { scan(&path) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |s, cx| {
                s.scanning = false;
                match result {
                    Ok((entries, incomplete)) => {
                        let items = nodes(&mut entries.iter().peekable(), 0);
                        s.tree.update(cx, |tree, cx| tree.set_items(items, cx));
                        s.message = if incomplete {
                            "目录过深、文件过多或无法读取，仅列出部分文件。".into()
                        } else {
                            String::new()
                        };
                    }
                    Err(e) => s.message = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn dirty(&self, cx: &App) -> bool {
        self.file
            .as_ref()
            .is_some_and(|file| file.original.as_str() != self.editor.read(cx).value().as_ref())
    }
    fn load(&mut self, path: PathBuf, discard: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !discard && self.dirty(cx) {
            self.message = "请先保存或放弃当前修改。".into();
            cx.notify();
            return;
        }
        match Document::open(&self.root, &path) {
            Err(err) => self.message = err.to_string(),
            Ok(doc) => {
                let language = path.extension().and_then(|s| s.to_str()).unwrap_or("txt");
                self.editor = cx.new(|cx| {
                    EditorState::new(w, cx)
                        .language(language.to_owned())
                        .line_number(true)
                        .default_value(doc.original.clone())
                });
                cx.observe(&self.editor, |s, _, cx| {
                    if s.discard_armed {
                        s.discard_armed = false;
                    }
                    cx.notify()
                })
                .detach();
                self.file = Some(doc);
                self.message.clear();
                self.discard_armed = false;
            }
        }
        cx.notify();
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        if !self.writable || !self.dirty(cx) {
            return;
        }
        if let Some(file) = self.file.as_mut() {
            self.message = match file.save(&self.root, &self.editor.read(cx).value()) {
                Ok(()) => "已保存".into(),
                Err(e) => e.to_string(),
            };
            self.discard_armed = false;
            cx.notify();
        }
    }
}
impl Render for Project {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.weak_entity();
        let dirty = self.dirty(cx);
        let name = self
            .file
            .as_ref()
            .map(|d| d.path.display().to_string())
            .unwrap_or_else(|| "项目文件".into());
        let browser = tree(&self.tree, move |ix, entry, _, _, _| {
            let item = entry.item();
            let id = item.id.clone();
            let parent = owner.clone();
            let glyph = if entry.is_folder() {
                if entry.is_expanded() {
                    I::FolderOpen
                } else {
                    I::Folder
                }
            } else {
                I::FileText
            };
            ListItem::new(("path", ix))
                .child(
                    h_flex()
                        .pl(px(8. + entry.depth() as f32 * 14.))
                        .h(px(29.))
                        .gap_2()
                        .child(icon(
                            glyph,
                            if entry.is_folder() { PEACH } else { DIM },
                            15.,
                        ))
                        .child(div().truncate().child(item.label.clone())),
                )
                .when(!entry.is_folder(), |row| {
                    row.on_click(move |_, w, cx| {
                        let _ = parent
                            .update(cx, |s, cx| s.load(PathBuf::from(id.as_ref()), false, w, cx));
                    })
                })
        });
        h_flex()
            .size_full()
            .bg(rgb(INK))
            .text_color(rgb(FG))
            .text_size(px(14.))
            .capture_key_down(cx.listener(|s, e: &KeyDownEvent, w, cx| {
                let key = &e.keystroke;
                if key.key == "s" && (key.modifiers.control || key.modifiers.platform) {
                    cx.stop_propagation();
                    w.prevent_default();
                    s.save(cx)
                }
            }))
            .child(
                v_flex()
                    .h_full()
                    .w(px(260.))
                    .flex_shrink_0()
                    .bg(rgb(SIDE))
                    .p_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .h(px(40.))
                            .child(icon(I::FolderOpen, PEACH, 17.))
                            .child(
                                div().truncate().flex_1().child(
                                    self.root
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .into_owned(),
                                ),
                            )
                            .child(
                                Button::new("refresh")
                                    .small()
                                    .ghost()
                                    .disabled(self.scanning)
                                    .icon(I::RefreshCw)
                                    .tooltip("刷新目录")
                                    .on_click(cx.listener(|s, _, _, cx| s.refresh(cx))),
                            ),
                    )
                    .child(div().min_h_0().flex_1().child(browser)),
            )
            .child(
                v_flex()
                    .h_full()
                    .min_w_0()
                    .flex_1()
                    .child(
                        h_flex()
                            .w_full()
                            .h(px(56.))
                            .px_4()
                            .gap_2()
                            .border_b_1()
                            .border_color(rgb(LINE))
                            .child(div().truncate().flex_1().child(name))
                            .when(dirty, |el| {
                                el.child(div().text_color(rgb(PEACH)).child("未保存"))
                            })
                            .when(!self.writable, |el| el.child("只读"))
                            .when(self.file.is_some(), |el| {
                                el.child(
                                    Button::new("reload")
                                        .small()
                                        .ghost()
                                        .label(if self.discard_armed {
                                            "确认放弃修改"
                                        } else if dirty {
                                            "放弃修改"
                                        } else {
                                            "重新载入"
                                        })
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            if s.dirty(cx) && !s.discard_armed {
                                                s.discard_armed = true;
                                                cx.notify();
                                                return;
                                            }
                                            if let Some(file) = &s.file {
                                                s.load(file.path.clone(), true, w, cx);
                                            }
                                        })),
                                )
                            })
                            .when(self.writable, |el| {
                                el.child(
                                    Button::new("save")
                                        .small()
                                        .outline()
                                        .label("保存")
                                        .disabled(!dirty)
                                        .on_click(cx.listener(|s, _, _, cx| s.save(cx))),
                                )
                            }),
                    )
                    .child(div().flex_1().min_h_0().w_full().p_3().map(|el| {
                        if self.file.is_some() {
                            el.child(
                                Editor::new(&self.editor)
                                    .readonly(!self.writable)
                                    .h(relative(1.))
                                    .appearance(false)
                                    .aria_label("代码编辑器"),
                            )
                        } else {
                            el.child(
                                v_flex()
                                    .size_full()
                                    .items_center()
                                    .justify_center()
                                    .gap_3()
                                    .text_color(rgb(DIM))
                                    .child(icon(I::FileText, PEACH, 32.))
                                    .child(if self.scanning {
                                        "正在读取目录…"
                                    } else {
                                        "从左侧选择文件"
                                    }),
                            )
                        }
                    }))
                    .when(!self.message.is_empty(), |el| {
                        el.child(
                            div()
                                .p_3()
                                .text_color(rgb(PEACH))
                                .child(self.message.clone()),
                        )
                    }),
            )
    }
}
