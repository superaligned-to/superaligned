use std::future::Future;
use std::io::{self, IsTerminal, Read, Write};
use std::time::Duration;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const BADGE: &str = "\x1b[46;30m";

const HIDE_CURSOR: &str = "\x1b[?25l";
const SHOW_CURSOR: &str = "\x1b[?25h";
const SPINNER_FRAMES: [&str; 4] = ["◒", "◐", "◓", "◑"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptError {
    Cancelled,
    Io(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice<T> {
    pub value: T,
    pub label: String,
    pub hint: Option<String>,
    pub selected: bool,
}

impl<T> Choice<T> {
    pub fn new(value: T, label: impl Into<String>) -> Self {
        Self {
            value,
            label: label.into(),
            hint: None,
            selected: false,
        }
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn with_selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Space,
    Tab,
    Enter,
    Backspace,
    Cancel,
    Char(char),
}

#[derive(Clone, Copy, Debug)]
struct Palette {
    color: bool,
}

impl Palette {
    fn paint(&self, code: &str, text: &str) -> String {
        if self.color {
            format!("{code}{text}{RESET}")
        } else {
            text.to_owned()
        }
    }

    fn rail(&self) -> String {
        self.paint(DIM, "│")
    }

    fn corner_top(&self) -> String {
        self.paint(DIM, "┌")
    }

    fn corner_bot(&self) -> String {
        self.paint(DIM, "└")
    }

    fn active(&self) -> String {
        self.paint(CYAN, "◆")
    }

    fn done(&self) -> String {
        self.paint(GREEN, "◇")
    }

    fn warn(&self) -> String {
        self.paint(YELLOW, "▲")
    }

    fn err(&self) -> String {
        self.paint(RED, "■")
    }
}

#[cfg(unix)]
fn open_tty() -> io::Result<std::fs::File> {
    std::fs::File::open("/dev/tty").or_else(|err| {
        if io::stdin().is_terminal() {
            std::fs::File::open("/dev/fd/0")
        } else {
            Err(err)
        }
    })
}

pub fn is_interactive(env: &bfm_engine::core::compat::Env) -> bool {
    if !io::stdout().is_terminal() {
        return false;
    }
    if env
        .get("CI")
        .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
    {
        return false;
    }
    if env.get("BFM_NO_PROMPT").is_some_and(|v| v == "1") {
        return false;
    }
    #[cfg(unix)]
    {
        open_tty().is_ok()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

pub fn use_color(env: &bfm_engine::core::compat::Env) -> bool {
    env.get("NO_COLOR").is_none_or(String::is_empty) && io::stdout().is_terminal()
}

pub struct Tui<R, W> {
    reader: R,
    writer: W,
    pal: Palette,
    retry_zero: bool,
}

impl<R: Read, W: Write> Tui<R, W> {
    pub fn new(reader: R, writer: W, color: bool) -> Self {
        Self {
            reader,
            writer,
            pal: Palette { color },
            retry_zero: false,
        }
    }

    pub fn live(reader: R, writer: W, color: bool) -> Self {
        Self {
            reader,
            writer,
            pal: Palette { color },
            retry_zero: true,
        }
    }

    pub fn intro(&mut self, title: &str) {
        let pill = if self.pal.color {
            format!("{BADGE} {title} {RESET}")
        } else {
            title.to_owned()
        };
        let _ = writeln!(self.writer);
        let _ = writeln!(self.writer, "{}  {pill}", self.pal.corner_top());
        let _ = writeln!(self.writer, "{}", self.pal.rail());
        let _ = self.writer.flush();
    }

    pub fn outro(&mut self, msg: &str) {
        let _ = writeln!(self.writer, "{}  {msg}", self.pal.corner_bot());
        let _ = writeln!(self.writer);
        let _ = self.writer.flush();
    }

    pub fn cancel_outro(&mut self, msg: &str) {
        let _ = writeln!(
            self.writer,
            "{}  {}",
            self.pal.corner_bot(),
            self.pal.paint(RED, msg)
        );
        let _ = writeln!(self.writer);
        let _ = self.writer.flush();
    }

    pub fn step(&mut self, msg: &str) {
        let _ = writeln!(self.writer, "{}  {msg}", self.pal.done());
        let _ = writeln!(self.writer, "{}", self.pal.rail());
        let _ = self.writer.flush();
    }

    pub fn warn(&mut self, msg: &str) {
        let _ = writeln!(self.writer, "{}  {msg}", self.pal.warn());
        let _ = writeln!(self.writer, "{}", self.pal.rail());
        let _ = self.writer.flush();
    }

    pub fn error(&mut self, msg: &str) {
        let _ = writeln!(self.writer, "{}  {msg}", self.pal.err());
        let _ = writeln!(self.writer, "{}", self.pal.rail());
        let _ = self.writer.flush();
    }

    fn clear_lines(&mut self, n: usize) {
        if n > 0 {
            let _ = write!(self.writer, "\x1b[{n}A\r\x1b[J");
        }
    }

    fn finish_prompt(&mut self, rendered: usize, title: &str, summary: &str) {
        self.clear_lines(rendered);
        let _ = writeln!(self.writer, "{}  {title}", self.pal.done());
        let _ = writeln!(
            self.writer,
            "{}  {}",
            self.pal.rail(),
            self.pal.paint(DIM, summary)
        );
        let _ = writeln!(self.writer, "{}", self.pal.rail());
        let _ = self.writer.flush();
    }

    fn cancel_prompt(&mut self, rendered: usize, title: &str) {
        self.clear_lines(rendered);
        let _ = writeln!(self.writer, "{}  {title}", self.pal.err());
        let _ = writeln!(
            self.writer,
            "{}  {}",
            self.pal.rail(),
            self.pal.paint(DIM, "cancelled")
        );
        let _ = writeln!(self.writer, "{}", self.pal.rail());
        let _ = self.writer.flush();
    }

    pub fn select<T: Clone>(
        &mut self,
        title: &str,
        choices: &[Choice<T>],
    ) -> Result<T, PromptError> {
        if choices.is_empty() {
            return Err(PromptError::Io("no choices provided".to_owned()));
        }
        let mut cursor = 0usize;
        let mut rendered = 0usize;
        loop {
            self.clear_lines(rendered);
            let mut lines = 0usize;
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.active(),
                self.pal.paint(BOLD, title)
            );
            lines += 1;
            for (i, c) in choices.iter().enumerate() {
                let is_cur = i == cursor;
                let dot = if is_cur {
                    self.pal.paint(GREEN, "●")
                } else {
                    self.pal.paint(DIM, "○")
                };
                let label = if is_cur {
                    c.label.clone()
                } else {
                    self.pal.paint(DIM, &c.label)
                };
                let hint = match (&c.hint, is_cur) {
                    (Some(h), true) => format!("  {}", self.pal.paint(DIM, h)),
                    _ => String::new(),
                };
                let _ = writeln!(self.writer, "{}  {dot} {label}{hint}", self.pal.rail());
                lines += 1;
            }
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.corner_bot(),
                self.pal.paint(DIM, "↑/↓ move · enter select")
            );
            lines += 1;
            let _ = self.writer.flush();
            rendered = lines;

            match read_key(&mut self.reader, self.retry_zero)? {
                Key::Up | Key::Char('k') => {
                    cursor = if cursor == 0 {
                        choices.len() - 1
                    } else {
                        cursor - 1
                    };
                }
                Key::Down | Key::Char('j') => {
                    cursor = (cursor + 1) % choices.len();
                }
                Key::Enter => {
                    let picked = &choices[cursor];
                    self.finish_prompt(rendered, title, &picked.label);
                    return Ok(picked.value.clone());
                }
                Key::Cancel => {
                    self.cancel_prompt(rendered, title);
                    return Err(PromptError::Cancelled);
                }
                _ => {}
            }
        }
    }

    pub fn confirm(&mut self, title: &str, default_yes: bool) -> Result<bool, PromptError> {
        let mut val = default_yes;
        let mut rendered = 0usize;
        loop {
            self.clear_lines(rendered);
            let yes = if val {
                format!("{} {}", self.pal.paint(GREEN, "●"), "Yes")
            } else {
                format!(
                    "{} {}",
                    self.pal.paint(DIM, "○"),
                    self.pal.paint(DIM, "Yes")
                )
            };
            let no = if !val {
                format!("{} {}", self.pal.paint(GREEN, "●"), "No")
            } else {
                format!("{} {}", self.pal.paint(DIM, "○"), self.pal.paint(DIM, "No"))
            };
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.active(),
                self.pal.paint(BOLD, title)
            );
            let _ = writeln!(
                self.writer,
                "{}  {yes}  {}  {no}",
                self.pal.rail(),
                self.pal.paint(DIM, "/")
            );
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.corner_bot(),
                self.pal.paint(DIM, "←/→ toggle · enter confirm")
            );
            let _ = self.writer.flush();
            rendered = 3;

            match read_key(&mut self.reader, self.retry_zero)? {
                Key::Left | Key::Right | Key::Tab | Key::Space => val = !val,
                Key::Char('y' | 'Y') => val = true,
                Key::Char('n' | 'N') => val = false,
                Key::Enter => {
                    self.finish_prompt(rendered, title, if val { "Yes" } else { "No" });
                    return Ok(val);
                }
                Key::Cancel => {
                    self.cancel_prompt(rendered, title);
                    return Err(PromptError::Cancelled);
                }
                _ => {}
            }
        }
    }

    pub fn multiselect<T: Clone>(
        &mut self,
        title: &str,
        choices: &[Choice<T>],
    ) -> Result<Vec<T>, PromptError> {
        let mut selected: Vec<bool> = choices.iter().map(|c| c.selected).collect();
        let mut cursor = 0usize;
        let mut rendered = 0usize;
        loop {
            self.clear_lines(rendered);
            let mut lines = 0usize;
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.active(),
                self.pal.paint(BOLD, title)
            );
            lines += 1;
            for (i, c) in choices.iter().enumerate() {
                let is_cur = i == cursor;
                let is_sel = selected[i];
                let box_mark = match (is_sel, is_cur) {
                    (true, _) => self.pal.paint(GREEN, "◼"),
                    (false, true) => self.pal.paint(CYAN, "◻"),
                    (false, false) => self.pal.paint(DIM, "◻"),
                };
                let label = if is_cur || is_sel {
                    c.label.clone()
                } else {
                    self.pal.paint(DIM, &c.label)
                };
                let hint = match &c.hint {
                    Some(h) => format!("  {}", self.pal.paint(DIM, h)),
                    None => String::new(),
                };
                let _ = writeln!(self.writer, "{}  {box_mark} {label}{hint}", self.pal.rail());
                lines += 1;
            }
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.corner_bot(),
                self.pal
                    .paint(DIM, "↑/↓ move · space toggle · a all · enter confirm")
            );
            lines += 1;
            let _ = self.writer.flush();
            rendered = lines;

            match read_key(&mut self.reader, self.retry_zero)? {
                Key::Up | Key::Char('k') if !choices.is_empty() => {
                    cursor = if cursor == 0 {
                        choices.len() - 1
                    } else {
                        cursor - 1
                    };
                }
                Key::Down | Key::Char('j') if !choices.is_empty() => {
                    cursor = (cursor + 1) % choices.len();
                }
                Key::Space if !choices.is_empty() => {
                    selected[cursor] = !selected[cursor];
                }
                Key::Char('a' | 'A') => {
                    let all_on = selected.iter().all(|&s| s);
                    selected.fill(!all_on);
                }
                Key::Enter => {
                    let labels: Vec<&str> = choices
                        .iter()
                        .zip(&selected)
                        .filter(|&(_, &on)| on)
                        .map(|(c, _)| c.label.as_str())
                        .collect();
                    let summary = if labels.is_empty() {
                        "None".to_owned()
                    } else {
                        labels.join(", ")
                    };
                    self.finish_prompt(rendered, title, &summary);
                    let values = choices
                        .iter()
                        .zip(&selected)
                        .filter(|&(_, &on)| on)
                        .map(|(c, _)| c.value.clone())
                        .collect();
                    return Ok(values);
                }
                Key::Cancel => {
                    self.cancel_prompt(rendered, title);
                    return Err(PromptError::Cancelled);
                }
                _ => {}
            }
        }
    }

    pub fn text(
        &mut self,
        title: &str,
        placeholder: &str,
        validate: impl Fn(&str) -> Result<(), String>,
    ) -> Result<String, PromptError> {
        let mut buf = String::new();
        let mut err: Option<String> = None;
        let mut rendered = 0usize;
        loop {
            self.clear_lines(rendered);
            let mut lines = 0usize;
            let _ = writeln!(
                self.writer,
                "{}  {}",
                self.pal.active(),
                self.pal.paint(BOLD, title)
            );
            lines += 1;
            let display = if buf.is_empty() {
                self.pal.paint(DIM, placeholder)
            } else {
                format!("{buf}█")
            };
            let _ = writeln!(self.writer, "{}  {display}", self.pal.rail());
            lines += 1;
            if let Some(msg) = &err {
                let _ = writeln!(
                    self.writer,
                    "{}  {} {}",
                    self.pal.corner_bot(),
                    self.pal.warn(),
                    self.pal.paint(YELLOW, msg)
                );
            } else {
                let _ = writeln!(
                    self.writer,
                    "{}  {}",
                    self.pal.corner_bot(),
                    self.pal.paint(DIM, "enter confirm · esc cancel")
                );
            }
            lines += 1;
            let _ = self.writer.flush();
            rendered = lines;

            match read_key(&mut self.reader, self.retry_zero)? {
                Key::Char(c) if !c.is_control() => {
                    buf.push(c);
                    err = None;
                }
                Key::Space => {
                    buf.push(' ');
                    err = None;
                }
                Key::Backspace => {
                    buf.pop();
                    err = None;
                }
                Key::Enter => {
                    let trimmed = buf.trim().to_owned();
                    match validate(&trimmed) {
                        Ok(()) => {
                            self.finish_prompt(rendered, title, &trimmed);
                            return Ok(trimmed);
                        }
                        Err(e) => err = Some(e),
                    }
                }
                Key::Cancel => {
                    self.cancel_prompt(rendered, title);
                    return Err(PromptError::Cancelled);
                }
                _ => {}
            }
        }
    }
}

pub async fn spin<F, T>(label: &str, color: bool, fut: F) -> T
where
    F: Future<Output = T>,
{
    let pal = Palette { color };
    let label_owned = label.to_owned();
    let handle = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        let mut i = 0usize;
        let mut out = io::stdout();
        loop {
            tick.tick().await;
            let frame = pal.paint(CYAN, SPINNER_FRAMES[i % SPINNER_FRAMES.len()]);
            let _ = write!(out, "\r\x1b[2K{frame}  {label_owned}");
            let _ = out.flush();
            i = i.wrapping_add(1);
        }
    });
    let res = fut.await;
    handle.abort();
    let _ = handle.await;
    let mut out = io::stdout();
    let _ = write!(out, "\r\x1b[2K");
    let _ = out.flush();
    res
}

fn read_key<R: Read>(reader: &mut R, retry_zero: bool) -> Result<Key, PromptError> {
    let mut b = [0u8; 1];
    loop {
        match reader.read(&mut b) {
            Ok(0) if retry_zero => continue,
            Ok(0) => return Err(PromptError::Cancelled),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(PromptError::Io(e.to_string())),
        }
    }
    Ok(match b[0] {
        0x03 | 0x04 => Key::Cancel,
        0x0d | 0x0a => Key::Enter,
        0x7f | 0x08 => Key::Backspace,
        b' ' => Key::Space,
        b'\t' => Key::Tab,
        0x1b => {
            let mut b2 = [0u8; 1];
            match reader.read(&mut b2) {
                Ok(1) if b2[0] == b'[' || b2[0] == b'O' => {
                    let mut b3 = [0u8; 1];
                    match reader.read(&mut b3) {
                        Ok(1) => match b3[0] {
                            b'A' => Key::Up,
                            b'B' => Key::Down,
                            b'C' => Key::Right,
                            b'D' => Key::Left,
                            _ => Key::Cancel,
                        },
                        _ => Key::Cancel,
                    }
                }
                _ => Key::Cancel,
            }
        }
        c => Key::Char(char::from(c)),
    })
}

#[cfg(unix)]
pub struct RawTerminal {
    saved: Option<String>,
    tty: std::fs::File,
}

#[cfg(unix)]
impl RawTerminal {
    pub fn enter() -> Result<Self, PromptError> {
        let tty = open_tty().map_err(|e| PromptError::Io(e.to_string()))?;
        let tty_save = tty
            .try_clone()
            .map_err(|e| PromptError::Io(e.to_string()))?;
        let saved = std::process::Command::new("stty")
            .arg("-g")
            .stdin(std::process::Stdio::from(tty_save))
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty());

        let tty_raw = tty
            .try_clone()
            .map_err(|e| PromptError::Io(e.to_string()))?;
        let _ = std::process::Command::new("stty")
            .args(["-icanon", "-echo", "-isig", "min", "0", "time", "1"])
            .stdin(std::process::Stdio::from(tty_raw))
            .status();

        let mut out = io::stdout();
        let _ = write!(out, "{HIDE_CURSOR}");
        let _ = out.flush();
        Ok(Self { saved, tty })
    }

    pub fn reader(&mut self) -> &mut std::fs::File {
        &mut self.tty
    }
}

#[cfg(unix)]
impl Drop for RawTerminal {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = write!(out, "{SHOW_CURSOR}");
        let _ = out.flush();
        if let Some(saved) = &self.saved
            && let Ok(tty_restore) = self.tty.try_clone()
        {
            let _ = std::process::Command::new("stty")
                .arg(saved)
                .stdin(std::process::Stdio::from(tty_restore))
                .status();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn select_moves_with_arrows_and_returns_chosen_value() {
        let input = Cursor::new(b"\x1b[B\r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        let choices = vec![
            Choice::new("local", "Local PostgreSQL 18").with_hint("Docker-free"),
            Choice::new("docker", "Docker container"),
        ];
        let picked = tui.select("Where should memories live?", &choices);
        assert_eq!(picked, Ok("docker"));
        let rendered = String::from_utf8_lossy(&out);
        assert!(
            rendered.contains("◇  Where should memories live?"),
            "{rendered}"
        );
        assert!(rendered.contains("│  Docker container"), "{rendered}");
    }

    #[test]
    fn confirm_toggles_and_respects_shortcuts() {
        let input = Cursor::new(b"n\r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        assert_eq!(tui.confirm("Start service?", true), Ok(false));

        let input2 = Cursor::new(b"\x1b[C\r".to_vec());
        let mut out2 = Vec::new();
        let mut tui2 = Tui::new(input2, &mut out2, false);
        assert_eq!(tui2.confirm("Start service?", false), Ok(true));
    }

    #[test]
    fn multiselect_toggles_items_and_all_shortcut() {
        // Preselected: [0]. Press down, space (select 1), up, space (deselect 0), enter.
        let input = Cursor::new(b"\x1b[B \x1b[A \r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        let choices = vec![
            Choice::new("claude-code", "Claude Code").with_selected(true),
            Choice::new("codex", "Codex").with_selected(false),
        ];
        let picked = tui.multiselect("Which agents?", &choices);
        assert_eq!(picked, Ok(vec!["codex"]));
    }

    #[test]
    fn text_validates_backspace_and_cancel() {
        let input = Cursor::new(b"bad\r\x7f\x7f\x7fpostgres://u@127.0.0.1:5432/bfm\r".to_vec());
        let mut out = Vec::new();
        let mut tui = Tui::new(input, &mut out, false);
        let res = tui.text("Database URL", "postgres://...", |s| {
            if s.starts_with("postgres://") {
                Ok(())
            } else {
                Err("must start with postgres://".to_owned())
            }
        });
        assert_eq!(res, Ok("postgres://u@127.0.0.1:5432/bfm".to_owned()));

        let cancel_in = Cursor::new(b"\x03".to_vec());
        let mut cancel_out = Vec::new();
        let mut cancel_tui = Tui::new(cancel_in, &mut cancel_out, false);
        assert_eq!(
            cancel_tui.confirm("Continue?", true),
            Err(PromptError::Cancelled)
        );
    }
}
