//! 终端输入读取与 VT 输入解析。
//!
//! Unix 终端下 crossterm 直接解析 stdin 的 VT 字节流；Windows 下 crossterm 的
//! 后端读的是 `ReadConsoleInputW` 的 `KEY_EVENT`/`MOUSE_EVENT` 记录，既不会产生
//! `Event::Paste`（bracketed paste 被 ConPTY 拆成逐字符 + 回车键的按键流），
//! 滚轮也依赖另一套 Win32 鼠标模式。这里在 Windows 上打开
//! `ENABLE_VIRTUAL_TERMINAL_INPUT`，直接读控制台字符流并解析成与 Unix 后端一致的
//! `crossterm::event::Event`（含 bracketed paste、SGR 鼠标滚轮、focus 与尺寸变化）。
#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::VecDeque;
use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

/// 裸 ESC 超过这个时间没有后续字节就当作 Esc 键。
const ESC_FLUSH_DELAY: Duration = Duration::from_millis(30);
/// 窗口尺寸轮询间隔（VT 输入模式下读不到 conhost 的 WindowBufferSize 记录）。
const RESIZE_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// bracketed paste 结束序列。
const PASTE_END: &str = "\x1b[201~";

/// 进入 TUI：开启 VT 输入模式，鼠标捕获时同时打开控制台鼠标输入。
pub(crate) fn enter(mouse_capture: bool) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        windows_impl::enter(mouse_capture)
    }
    #[cfg(not(windows))]
    {
        let _ = mouse_capture;
        Ok(())
    }
}

/// 恢复进入 TUI 之前的控制台输入模式。
pub(crate) fn leave() {
    #[cfg(windows)]
    {
        windows_impl::leave();
    }
}

/// panic 兜底：尽力恢复控制台输入模式。
pub(crate) fn force_leave() {
    #[cfg(windows)]
    {
        windows_impl::leave();
    }
}

/// 非阻塞读取一个终端事件。
pub(crate) fn read_ready_event() -> std::io::Result<Option<Event>> {
    #[cfg(windows)]
    {
        windows_impl::read_ready_event()
    }
    #[cfg(not(windows))]
    {
        if crossterm::event::poll(Duration::ZERO)? {
            crossterm::event::read().map(Some)
        } else {
            Ok(None)
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    #[default]
    Ground,
    Esc,
    Csi,
    Ss3,
    Paste,
    X10Mouse,
    StringIgnore,
    StringIgnoreEsc,
}

/// 把 VT 输入字符流解析成 crossterm 事件。跨平台纯逻辑，便于单测。
#[derive(Debug, Default)]
struct VtInputParser {
    state: ParseState,
    seq: String,
    paste: String,
    events: VecDeque<Event>,
}

impl VtInputParser {
    fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            self.push_char(ch);
        }
    }

    fn pop_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    fn clear(&mut self) {
        self.state = ParseState::Ground;
        self.seq.clear();
        self.paste.clear();
        self.events.clear();
    }

    fn is_ground(&self) -> bool {
        self.state == ParseState::Ground
    }

    fn has_pending_escape(&self) -> bool {
        matches!(
            self.state,
            ParseState::Esc | ParseState::Csi | ParseState::Ss3
        )
    }

    /// 超时仍没有后续字符：把挂起的 ESC 收口成 Esc 键。
    fn flush_pending_escape(&mut self) {
        if !self.has_pending_escape() {
            return;
        }
        self.state = ParseState::Ground;
        self.seq.clear();
        self.push_key(KeyCode::Esc, KeyModifiers::NONE);
    }

    fn push_paste(&mut self, text: String) {
        self.events.push_back(Event::Paste(text));
    }

    fn push_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.events
            .push_back(Event::Key(KeyEvent::new(code, modifiers)));
    }

    fn push_char(&mut self, ch: char) {
        match self.state {
            ParseState::Paste => {
                self.paste.push(ch);
                if self.paste.ends_with(PASTE_END) {
                    let mut content = std::mem::take(&mut self.paste);
                    content.truncate(content.len() - PASTE_END.len());
                    self.events.push_back(Event::Paste(content));
                    self.state = ParseState::Ground;
                }
            }
            ParseState::X10Mouse => {
                self.seq.push(ch);
                if self.seq.chars().count() >= 3 {
                    let seq = std::mem::take(&mut self.seq);
                    self.state = ParseState::Ground;
                    if let Some(event) = decode_x10_mouse(&seq) {
                        self.events.push_back(event);
                    }
                }
            }
            ParseState::Ground => self.ground(ch),
            ParseState::Esc => self.after_esc(ch),
            ParseState::Csi => self.push_csi(ch),
            ParseState::Ss3 => {
                self.state = ParseState::Ground;
                self.dispatch_ss3(ch);
            }
            ParseState::StringIgnore => {
                if ch == '\x07' {
                    self.state = ParseState::Ground;
                } else if ch == '\x1b' {
                    self.state = ParseState::StringIgnoreEsc;
                }
            }
            ParseState::StringIgnoreEsc => {
                if ch == '\\' || ch == '\x07' {
                    self.state = ParseState::Ground;
                } else if ch != '\x1b' {
                    self.state = ParseState::StringIgnore;
                }
            }
        }
    }

    fn ground(&mut self, ch: char) {
        match ch {
            '\x1b' => {
                self.state = ParseState::Esc;
                self.seq.clear();
            }
            '\r' => self.push_key(KeyCode::Enter, KeyModifiers::NONE),
            '\n' => self.push_key(KeyCode::Char('j'), KeyModifiers::CONTROL),
            '\t' => self.push_key(KeyCode::Tab, KeyModifiers::NONE),
            '\x7f' => self.push_key(KeyCode::Backspace, KeyModifiers::NONE),
            '\0' => self.push_key(KeyCode::Char(' '), KeyModifiers::CONTROL),
            '\x01'..='\x1a' => {
                let letter = (b'a' + (ch as u8 - 1)) as char;
                self.push_key(KeyCode::Char(letter), KeyModifiers::CONTROL);
            }
            '\x1c'..='\x1f' => {
                let digit = (b'4' + (ch as u8 - 0x1c)) as char;
                self.push_key(KeyCode::Char(digit), KeyModifiers::CONTROL);
            }
            other => {
                let modifiers = if other.is_uppercase() {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                };
                self.push_key(KeyCode::Char(other), modifiers);
            }
        }
    }

    fn after_esc(&mut self, ch: char) {
        match ch {
            '[' => {
                self.state = ParseState::Csi;
                self.seq.clear();
            }
            'O' => {
                self.state = ParseState::Ss3;
                self.seq.clear();
            }
            ']' | 'P' | '^' | '_' | 'X' => {
                self.state = ParseState::StringIgnore;
                self.seq.clear();
            }
            '\x1b' => {
                // ESC ESC：先发出一个 Esc，再继续等第二个 ESC 的后续。
                self.push_key(KeyCode::Esc, KeyModifiers::NONE);
            }
            other => {
                self.state = ParseState::Ground;
                let before = self.events.len();
                self.ground(other);
                for event in self.events.iter_mut().skip(before) {
                    if let Event::Key(key) = event {
                        key.modifiers |= KeyModifiers::ALT;
                    }
                }
            }
        }
    }

    fn push_csi(&mut self, ch: char) {
        let code = ch as u32;
        if (0x40..=0x7e).contains(&code) {
            let params = std::mem::take(&mut self.seq);
            self.state = ParseState::Ground;
            self.dispatch_csi(&params, ch);
        } else if (0x20..=0x3f).contains(&code) {
            self.seq.push(ch);
        } else if ch == '\x1b' {
            self.state = ParseState::Esc;
            self.seq.clear();
        } else if code < 0x20 {
            self.state = ParseState::Ground;
            self.seq.clear();
            self.ground(ch);
        } else {
            self.state = ParseState::Ground;
            self.seq.clear();
        }
    }

    fn dispatch_csi(&mut self, params: &str, final_byte: char) {
        if final_byte == 'M' && params.is_empty() {
            self.state = ParseState::X10Mouse;
            self.seq.clear();
            return;
        }
        if let Some(rest) = params.strip_prefix('<') {
            if final_byte == 'M' || final_byte == 'm' {
                self.dispatch_sgr_mouse(rest, final_byte == 'm');
            }
            return;
        }
        if params.starts_with('?') || params.starts_with('>') || params.starts_with('=') {
            return;
        }
        match final_byte {
            '~' => self.dispatch_tilde(params),
            'A' => self.push_named(KeyCode::Up, params),
            'B' => self.push_named(KeyCode::Down, params),
            'C' => self.push_named(KeyCode::Right, params),
            'D' => self.push_named(KeyCode::Left, params),
            'H' => self.push_named(KeyCode::Home, params),
            'F' => self.push_named(KeyCode::End, params),
            'P' => self.push_named(KeyCode::F(1), params),
            'Q' => self.push_named(KeyCode::F(2), params),
            'R' => {
                // `CSI row;col R` 是光标位置回报；只有空参数或 F3 形态才当按键。
                if params.is_empty() || params.split(';').next() == Some("1") {
                    self.push_named(KeyCode::F(3), params);
                }
            }
            'S' => self.push_named(KeyCode::F(4), params),
            'Z' => self.push_key(KeyCode::BackTab, KeyModifiers::SHIFT),
            'I' => self.events.push_back(Event::FocusGained),
            'O' => self.events.push_back(Event::FocusLost),
            'u' => self.dispatch_csi_u(params),
            _ => {}
        }
    }

    fn push_named(&mut self, code: KeyCode, params: &str) {
        self.push_key(code, csi_modifiers(params));
    }

    fn dispatch_tilde(&mut self, params: &str) {
        let mut parts = params.split(';');
        let code = parts
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .unwrap_or(0);
        let modifiers = parts
            .next()
            .and_then(|part| part.split(':').next())
            .and_then(|part| part.parse::<u32>().ok())
            .map(modifiers_from_mask)
            .unwrap_or(KeyModifiers::NONE);
        match code {
            200 => {
                self.state = ParseState::Paste;
                self.paste.clear();
                return;
            }
            201 => return,
            _ => {}
        }
        let code = match code {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            11 => KeyCode::F(1),
            12 => KeyCode::F(2),
            13 => KeyCode::F(3),
            14 => KeyCode::F(4),
            15 => KeyCode::F(5),
            17 => KeyCode::F(6),
            18 => KeyCode::F(7),
            19 => KeyCode::F(8),
            20 => KeyCode::F(9),
            21 => KeyCode::F(10),
            23 => KeyCode::F(11),
            24 => KeyCode::F(12),
            25 => KeyCode::F(13),
            26 => KeyCode::F(14),
            28 => KeyCode::F(15),
            29 => KeyCode::F(16),
            31 => KeyCode::F(17),
            32 => KeyCode::F(18),
            33 => KeyCode::F(19),
            34 => KeyCode::F(20),
            _ => return,
        };
        self.push_key(code, modifiers);
    }

    fn dispatch_sgr_mouse(&mut self, rest: &str, release: bool) {
        let mut parts = rest.split(';');
        let (Some(cb), Some(cx), Some(cy)) = (parts.next(), parts.next(), parts.next()) else {
            return;
        };
        let (Ok(cb), Ok(cx), Ok(cy)) = (cb.parse::<u16>(), cx.parse::<u16>(), cy.parse::<u16>())
        else {
            return;
        };
        let Ok(cb) = u8::try_from(cb) else {
            return;
        };
        let Some((mut kind, modifiers)) = parse_mouse_cb(cb) else {
            return;
        };
        if release {
            if let MouseEventKind::Down(button) = kind {
                kind = MouseEventKind::Up(button);
            }
        }
        self.events.push_back(Event::Mouse(MouseEvent {
            kind,
            column: cx.saturating_sub(1),
            row: cy.saturating_sub(1),
            modifiers,
        }));
    }

    fn dispatch_ss3(&mut self, ch: char) {
        match ch {
            'A' => self.push_key(KeyCode::Up, KeyModifiers::NONE),
            'B' => self.push_key(KeyCode::Down, KeyModifiers::NONE),
            'C' => self.push_key(KeyCode::Right, KeyModifiers::NONE),
            'D' => self.push_key(KeyCode::Left, KeyModifiers::NONE),
            'H' => self.push_key(KeyCode::Home, KeyModifiers::NONE),
            'F' => self.push_key(KeyCode::End, KeyModifiers::NONE),
            'P' => self.push_key(KeyCode::F(1), KeyModifiers::NONE),
            'Q' => self.push_key(KeyCode::F(2), KeyModifiers::NONE),
            'R' => self.push_key(KeyCode::F(3), KeyModifiers::NONE),
            'S' => self.push_key(KeyCode::F(4), KeyModifiers::NONE),
            _ => {}
        }
    }

    fn dispatch_csi_u(&mut self, params: &str) {
        let mut parts = params.split(';');
        let Some(code) = parts.next().and_then(|part| part.parse::<u32>().ok()) else {
            return;
        };
        let (modifiers, kind) = match parts.next() {
            Some(part) => {
                let mut sub = part.split(':');
                let mask = sub
                    .next()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(1);
                let kind = sub
                    .next()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(1);
                let kind = match kind {
                    2 => KeyEventKind::Repeat,
                    3 => KeyEventKind::Release,
                    _ => KeyEventKind::Press,
                };
                (modifiers_from_mask(mask), kind)
            }
            None => (KeyModifiers::NONE, KeyEventKind::Press),
        };
        let code = match code {
            9 => KeyCode::Tab,
            13 => KeyCode::Enter,
            27 => KeyCode::Esc,
            127 => KeyCode::Backspace,
            _ => match char::from_u32(code) {
                Some(ch) => KeyCode::Char(ch),
                None => return,
            },
        };
        self.events
            .push_back(Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)));
    }
}

/// 老式 conhost 的粘贴不包 bracketed paste，多行文本会作为一个字符块到达。
/// 块内「换行后面还有正文」几乎只可能来自粘贴，按 `Event::Paste` 处理而不是
/// 拆成逐行 Enter（否则每行都会被主循环当成一次提交）。
fn is_unbracketed_multiline_paste(text: &str) -> bool {
    if !text.contains(['\r', '\n']) {
        return false;
    }
    if text
        .chars()
        .any(|ch| ch == '\x1b' || (ch < ' ' && !matches!(ch, '\r' | '\n' | '\t')))
    {
        return false;
    }
    let mut seen_newline = false;
    for ch in text.chars() {
        if matches!(ch, '\r' | '\n') {
            seen_newline = true;
        } else if seen_newline {
            return true;
        }
    }
    false
}

fn csi_modifiers(params: &str) -> KeyModifiers {
    params
        .split(';')
        .nth(1)
        .and_then(|part| part.split(':').next())
        .and_then(|part| part.parse::<u32>().ok())
        .map(modifiers_from_mask)
        .unwrap_or(KeyModifiers::NONE)
}

fn modifiers_from_mask(mask: u32) -> KeyModifiers {
    let bits = mask.saturating_sub(1);
    let mut modifiers = KeyModifiers::NONE;
    if bits & 1 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if bits & 2 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if bits & 4 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    if bits & 8 != 0 {
        modifiers |= KeyModifiers::SUPER;
    }
    modifiers
}

fn mouse_modifiers(cb: u8) -> KeyModifiers {
    let mut modifiers = KeyModifiers::NONE;
    if cb & 4 != 0 {
        modifiers |= KeyModifiers::SHIFT;
    }
    if cb & 8 != 0 {
        modifiers |= KeyModifiers::ALT;
    }
    if cb & 16 != 0 {
        modifiers |= KeyModifiers::CONTROL;
    }
    modifiers
}

fn mouse_button(button: u8) -> Option<MouseButton> {
    match button {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Middle),
        2 => Some(MouseButton::Right),
        _ => None,
    }
}

fn parse_mouse_cb(cb: u8) -> Option<(MouseEventKind, KeyModifiers)> {
    let modifiers = mouse_modifiers(cb);
    let button_number = (cb & 0b11) | ((cb & 0b1100_0000) >> 4);
    let dragging = cb & 0b0010_0000 != 0;
    let kind = match (button_number, dragging) {
        (0..=2, false) => MouseEventKind::Down(mouse_button(button_number)?),
        (0..=2, true) => MouseEventKind::Drag(mouse_button(button_number)?),
        (3, false) => MouseEventKind::Up(MouseButton::Left),
        (3..=7, true) => MouseEventKind::Moved,
        (4, false) => MouseEventKind::ScrollUp,
        (5, false) => MouseEventKind::ScrollDown,
        (6, false) => MouseEventKind::ScrollLeft,
        (7, false) => MouseEventKind::ScrollRight,
        _ => return None,
    };
    Some((kind, modifiers))
}

fn decode_x10_mouse(chars: &str) -> Option<Event> {
    let mut chars = chars.chars();
    let cb = chars.next()? as u32;
    let cx = chars.next()? as u32;
    let cy = chars.next()? as u32;
    if cb < 32 || cx < 33 || cy < 33 {
        return None;
    }
    let cb = u8::try_from(cb - 32).ok()?;
    let (kind, modifiers) = parse_mouse_cb(cb)?;
    Some(Event::Mouse(MouseEvent {
        kind,
        column: (cx - 33) as u16,
        row: (cy - 33) as u16,
        modifiers,
    }))
}

#[cfg(windows)]
mod windows_impl {
    use super::*;

    use std::io;
    use std::sync::{LazyLock, Mutex};
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents, GetStdHandle,
        PeekConsoleInputW, ReadConsoleInputW, ReadConsoleW, SetConsoleMode,
        CONSOLE_SCREEN_BUFFER_INFO, ENABLE_EXTENDED_FLAGS, ENABLE_MOUSE_INPUT,
        ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT, INPUT_RECORD, KEY_EVENT,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    const READ_BUFFER_CHARS: usize = 4096;
    const MAX_READS_PER_POLL: usize = 32;

    static STATE: LazyLock<Mutex<InputState>> = LazyLock::new(|| Mutex::new(InputState::default()));

    #[derive(Default)]
    struct InputState {
        active: bool,
        original_mode: Option<u32>,
        parser: VtInputParser,
        pending_high: Option<u16>,
        latest_input_at: Option<Instant>,
        last_size: Option<(u16, u16)>,
        last_size_check: Option<Instant>,
    }

    impl InputState {
        fn decode_utf16(&mut self, raw: &[u16]) -> String {
            let mut units = Vec::with_capacity(raw.len() + 1);
            if let Some(high) = self.pending_high.take() {
                units.push(high);
            }
            units.extend_from_slice(raw);
            if let Some(&last) = units.last() {
                if (0xD800..=0xDBFF).contains(&last) {
                    self.pending_high = Some(last);
                    units.pop();
                }
            }
            char::decode_utf16(units)
                .map(|item| item.unwrap_or('\u{FFFD}'))
                .collect()
        }
    }

    fn lock_state() -> std::sync::MutexGuard<'static, InputState> {
        STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(super) fn enter(mouse_capture: bool) -> io::Result<()> {
        let Some(stdin) = console_handle(STD_INPUT_HANDLE) else {
            return Ok(());
        };
        let mut mode = 0u32;
        // 输入被重定向或不是控制台时保持 crossterm 原后端。
        if unsafe { GetConsoleMode(stdin, &mut mode) } == 0 {
            return Ok(());
        }
        let mut new_mode = mode | ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_EXTENDED_FLAGS;
        new_mode &= !ENABLE_QUICK_EDIT_MODE;
        if mouse_capture {
            new_mode |= ENABLE_MOUSE_INPUT;
        } else {
            new_mode &= !ENABLE_MOUSE_INPUT;
        }
        if unsafe { SetConsoleMode(stdin, new_mode) } == 0 {
            // 旧控制台不支持 VT 输入位时退回 crossterm 既有后端，不阻止启动。
            return Ok(());
        }
        let mut state = lock_state();
        if state.original_mode.is_none() {
            state.original_mode = Some(mode);
        }
        state.parser.clear();
        state.pending_high = None;
        state.latest_input_at = None;
        state.last_size = console_size();
        state.last_size_check = Some(Instant::now());
        state.active = true;
        Ok(())
    }

    pub(super) fn leave() {
        let mut state = lock_state();
        state.active = false;
        state.parser.clear();
        state.pending_high = None;
        state.latest_input_at = None;
        if let (Some(original), Some(stdin)) =
            (state.original_mode.take(), console_handle(STD_INPUT_HANDLE))
        {
            let _ = unsafe { SetConsoleMode(stdin, original) };
        }
    }

    pub(super) fn read_ready_event() -> io::Result<Option<Event>> {
        let stdin = console_handle(STD_INPUT_HANDLE);
        let mut state = lock_state();
        if !state.active {
            drop(state);
            return crossterm_fallback();
        }
        if let Some(event) = state.parser.pop_event() {
            return Ok(Some(event));
        }
        if let Some(stdin) = stdin {
            for _ in 0..MAX_READS_PER_POLL {
                let Some(units) = read_available_chars(stdin)? else {
                    break;
                };
                let text = state.decode_utf16(&units);
                state.latest_input_at = Some(Instant::now());
                if state.parser.is_ground() && is_unbracketed_multiline_paste(&text) {
                    state.parser.push_paste(text);
                } else {
                    state.parser.feed(&text);
                }
                if let Some(event) = state.parser.pop_event() {
                    return Ok(Some(event));
                }
            }
        }
        if state.parser.has_pending_escape() {
            let expired = state
                .latest_input_at
                .map(|at| at.elapsed() >= ESC_FLUSH_DELAY)
                .unwrap_or(true);
            if expired {
                state.parser.flush_pending_escape();
                if let Some(event) = state.parser.pop_event() {
                    return Ok(Some(event));
                }
            }
        }
        if state
            .last_size_check
            .map(|at| at.elapsed() >= RESIZE_POLL_INTERVAL)
            .unwrap_or(true)
        {
            state.last_size_check = Some(Instant::now());
            if let Some(size) = console_size() {
                if state.last_size != Some(size) {
                    state.last_size = Some(size);
                    return Ok(Some(Event::Resize(size.0, size.1)));
                }
            }
        }
        Ok(None)
    }

    fn crossterm_fallback() -> io::Result<Option<Event>> {
        if crossterm::event::poll(Duration::ZERO)? {
            crossterm::event::read().map(Some)
        } else {
            Ok(None)
        }
    }

    fn console_handle(kind: u32) -> Option<HANDLE> {
        let handle = unsafe { GetStdHandle(kind) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(handle)
        }
    }

    fn console_size() -> Option<(u16, u16)> {
        let stdout = console_handle(STD_OUTPUT_HANDLE)?;
        let mut info = unsafe { std::mem::zeroed::<CONSOLE_SCREEN_BUFFER_INFO>() };
        if unsafe { GetConsoleScreenBufferInfo(stdout, &mut info) } == 0 {
            return None;
        }
        let cols = (info.srWindow.Right - info.srWindow.Left + 1).max(1) as u16;
        let rows = (info.srWindow.Bottom - info.srWindow.Top + 1).max(1) as u16;
        Some((cols, rows))
    }

    /// 读一块已经到达的 VT 字符。没有可读字符时返回 `None`，绝不阻塞等待。
    fn read_available_chars(stdin: HANDLE) -> io::Result<Option<Vec<u16>>> {
        unsafe {
            let mut pending = 0u32;
            if GetNumberOfConsoleInputEvents(stdin, &mut pending) == 0 || pending == 0 {
                return Ok(None);
            }
            let mut record = [INPUT_RECORD::default(); 1];
            let mut peeked = 0u32;
            if PeekConsoleInputW(stdin, record.as_mut_ptr(), 1, &mut peeked) == 0 || peeked == 0 {
                return Ok(None);
            }
            let key_ready = if record[0].EventType == KEY_EVENT as u16 {
                let key = record[0].Event.KeyEvent;
                let ch = key.uChar.UnicodeChar;
                key.bKeyDown != 0 && ch != 0
            } else {
                false
            };
            if !key_ready {
                // 非 VT 字符记录（进入前遗留的窗口/焦点记录等）：单条丢弃，
                // 否则 ReadConsoleW 跳过它们后会继续阻塞等待下一个按键。
                let mut discarded = 0u32;
                let _ = ReadConsoleInputW(stdin, record.as_mut_ptr(), 1, &mut discarded);
                return Ok(None);
            }
            let mut buf = [0u16; READ_BUFFER_CHARS];
            let mut read = 0u32;
            if ReadConsoleW(
                stdin,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut read,
                std::ptr::null(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            if read == 0 {
                return Ok(None);
            }
            Ok(Some(buf[..read as usize].to_vec()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(parser: &mut VtInputParser) -> Vec<(KeyCode, KeyModifiers, KeyEventKind)> {
        let mut out = Vec::new();
        while let Some(event) = parser.pop_event() {
            if let Event::Key(key) = event {
                out.push((key.code, key.modifiers, key.kind));
            }
        }
        out
    }

    fn key_events(input: &str) -> Vec<Event> {
        let mut parser = VtInputParser::default();
        parser.feed(input);
        let mut events = Vec::new();
        while let Some(event) = parser.pop_event() {
            events.push(event);
        }
        events
    }

    #[test]
    fn plain_text_and_control_keys() {
        let mut parser = VtInputParser::default();
        parser.feed("aB\r\n\t\x7f\x03");
        assert_eq!(
            keys(&mut parser),
            vec![
                (KeyCode::Char('a'), KeyModifiers::NONE, KeyEventKind::Press),
                (KeyCode::Char('B'), KeyModifiers::SHIFT, KeyEventKind::Press),
                (KeyCode::Enter, KeyModifiers::NONE, KeyEventKind::Press),
                (
                    KeyCode::Char('j'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ),
                (KeyCode::Tab, KeyModifiers::NONE, KeyEventKind::Press),
                (KeyCode::Backspace, KeyModifiers::NONE, KeyEventKind::Press),
                (
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press
                ),
            ]
        );
    }

    #[test]
    fn arrow_and_function_keys_with_modifiers() {
        let mut parser = VtInputParser::default();
        parser.feed("\x1b[A\x1b[1;5C\x1b[Z\x1bOP\x1b[15~\x1b[1;2P\x1bx");
        assert_eq!(
            keys(&mut parser),
            vec![
                (KeyCode::Up, KeyModifiers::NONE, KeyEventKind::Press),
                (KeyCode::Right, KeyModifiers::CONTROL, KeyEventKind::Press),
                (KeyCode::BackTab, KeyModifiers::SHIFT, KeyEventKind::Press),
                (KeyCode::F(1), KeyModifiers::NONE, KeyEventKind::Press),
                (KeyCode::F(5), KeyModifiers::NONE, KeyEventKind::Press),
                (KeyCode::F(1), KeyModifiers::SHIFT, KeyEventKind::Press),
                (KeyCode::Char('x'), KeyModifiers::ALT, KeyEventKind::Press),
            ]
        );
    }

    #[test]
    fn split_sequences_stay_pending_until_complete() {
        let mut parser = VtInputParser::default();
        parser.feed("\x1b");
        assert!(parser.has_pending_escape());
        parser.feed("[");
        assert!(parser.has_pending_escape());
        parser.feed("1;5A");
        assert!(!parser.has_pending_escape());
        assert_eq!(
            keys(&mut parser),
            vec![(KeyCode::Up, KeyModifiers::CONTROL, KeyEventKind::Press)]
        );
    }

    #[test]
    fn lone_escape_flushes_to_esc_key() {
        let mut parser = VtInputParser::default();
        parser.feed("\x1b");
        assert!(parser.has_pending_escape());
        parser.flush_pending_escape();
        assert_eq!(
            keys(&mut parser),
            vec![(KeyCode::Esc, KeyModifiers::NONE, KeyEventKind::Press)]
        );
    }

    #[test]
    fn bracketed_paste_is_one_event_and_keeps_newlines() {
        assert_eq!(
            key_events("\x1b[200~line1\rline2\r\nline3\x1b[201~"),
            vec![Event::Paste("line1\rline2\r\nline3".to_string())]
        );
        assert_eq!(
            key_events("\x1b[200~\x1b[201~"),
            vec![Event::Paste(String::new())]
        );
        // 跨块到达也不拆成 Enter
        let mut parser = VtInputParser::default();
        for piece in ["\x1b[200~a\rb", "\r\x1b[201", "~"] {
            parser.feed(piece);
        }
        assert_eq!(parser.pop_event(), Some(Event::Paste("a\rb\r".to_string())));
        assert_eq!(parser.pop_event(), None);
    }

    #[test]
    fn sgr_mouse_wheel_and_buttons() {
        let events = key_events(
            "\x1b[<64;10;5M\x1b[<65;1;1M\x1b[<0;10;5M\x1b[<32;11;5M\x1b[<0;10;5m\x1b[<16;3;4M",
        );
        assert_eq!(
            events,
            vec![
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 9,
                    row: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column: 0,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 9,
                    row: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 10,
                    row: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: 9,
                    row: 4,
                    modifiers: KeyModifiers::NONE,
                }),
                Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 2,
                    row: 3,
                    modifiers: KeyModifiers::CONTROL,
                }),
            ]
        );
    }

    #[test]
    fn focus_and_ignored_string_sequences() {
        assert_eq!(
            key_events("\x1b]0;title\x07\x1b[I\x1b[Ox"),
            vec![
                Event::FocusGained,
                Event::FocusLost,
                Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
            ]
        );
    }

    #[test]
    fn unknown_sequences_do_not_swallow_following_keys() {
        let mut parser = VtInputParser::default();
        parser.feed("\x1b[99;5~a\x1b[<99;1;1M");
        assert_eq!(
            keys(&mut parser),
            vec![(KeyCode::Char('a'), KeyModifiers::NONE, KeyEventKind::Press)]
        );
    }

    #[test]
    fn unbracketed_multiline_paste_is_detected() {
        assert!(is_unbracketed_multiline_paste("line1\rline2"));
        assert!(is_unbracketed_multiline_paste("line1\nline2\n"));
        assert!(!is_unbracketed_multiline_paste("hello"));
        assert!(!is_unbracketed_multiline_paste("ls\r"));
        assert!(!is_unbracketed_multiline_paste("a\x1b[Ab\rc"));
    }

    #[test]
    fn mouse_cb_mapping_matches_xterm_encoding() {
        assert_eq!(
            parse_mouse_cb(64),
            Some((MouseEventKind::ScrollUp, KeyModifiers::NONE))
        );
        assert_eq!(
            parse_mouse_cb(65),
            Some((MouseEventKind::ScrollDown, KeyModifiers::NONE))
        );
        assert_eq!(
            parse_mouse_cb(66),
            Some((MouseEventKind::ScrollLeft, KeyModifiers::NONE))
        );
        assert_eq!(
            parse_mouse_cb(67),
            Some((MouseEventKind::ScrollRight, KeyModifiers::NONE))
        );
        assert_eq!(
            parse_mouse_cb(64 | 4),
            Some((MouseEventKind::ScrollUp, KeyModifiers::SHIFT))
        );
        assert_eq!(
            parse_mouse_cb(3),
            Some((MouseEventKind::Up(MouseButton::Left), KeyModifiers::NONE))
        );
    }
}
