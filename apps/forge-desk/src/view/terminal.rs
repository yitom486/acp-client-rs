use super::*;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    sync::mpsc::{SyncSender, sync_channel},
    thread,
};
use tokio::sync::mpsc::{Receiver, channel};

struct Shell {
    child: Box<dyn Child + Send + Sync>,
    _master: Box<dyn MasterPty + Send>,
    keys: SyncSender<Vec<u8>>,
}
impl Shell {
    fn start(root: &Path) -> anyhow::Result<(Self, Receiver<Vec<u8>>)> {
        let pair = native_pty_system().openpty(PtySize::default())?;
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.cwd(root);
        cmd.env("TERM", "xterm");
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let (out, rx) = channel(32);
        let (keys, input) = sync_channel::<Vec<u8>>(128);
        let shell = Self {
            child: pair.slave.spawn_command(cmd)?,
            _master: pair.master,
            keys,
        };
        drop(pair.slave);
        thread::Builder::new()
            .name("pty-output".into())
            .spawn(move || {
                let mut bytes = [0; 8192];
                loop {
                    match reader.read(&mut bytes) {
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if out.blocking_send(bytes[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })?;
        thread::Builder::new()
            .name("pty-input".into())
            .spawn(move || {
                for bytes in input {
                    if writer
                        .write_all(&bytes)
                        .and_then(|_| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok((shell, rx))
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
pub(super) struct Terminal {
    focus: FocusHandle,
    shell: Option<Shell>,
    parser: vt100::Parser,
    root: PathBuf,
    notice: String,
    output: Option<Task<()>>,
}
impl Terminal {
    pub fn open(root: PathBuf, cx: &mut App) {
        let options = window_options("ForgeDesk · 本机终端", cx);
        gpui_kit::open_window(options, cx, move |_, cx| {
            cx.new(|cx| Self {
                focus: cx.focus_handle(),
                shell: None,
                root,
                parser: vt100::Parser::default(),
                notice: String::new(),
                output: None,
            })
        })
        .detach_and_log_err(cx);
    }
    fn launch(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.shell.is_some() {
            return;
        }
        self.notice.clear();
        match Shell::start(&self.root) {
            Ok((shell, mut rx)) => {
                self.parser = vt100::Parser::new(
                    vt100::Parser::DEFAULT_ROWS,
                    vt100::Parser::DEFAULT_COLS,
                    2000,
                );
                self.shell = Some(shell);
                self.focus.focus(w, cx);
                self.output = Some(cx.spawn(async move |this, cx| {
                    while let Some(chunk) = rx.recv().await {
                        if this
                            .update(cx, |s, cx| {
                                s.parser.process(&chunk);
                                for _ in 0..12 {
                                    let Ok(extra) = rx.try_recv() else { break };
                                    s.parser.process(&extra);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                    }
                    let _ = this.update(cx, |s, cx| {
                        s.shell = None;
                        s.notice = "终端连接已结束".into();
                        cx.notify();
                    });
                }));
            }
            Err(e) => self.notice = format!("无法启动终端 · {e}"),
        }
        cx.notify();
    }
    fn send(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if let Some(shell) = &self.shell {
            self.parser.screen_mut().set_scrollback(0);
            self.notice = if shell.keys.try_send(bytes).is_err() {
                "终端暂时无法接收输入".into()
            } else {
                String::new()
            };
            cx.notify();
        }
    }
    fn input(&mut self, e: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if self.shell.is_none() {
            return;
        }
        let k = &e.keystroke;
        let key = k.key.as_str();
        let mods = k.modifiers;
        let bytes = if key == "v" && (mods.platform || (mods.control && mods.shift)) {
            let Some(s) = cx.read_from_clipboard().and_then(|v| v.text()) else {
                return;
            };
            if s.len() > 4096 || s.chars().any(char::is_control) {
                self.notice = "仅支持粘贴 4 KiB 以内的单行纯文本".into();
                cx.notify();
                return;
            }
            s.into_bytes()
        } else if mods.platform {
            return;
        } else if mods.control && key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() {
            vec![key.as_bytes()[0] & 31]
        } else {
            match key {
                "enter" => "\r",
                "backspace" => "\x7f",
                "tab" => "\t",
                "escape" => "\x1b",
                "space" => " ",
                "up" => "\x1b[A",
                "down" => "\x1b[B",
                "left" => "\x1b[D",
                "right" => "\x1b[C",
                "home" => "\x1b[H",
                "end" => "\x1b[F",
                "delete" => "\x1b[3~",
                "pageup" | "pagedown" => {
                    let offset = self.parser.screen().scrollback();
                    self.parser.screen_mut().set_scrollback(if key == "pageup" {
                        offset + 20
                    } else {
                        offset.saturating_sub(20)
                    });
                    cx.notify();
                    return;
                }
                _ => match k.key_char.as_deref() {
                    Some(ch) => ch,
                    None if key.chars().count() == 1 => key,
                    _ => return,
                },
            }
            .as_bytes()
            .to_vec()
        };
        w.prevent_default();
        cx.stop_propagation();
        self.send(bytes, cx);
    }
}
impl Render for Terminal {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.shell.is_some();
        let screen = self.parser.screen();
        let (y, x) = screen.cursor_position();
        v_flex().size_full().bg(rgb(SIDE)).text_color(rgb(FG)).p_5().gap_3()
            .track_focus(&self.focus).on_key_down(cx.listener(Self::input))
            .child(h_flex().gap_2().child(icon(I::SquareTerminal,PEACH,19.))
                .child(div().flex_1().truncate().child(self.root.display().to_string()))
                .when(live,|el|el.child(Button::new("interrupt").outline().label("中断 Ctrl+C")
                    .on_click(cx.listener(|s,_,w,cx|{s.send(vec![3],cx);s.focus.focus(w,cx);})))
                    .child(Button::new("quit-shell").outline().label("结束终端").on_click(cx.listener(|s,_,_,cx|{
                        s.output=None;s.shell=None;s.notice="已结束终端".into();cx.notify();
                    }))))
                .when(!live,|el|el.child(Button::new("launch").outline().icon(I::Play).label("启动本机 Shell")
                    .on_click(cx.listener(|s,_,w,cx|s.launch(w,cx))))))
            .child(div().text_color(rgb(PEACH)).text_size(px(13.)).child("本机账户权限 · 终端不受 Codex 沙箱限制。请只在受信任的目录中运行命令。"))
            .child(v_flex().flex_1().min_h_0().bg(rgb(INK)).rounded_lg().p_3()
                .on_mouse_down(MouseButton::Left,cx.listener(|s,_,w,cx|s.focus.focus(w,cx)))
                .font_family(if cfg!(target_os="windows"){"Consolas"}else if cfg!(target_os="macos"){"Menlo"}else{"DejaVu Sans Mono"})
                .text_size(px(14.)).line_height(px(19.))
                .children(screen.rows(0,80).enumerate().map(|(row,text)|{
                    let cursor=live&&!screen.hide_cursor()&&screen.scrollback()==0&&row==y as usize;
                    div().h(px(19.)).flex_shrink_0().whitespace_nowrap().relative().child(text)
                        .when(cursor,|el|el.child(div().absolute().left(px(x as f32*8.43)).bottom_0().h(px(2.)).w(px(8.)).bg(rgb(PEACH))))
                })))
            .child(div().text_size(px(12.)).text_color(rgb(DIM)).child(if self.notice.is_empty(){
                format!("80 × 24   ·   Page Up / Page Down 浏览历史   ·   回滚 {} 行   ·   Ctrl+Shift+V 粘贴",screen.scrollback())
            }else{self.notice.clone()}))
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, Shell, thread};
    #[test]
    fn interactive_shell_accepts_input_and_is_reaped() {
        let tmp = tempfile::tempdir().unwrap();
        let (shell, mut output) = Shell::start(tmp.path()).unwrap();
        let command = if cfg!(windows) {
            "echo FORGE_CHECK > shell-check.txt\r"
        } else {
            "printf FORGE_CHECK > shell-check.txt\r"
        };
        shell.keys.send(command.as_bytes().to_vec()).unwrap();
        let start = std::time::Instant::now();
        loop {
            while output.try_recv().is_ok() {}
            if std::fs::read_to_string(tmp.path().join("shell-check.txt"))
                .is_ok_and(|s| s.contains("FORGE_CHECK"))
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "no shell output file"
            );
            thread::sleep(Duration::from_millis(25));
        }
        drop(shell);
        while !output.is_closed() {
            while output.try_recv().is_ok() {}
            assert!(
                start.elapsed() < Duration::from_secs(12),
                "terminal did not shut down"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}
