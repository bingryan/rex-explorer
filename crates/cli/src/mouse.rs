//! Mouse input for the right-sidebar panel (see `docs/panel-mouse.md`).
//!
//! Deliberately tiny and dependency-free. It does three things, and nothing
//! else:
//!
//! 1. Turns mouse reporting on for the pane's own tty (`DECSET 1003`, all
//!    motion plus button events, and `DECSET 1006`, SGR coordinates) and
//!    turns it off again on drop. A pane left in mouse mode swallows the
//!    wheel and the app's click-to-focus, so the restore is `Drop`-guaranteed.
//! 2. Reads stdin bytes and picks out SGR mouse reports
//!    (`ESC [ < b ; x ; y M`): left presses, motion for the hand pointer,
//!    wheel up/down for content scrolling. A small set of keys (arrows,
//!    j/k, digits, n/t/f/r, Enter, PageUp/PageDown) is also recognized so
//!    the focused panel works without a mouse.
//! 3. Converts 1-based terminal coordinates to 0-based frame rows/columns.
//!
//! No `crossterm`, no alt-screen: the sequences are the standard DECSET ones
//! a shell writes, and the pane's tty is the only place they go.

use std::io::{Read, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::appearance::OscGuard;

/// `DECSET` with `1006` (SGR coordinates), `1004` (focus events), and
/// `1000`/`1002`/`1003` (mouse tracking), plus `?25l` hiding the terminal
/// cursor: a live panel is painted output, not a prompt, and the visible
/// cursor box under the frame looked like an input.
///
/// 1000/1002/1003 are one mutually exclusive setting in the terminal: the
/// last one set wins. 1003 must therefore come last so no-button motion
/// (hover, SGR `b=35`) and button-motion (drag, SGR `b=32`) both reach the
/// pane; ending with 1000 would leave plain press/release tracking only.
const MOUSE_ON: &[u8] = b"\x1b[?1006h\x1b[?1004h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?25l";
/// The same modes off, the hand pointer reset, and the cursor visible again
/// on exit.
const MOUSE_OFF: &[u8] =
    b"\x1b[?25h\x1b]22;default\x1b\\\x1b[?1004l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l";

/// A mouse press at a 0-based terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Click {
    /// 0-based row from the top of the screen — the frame line, because the
    /// panel's redraw is home-anchored.
    pub row: usize,
    /// 0-based column.
    pub col: usize,
}

/// A wheel notch. The viewer scrolls its viewport by one step per notch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    Up,
    Down,
}

/// One input the content-area viewer acts on: a wheel notch or a request to
/// close (plain `q` or Escape).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerInput {
    Scroll(Scroll),
    Quit,
    /// An OSC 11 reply carrying the terminal background RGB.
    Background((u8, u8, u8)),
    /// Terminal focus gained (`ESC[I`) or lost (`ESC[O`).
    Focus(bool),
}

/// A key the focused panel recognizes. Kept small on purpose: navigation,
/// row jump, and the panel's own view/refresh actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Enter,
    Escape,
    Backspace,
    Char(char),
}

/// One recognized panel/viewer input. The panel takes left presses, motion
/// for the pointer, wheel notches, and a few keys; the viewer takes wheel
/// notches and quits on `q`/Escape. One reader feeds both so stdin has a
/// single owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelInput {
    Click(Click),
    /// A shift-left press at a 0-based cell (extends a line selection).
    ShiftClick(Click),
    /// A right-button press at a 0-based cell. Opens the project context menu.
    RightClick(Click),
    /// Pointer motion at a 0-based cell. Used only for the hand pointer.
    Hover(Click),
    /// Left-button motion (drag) at a 0-based cell. The workspace pane uses
    /// this to drag its floating layer; the panel treats it as hover.
    Drag(Click),
    /// Left-button release. The workspace pane uses it to cancel a drag so a
    /// later body drag cannot move the layer.
    Release,
    /// Terminal focus gained (`ESC[I`) or lost (`ESC[O`).
    Focus(bool),
    /// An OSC 11 reply carrying the terminal background RGB.
    Background((u8, u8, u8)),
    Scroll(Scroll),
    Key(Key),
    /// A Rex event said the panel's data changed; redraw without waiting
    /// for the next timed tick. Carries no action of its own.
    Wake,
    /// A Rex event said the session's window/tab layout changed (a window
    /// or block was created, closed, or removed). In addition to waking the
    /// redraw like `Wake`, this is the signal the `--ensure-tabs` backfill
    /// runs on immediately instead of waiting for its fallback interval —
    /// a new tab gets its sidebar within one wakeup, not one poll later.
    StructuralWake,
    /// The plugin view worker finished its own fetch; repaint the cached
    /// view without re-resolving the focused-terminal context.
    ViewWake,
}

/// The SGR mouse press a parser recognized. `M` is a press, `m` a release;
/// only presses matter to these readers (wheel events are sent as presses
/// only by xterm-style terminals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SgrEvent {
    LeftPress { x: usize, y: usize },
    ShiftLeftPress { x: usize, y: usize },
    LeftRelease,
    RightPress { x: usize, y: usize },
    Move { x: usize, y: usize },
    Drag { x: usize, y: usize },
    Wheel(Scroll),
}

/// Parse one SGR mouse report of the form `ESC [ < b ; x ; y M|m`.
///
/// `b` is the button/mods bitfield. The low two bits are the button (0 is
/// left), bit 2 is shift, bit 3 is meta, bit 4 is ctrl, and 64/65 are wheel
/// up/down (with the modifier bits in the low byte). Only plain or modified
/// *left* and *right* presses become clicks and only wheel up/down becomes a
/// scroll; middle, horizontal wheel, extra buttons, and every release are
/// discarded.
fn parse_sgr(payload: &[u8], final_byte: u8) -> Option<SgrEvent> {
    if final_byte != b'M' && final_byte != b'm' {
        return None;
    }
    let text = std::str::from_utf8(payload).ok()?;
    let mut fields = text.split(';');
    let button: u16 = fields.next()?.parse().ok()?;
    let x: usize = fields.next()?.parse().ok()?;
    let y: usize = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    if x == 0 || y == 0 {
        // SGR coordinates are 1-based; a 0 means a malformed report.
        return None;
    }
    // Modifier bits are 4 (shift), 8 (meta), 16 (ctrl); strip them and
    // look at the remaining button code. 64 is wheel up, 65 wheel down.
    let base = button & !0b11100;
    if final_byte == b'm' {
        // Only a left-button release matters (it ends a title drag).
        return (base & 0b11 == 0 && base & 32 == 0).then_some(SgrEvent::LeftRelease);
    }
    match base {
        64 => return Some(SgrEvent::Wheel(Scroll::Up)),
        65 => return Some(SgrEvent::Wheel(Scroll::Down)),
        _ => {}
    }
    if base & 32 != 0 {
        // Motion report: 32 is left-button drag (1002/1003), 35 is
        // no-button motion; right/middle drags stay hover-like.
        if base & 0b11 == 0 {
            return Some(SgrEvent::Drag { x, y });
        }
        return Some(SgrEvent::Move { x, y });
    }
    match base {
        0 if button & 4 != 0 => Some(SgrEvent::ShiftLeftPress { x, y }),
        0 => Some(SgrEvent::LeftPress { x, y }),
        2 => Some(SgrEvent::RightPress { x, y }),
        _ => {
            // Middle/extra buttons and horizontal wheel (66/67).
            None
        }
    }
}

/// Pull mouse presses out of an arbitrary byte stream, tolerating
/// everything else.
///
/// Built as a small state machine rather than a "find ESC [" scan so a
/// truncated sequence cannot desynchronise the stream: bytes that do not
/// begin `ESC [ <` are dropped one at a time. A report split across two
/// reads is kept in `pending` and completed by the next call, so a fast
/// wheel burst never loses notches at read boundaries.
pub struct SgrReader {
    pending: Vec<u8>,
    /// Shared with [`crate::appearance::AppearanceProbe`]: accepts an OSC 11
    /// reply for the 5 s grace window after a query is written.
    guard: Arc<OscGuard>,
    /// Inter-byte deadline for a held `ESC ]11;` partial, reset on every
    /// valid reply byte.
    partial_deadline: Option<Instant>,
    partial_len: usize,
}

/// A held `ESC ]11;` partial waits at most this long for the next byte.
const OSC_PARTIAL_TIMEOUT: Duration = Duration::from_secs(1);

impl Default for SgrReader {
    fn default() -> Self {
        Self::new()
    }
}

/// True while `after_bracket` could still be the payload of an OSC 11
/// `rgb:`/`rgba:` reply: it must start with `11;` and only contain hex
/// digits, `;`, `:`, `/`, and the lowercase `r`/`g`/`b` of `rgb`/`rgba`.
fn osc_reply_allowed_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' | b';' | b':' | b'/' | b'r' | b'g'
    )
}

/// One parsed input before it is narrowed to clicks, scrolls, or panel
/// inputs. Keys share the stream with SGR reports so a panel reader never
/// needs two stdin owners.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawEvent {
    LeftPress { x: usize, y: usize },
    ShiftLeftPress { x: usize, y: usize },
    Release,
    RightPress { x: usize, y: usize },
    Move { x: usize, y: usize },
    Drag { x: usize, y: usize },
    Wheel(Scroll),
    Key(Key),
    Focus(bool),
    Background((u8, u8, u8)),
}

fn raw_to_panel(event: RawEvent) -> PanelInput {
    match event {
        RawEvent::LeftPress { x, y } => PanelInput::Click(Click {
            row: y - 1,
            col: x - 1,
        }),
        RawEvent::ShiftLeftPress { x, y } => PanelInput::ShiftClick(Click {
            row: y - 1,
            col: x - 1,
        }),
        RawEvent::Release => PanelInput::Release,
        RawEvent::RightPress { x, y } => PanelInput::RightClick(Click {
            row: y - 1,
            col: x - 1,
        }),
        RawEvent::Move { x, y } => PanelInput::Hover(Click {
            row: y - 1,
            col: x - 1,
        }),
        RawEvent::Drag { x, y } => PanelInput::Drag(Click {
            row: y - 1,
            col: x - 1,
        }),
        RawEvent::Wheel(scroll) => PanelInput::Scroll(scroll),
        RawEvent::Key(key) => PanelInput::Key(key),
        RawEvent::Focus(gained) => PanelInput::Focus(gained),
        RawEvent::Background(rgb) => PanelInput::Background(rgb),
    }
}

fn raw_to_viewer(event: RawEvent) -> Option<ViewerInput> {
    match event {
        RawEvent::Wheel(scroll) => Some(ViewerInput::Scroll(scroll)),
        RawEvent::Key(Key::Char('q')) | RawEvent::Key(Key::Escape) => Some(ViewerInput::Quit),
        RawEvent::Background(rgb) => Some(ViewerInput::Background(rgb)),
        RawEvent::Focus(gained) => Some(ViewerInput::Focus(gained)),
        _ => None,
    }
}

impl SgrReader {
    pub fn new() -> Self {
        Self::with_guard(Arc::new(OscGuard::new()))
    }

    pub fn with_guard(guard: Arc<OscGuard>) -> Self {
        Self {
            pending: Vec::new(),
            guard,
            partial_deadline: None,
            partial_len: 0,
        }
    }

    /// Start or clear the OSC 11 grace window (tests and reader setup).
    pub fn set_background_pending(&mut self, pending: bool) {
        if pending {
            self.guard.begin(Instant::now());
        } else {
            self.guard.clear();
        }
    }

    fn is_committed_osc_prefix(&self) -> bool {
        self.pending.len() >= 5 && &self.pending[..5] == b"\x1b]11;"
    }

    fn parse_pending(&mut self) -> Vec<RawEvent> {
        self.parse_pending_inner(true)
    }

    fn parse_pending_inner(&mut self, allow_osc: bool) -> Vec<RawEvent> {
        let mut out = Vec::new();
        let mut i = 0usize;
        let mut held_partial = false;
        let mut reset_partial = false;
        {
            let bytes = &self.pending;
            while i < bytes.len() {
                let byte = bytes[i];
                if byte == 0x1b {
                    // SGR mouse report: ESC [ < ...
                    if bytes.get(i + 1) == Some(&b'[') && bytes.get(i + 2) == Some(&b'<') {
                        let start = i + 3;
                        let mut end = start;
                        while end < bytes.len() && bytes[end] != b'M' && bytes[end] != b'm' {
                            if !bytes[end].is_ascii_digit() && bytes[end] != b';' {
                                break;
                            }
                            end += 1;
                        }
                        if end == bytes.len() {
                            if end - start <= 32 {
                                break;
                            }
                            i += 1;
                            continue;
                        }
                        let final_byte = bytes[end];
                        if final_byte == b'M' || final_byte == b'm' {
                            if let Some(event) = parse_sgr(&bytes[start..end], final_byte) {
                                out.push(match event {
                                    SgrEvent::LeftPress { x, y } => RawEvent::LeftPress { x, y },
                                    SgrEvent::ShiftLeftPress { x, y } => {
                                        RawEvent::ShiftLeftPress { x, y }
                                    }
                                    SgrEvent::LeftRelease => RawEvent::Release,
                                    SgrEvent::RightPress { x, y } => RawEvent::RightPress { x, y },
                                    SgrEvent::Move { x, y } => RawEvent::Move { x, y },
                                    SgrEvent::Drag { x, y } => RawEvent::Drag { x, y },
                                    SgrEvent::Wheel(scroll) => RawEvent::Wheel(scroll),
                                });
                            }
                            i = end + 1;
                            continue;
                        }
                        i += 1;
                        continue;
                    }
                    // OSC 11 reply. Inside the 5 s grace window a committed
                    // `ESC ]11;` prefix starts a held partial (1 s inter-byte
                    // timeout). Outside grace a complete reply is still
                    // consumed, but an incomplete one is normal keys. An
                    // invalid reply byte drops only the partial reply bytes
                    // and delivers that byte and everything after as input.
                    if allow_osc && bytes.get(i + 1) == Some(&b']') {
                        const PREFIX: &[u8] = b"11;";
                        let after = &bytes[i + 2..];
                        let matched = after.len().min(PREFIX.len());
                        let prefix_matches = after[..matched] == PREFIX[..matched];
                        let committed =
                            after.len() >= PREFIX.len() && &after[..PREFIX.len()] == PREFIX;
                        let accepting = self.guard.is_accepting(Instant::now());
                        if !committed {
                            if !prefix_matches || !accepting {
                                out.push(RawEvent::Key(Key::Escape));
                                i += 1;
                                continue;
                            }
                            if after.len() < PREFIX.len() {
                                break;
                            }
                        }
                        let start = i + 2;
                        let mut end = None;
                        let mut invalid_at = None;
                        let mut k = i + 2 + PREFIX.len();
                        while k < bytes.len() {
                            let byte = bytes[k];
                            if byte == 0x07 {
                                end = Some((k, k + 1));
                                break;
                            }
                            if byte == 0x1b {
                                if k + 1 >= bytes.len() {
                                    break;
                                }
                                if bytes[k + 1] == b'\\' {
                                    end = Some((k, k + 2));
                                    break;
                                }
                                invalid_at = Some(k);
                                break;
                            }
                            if !osc_reply_allowed_byte(byte) {
                                invalid_at = Some(k);
                                break;
                            }
                            k += 1;
                        }
                        if let Some(k) = invalid_at {
                            // Drop only the partial reply bytes; resume at the
                            // invalid byte so it and the rest parse normally.
                            reset_partial = true;
                            i = k;
                            continue;
                        }
                        if let Some((payload_end, next)) = end {
                            let payload = &bytes[start..payload_end];
                            if let Some(rgb) = crate::appearance::parse_osc11(payload) {
                                if accepting && self.guard.is_accepting(Instant::now()) {
                                    out.push(RawEvent::Background(rgb));
                                }
                                self.guard.clear();
                            }
                            reset_partial = true;
                            i = next;
                            continue;
                        }
                        if bytes.len() - i > 128 {
                            // Cap: drop the candidate bytes, never emit them.
                            reset_partial = true;
                            i += 128;
                            continue;
                        }
                        if !accepting {
                            // Grace expired: a fresh incomplete reply does not
                            // start a held partial; parse as normal keys.
                            reset_partial = true;
                            out.push(RawEvent::Key(Key::Escape));
                            i += 1;
                            continue;
                        }
                        held_partial = true;
                        break;
                    }
                    // CSI / SS3 key sequence (arrows, page keys).
                    if bytes.get(i + 1) == Some(&b'[') || bytes.get(i + 1) == Some(&b'O') {
                        let intro = bytes[i + 1];
                        if intro == b'O' {
                            if i + 2 >= bytes.len() {
                                break;
                            }
                            let key = match bytes[i + 2] {
                                b'A' => Some(Key::Up),
                                b'B' => Some(Key::Down),
                                _ => None,
                            };
                            if let Some(key) = key {
                                out.push(RawEvent::Key(key));
                            }
                            i += 3;
                            continue;
                        }
                        let mut j = i + 2;
                        while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                            j += 1;
                        }
                        if j >= bytes.len() {
                            if bytes.len() - i <= 16 {
                                break;
                            }
                            i += 1;
                            continue;
                        }
                        match &bytes[i..=j] {
                            b"\x1b[I" => out.push(RawEvent::Focus(true)),
                            b"\x1b[O" => out.push(RawEvent::Focus(false)),
                            _ => {
                                let key = match &bytes[i..=j] {
                                    b"\x1b[A" => Some(Key::Up),
                                    b"\x1b[B" => Some(Key::Down),
                                    b"\x1b[5~" => Some(Key::PageUp),
                                    b"\x1b[6~" => Some(Key::PageDown),
                                    _ => None,
                                };
                                if let Some(key) = key {
                                    out.push(RawEvent::Key(key));
                                }
                            }
                        }
                        i = j + 1;
                        continue;
                    }
                    // A trailing ESC may be the start of a sequence split
                    // across reads. A lone ESC with a following byte is the
                    // Escape key; the following byte is parsed next.
                    if i + 1 >= bytes.len() {
                        break;
                    }
                    out.push(RawEvent::Key(Key::Escape));
                    i += 1;
                    continue;
                }
                if byte == b'\r' || byte == b'\n' {
                    out.push(RawEvent::Key(Key::Enter));
                    i += 1;
                    continue;
                }
                if byte == 0x7f || byte == 0x08 {
                    out.push(RawEvent::Key(Key::Backspace));
                    i += 1;
                    continue;
                }
                if byte.is_ascii_graphic() || byte == b' ' {
                    out.push(RawEvent::Key(Key::Char(byte as char)));
                    i += 1;
                    continue;
                }
                i += 1;
            }
        }
        self.pending.drain(..i);
        if held_partial {
            let len = self.pending.len();
            if reset_partial || self.partial_deadline.is_none() || len > self.partial_len {
                self.partial_deadline = Some(Instant::now() + OSC_PARTIAL_TIMEOUT);
            }
            self.partial_len = len;
        } else {
            self.partial_deadline = None;
            self.partial_len = 0;
        }
        out
    }

    /// True when the pending bytes are a lone ESC or an uncommitted OSC
    /// prefix (`ESC ]`, `ESC ]1`, `ESC ]11` while accepting). These keep the
    /// existing 40 ms fallback; a committed `ESC ]11;` partial does not.
    fn has_stalled_sequence(&self) -> bool {
        if self.pending == [0x1b] {
            return true;
        }
        if self.pending.len() < 2 || self.pending[0] != 0x1b || self.pending[1] != b']' {
            return false;
        }
        if self.is_committed_osc_prefix() {
            return false;
        }
        if !self.guard.is_accepting(Instant::now()) {
            return false;
        }
        let after = &self.pending[2..];
        let checked = after.len().min(3);
        after[..checked] == b"11;"[..checked]
    }

    /// How long the reader should wait before calling [`Self::expire_stalled`]:
    /// 40 ms for a lone ESC or uncommitted OSC prefix, the 1 s inter-byte
    /// deadline for a held `ESC ]11;` partial, `None` when nothing is pending.
    fn poll_timeout(&self, now: Instant) -> Option<Duration> {
        if self.pending.is_empty() {
            return None;
        }
        if self.is_committed_osc_prefix() {
            let deadline = self.partial_deadline.unwrap_or(now);
            return Some(deadline.saturating_duration_since(now));
        }
        if self.has_stalled_sequence() {
            return Some(Duration::from_millis(40));
        }
        None
    }

    /// Resolve a pending partial after its wait elapsed. A held OSC 11
    /// partial is dropped silently on expiry; a lone ESC or uncommitted OSC
    /// prefix falls back to normal key parsing.
    fn expire_stalled(&mut self, now: Instant) -> Vec<RawEvent> {
        if self.pending.is_empty() {
            return Vec::new();
        }
        if self.is_committed_osc_prefix() {
            if self.partial_deadline.is_none_or(|deadline| now >= deadline) {
                self.pending.clear();
                self.partial_deadline = None;
                self.partial_len = 0;
            }
            return Vec::new();
        }
        if self.pending == [0x1b] {
            self.pending.clear();
            return vec![RawEvent::Key(Key::Escape)];
        }
        if self.has_stalled_sequence() {
            return self.parse_pending_inner(false);
        }
        Vec::new()
    }

    /// Abort a stalled lone ESC or uncommitted partial and emit normal keys.
    #[cfg(test)]
    fn take_stalled_inputs(&mut self) -> Vec<PanelInput> {
        self.expire_stalled(Instant::now())
            .into_iter()
            .map(raw_to_panel)
            .collect()
    }

    #[cfg(test)]
    fn take_stalled_viewer(&mut self) -> Vec<ViewerInput> {
        self.expire_stalled(Instant::now())
            .into_iter()
            .filter_map(raw_to_viewer)
            .collect()
    }

    fn feed(&mut self, bytes: &[u8]) -> Vec<SgrEvent> {
        self.pending.extend_from_slice(bytes);
        self.parse_pending()
            .into_iter()
            .filter_map(|event| match event {
                RawEvent::LeftPress { x, y } => Some(SgrEvent::LeftPress { x, y }),
                RawEvent::ShiftLeftPress { x, y } => Some(SgrEvent::ShiftLeftPress { x, y }),
                RawEvent::Release => None,
                RawEvent::RightPress { x, y } => Some(SgrEvent::RightPress { x, y }),
                RawEvent::Move { x, y } => Some(SgrEvent::Move { x, y }),
                RawEvent::Drag { x, y } => Some(SgrEvent::Drag { x, y }),
                RawEvent::Wheel(scroll) => Some(SgrEvent::Wheel(scroll)),
                RawEvent::Key(_) | RawEvent::Focus(_) | RawEvent::Background(_) => None,
            })
            .collect()
    }

    fn feed_raw(&mut self, bytes: &[u8]) -> Vec<RawEvent> {
        self.pending.extend_from_slice(bytes);
        self.parse_pending()
    }

    /// Feed bytes read from the tty and return every left press completed
    /// by this chunk, in order.
    pub fn feed_clicks(&mut self, bytes: &[u8]) -> Vec<Click> {
        self.feed(bytes)
            .into_iter()
            .filter_map(|event| match event {
                SgrEvent::LeftPress { x, y } | SgrEvent::ShiftLeftPress { x, y } => Some(Click {
                    row: y - 1,
                    col: x - 1,
                }),
                SgrEvent::LeftRelease
                | SgrEvent::RightPress { .. }
                | SgrEvent::Move { .. }
                | SgrEvent::Drag { .. }
                | SgrEvent::Wheel(_) => None,
            })
            .collect()
    }

    /// Feed bytes read from the tty and return every wheel notch completed
    /// by this chunk, in order.
    pub fn feed_scrolls(&mut self, bytes: &[u8]) -> Vec<Scroll> {
        self.feed(bytes)
            .into_iter()
            .filter_map(|event| match event {
                SgrEvent::Wheel(scroll) => Some(scroll),
                SgrEvent::LeftPress { .. }
                | SgrEvent::ShiftLeftPress { .. }
                | SgrEvent::LeftRelease
                | SgrEvent::RightPress { .. }
                | SgrEvent::Move { .. }
                | SgrEvent::Drag { .. } => None,
            })
            .collect()
    }

    /// Feed bytes from the tty and return viewer actions completed by this
    /// chunk. Plain `q` and Escape quit; mouse strings and CSI/SS3 sequences
    /// are parsed first so their leading ESC never counts as a quit. A lone
    /// ESC (or stalled partial OSC) stays pending until the reader's timeout
    /// calls [`Self::take_stalled_viewer`].
    pub fn feed_viewer(&mut self, bytes: &[u8]) -> Vec<ViewerInput> {
        self.feed_raw(bytes)
            .into_iter()
            .filter_map(raw_to_viewer)
            .collect()
    }

    /// Feed bytes from the tty and return both left presses and wheel
    /// notches, in arrival order. Used by the panel, which takes clicks on
    /// its rows and the wheel on its scrollable workspace content.
    pub fn feed_inputs(&mut self, bytes: &[u8]) -> Vec<PanelInput> {
        self.feed_raw(bytes).into_iter().map(raw_to_panel).collect()
    }

    /// Every complete left-press in `bytes`, in order. Incomplete trailing
    /// sequences are ignored (the next read brings the rest).
    pub fn clicks(bytes: &[u8]) -> Vec<Click> {
        Self::new().feed_clicks(bytes)
    }

    /// Every complete wheel notch in `bytes`, in order.
    pub fn scrolls(bytes: &[u8]) -> Vec<Scroll> {
        Self::new().feed_scrolls(bytes)
    }
}

/// Puts the terminal into the mode the panel needs: mouse reporting on, the
/// terminal cursor hidden (the frame is output, not a prompt), and the tty
/// in non-canonical ("cbreak") mode so a mouse report — which has no
/// trailing newline — reaches the reader immediately instead of sitting in
/// the line discipline until one arrives. Echo is off too, so the raw
/// `ESC[<…M` bytes are never printed over the frame.
///
/// `Drop` restores the original termios, the mouse modes and the visible
/// cursor, including on panic unwinds.
pub struct MouseMode {
    original: Option<libc::termios>,
}

impl MouseMode {
    pub fn enable() -> std::io::Result<Self> {
        let original = raw_termios()?;
        // VMIN=1/VTIME=0: read returns as soon as one byte is available.
        // ICANON would hold the ESC [ < … report back, and ECHO would paint
        // it on screen — both were what a first live click hit.
        let mut raw = original;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        set_termios(&raw)?;
        let mut out = std::io::stdout();
        out.write_all(MOUSE_ON)?;
        out.flush()?;
        Ok(Self {
            original: Some(original),
        })
    }
}

impl Drop for MouseMode {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        let _ = out.write_all(MOUSE_OFF);
        let _ = out.flush();
        if let Some(original) = self.original.take() {
            let _ = set_termios(&original);
        }
    }
}

/// The tty's current settings, or an error when stdin is not a terminal.
fn raw_termios() -> std::io::Result<libc::termios> {
    // SAFETY: `tcgetattr` only writes into the provided struct, and the fd
    // is the process's own stdin, which the caller checked is a tty.
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    let rc = unsafe { libc::tcgetattr(libc::STDIN_FILENO, termios.as_mut_ptr()) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { termios.assume_init() })
}

fn set_termios(termios: &libc::termios) -> std::io::Result<()> {
    // SAFETY: `tcsetattr` reads the struct it is given; `TCSANOW` applies
    // immediately and does not touch anything else about the terminal.
    let rc = unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, termios) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Spawn a thread that reads stdin and sends each click through `sink`.
///
/// The channel is the wake-up: the panel's refresh loop waits on it with a
/// timeout, so a click is acted on the moment it arrives instead of sitting
/// in a queue until the next tick — a click that only worked `--refresh`
/// seconds later read as a dead button.
///
/// Returns nothing the caller can join; the reader checks `stop` between
/// reads, so a Ctrl-C exit does not hang on a blocked read (the process also
/// exits without joining it — stdin reads do not survive exit, and the
/// `MouseMode` drop has already restored the pane).
pub fn spawn_reader(stop: Arc<AtomicBool>, sink: std::sync::mpsc::Sender<Click>) {
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        let mut buf = [0u8; 256];
        let mut parser = SgrReader::new();
        while !stop.load(Ordering::Relaxed) {
            match lock.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for click in parser.feed_clicks(&buf[..n]) {
                        if sink.send(click).is_err() {
                            // The loop is gone; nothing left to read for.
                            return;
                        }
                    }
                }
                Err(_) => break,
            }
        }
    });
}

/// How the drainable input reader hands control to the pane while a layer
/// move lands. `Requested` asks the reader to discard tty motion; `Paused`
/// means the tty was drained and the reader is waiting for the pane to empty
/// its input channel and call [`InputDrainer::resume`].
enum DrainPhase {
    Idle,
    Requested,
    Paused(usize),
}

struct InputDrainShared {
    phase: Mutex<DrainPhase>,
    cv: Condvar,
    wake: UnixStream,
}

/// Handle that lets the pane drain bytes currently readable on the tty
/// without racing its input reader thread. Used when a layer move lands:
/// motion events buffered in the old coordinate frame must be discarded.
pub struct InputDrainer {
    shared: Arc<InputDrainShared>,
}

impl InputDrainer {
    /// Ask the reader to discard motion events currently readable on the tty,
    /// and keep it paused until [`Self::resume`]. Returns the number of tty
    /// motion events discarded.
    pub fn drain_and_pause(&self) -> usize {
        let mut phase = self
            .shared
            .phase
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *phase = DrainPhase::Requested;
        let _ = (&self.shared.wake).write(&[1u8]);
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            match *phase {
                DrainPhase::Paused(count) => return count,
                _ => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        *phase = DrainPhase::Idle;
                        self.shared.cv.notify_all();
                        return 0;
                    }
                    let (guard, timeout) = self
                        .shared
                        .cv
                        .wait_timeout(phase, remaining)
                        .unwrap_or_else(|error| error.into_inner());
                    phase = guard;
                    if timeout.timed_out() {
                        *phase = DrainPhase::Idle;
                        self.shared.cv.notify_all();
                        return 0;
                    }
                }
            }
        }
    }

    /// Let the reader resume after the pane drained its input channel.
    pub fn resume(&self) {
        let mut phase = self
            .shared
            .phase
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *phase = DrainPhase::Idle;
        self.shared.cv.notify_all();
    }
}

/// Non-blocking (poll-zero) drain of bytes currently readable on stdin,
/// dropping motion events and forwarding everything else (notably a release)
/// to `sink`. Runs on the reader thread, which is the only stdin reader.
fn drain_tty_motion(parser: &mut SgrReader, sink: &std::sync::mpsc::Sender<PanelInput>) -> usize {
    let mut count = 0usize;
    let mut buf = [0u8; 256];
    loop {
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` reads the single descriptor in `pfd` and writes its
        // `revents`; `pfd` is a valid local and the timeout is zero.
        let ready = unsafe { libc::poll(&mut pfd, 1, 0) };
        if ready <= 0 || pfd.revents & libc::POLLIN == 0 {
            break;
        }
        // SAFETY: `read` writes at most `buf.len()` bytes into `buf`, a valid
        // mutable buffer, and reads from our own stdin descriptor. Poll said
        // readable and the tty is in VMIN=1 mode, so this does not block.
        let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        for input in parser.feed_inputs(&buf[..n as usize]) {
            match input {
                PanelInput::Drag(_) | PanelInput::Hover(_) => count += 1,
                other => {
                    if sink.send(other).is_err() {
                        return count;
                    }
                }
            }
        }
    }
    count
}

/// Like [`spawn_input_reader`], but returns a handle that can ask the reader
/// to drain motion events currently readable on the tty when a layer move
/// lands. The reader pauses after draining until [`InputDrainer::resume`],
/// so the pane can empty its input channel without racing new reads.
pub fn spawn_input_reader_with_drain(
    stop: Arc<AtomicBool>,
    sink: std::sync::mpsc::Sender<PanelInput>,
    guard: Arc<OscGuard>,
) -> InputDrainer {
    let (wake_rx, wake_tx) = UnixStream::pair().expect("input wake socket");
    let shared = Arc::new(InputDrainShared {
        phase: Mutex::new(DrainPhase::Idle),
        cv: Condvar::new(),
        wake: wake_tx,
    });
    let reader_shared = Arc::clone(&shared);
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        let mut wake_buf = [0u8; 64];
        let mut parser = SgrReader::with_guard(guard);
        while !stop.load(Ordering::Relaxed) {
            let requested = {
                let phase = reader_shared
                    .phase
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                matches!(*phase, DrainPhase::Requested)
            };
            if requested {
                let count = drain_tty_motion(&mut parser, &sink);
                let mut phase = reader_shared
                    .phase
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if matches!(*phase, DrainPhase::Requested) {
                    *phase = DrainPhase::Paused(count);
                    reader_shared.cv.notify_all();
                    while matches!(*phase, DrainPhase::Paused(_)) {
                        phase = reader_shared
                            .cv
                            .wait(phase)
                            .unwrap_or_else(|error| error.into_inner());
                    }
                }
                continue;
            }
            // A lone ESC or uncommitted OSC prefix gets 40 ms; a committed
            // OSC 11 partial waits for the grace deadline.
            let timeout = parser
                .poll_timeout(Instant::now())
                .map(|wait| wait.as_millis().min(i32::MAX as u128) as i32)
                .unwrap_or(-1);
            let mut fds = [
                libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_rx.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: `poll` reads the two descriptors in `fds` and writes
            // their `revents`; `fds` is a valid local array.
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if ready == 0 {
                for event in parser.expire_stalled(Instant::now()) {
                    if sink.send(raw_to_panel(event)).is_err() {
                        return;
                    }
                }
                continue;
            }
            if fds[1].revents & libc::POLLIN != 0 {
                let _ = (&wake_rx).read(&mut wake_buf);
                continue;
            }
            if fds[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                // SAFETY: `read` writes at most `buf.len()` bytes into `buf`,
                // a valid mutable buffer, and reads from our own stdin.
                let n =
                    unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if n == 0 {
                    break;
                }
                for input in parser.feed_inputs(&buf[..n as usize]) {
                    if sink.send(input).is_err() {
                        return;
                    }
                }
            }
        }
    });
    InputDrainer { shared }
}

/// Spawn a thread that reads stdin and sends clicks and wheel notches
/// through `sink`, for the panel's workspace content. Same reader loop as
/// [`spawn_reader`], with one channel carrying both event kinds.
pub fn spawn_input_reader(
    stop: Arc<AtomicBool>,
    sink: std::sync::mpsc::Sender<PanelInput>,
    guard: Arc<OscGuard>,
) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        let mut parser = SgrReader::with_guard(guard);
        while !stop.load(Ordering::Relaxed) {
            // A lone ESC or uncommitted OSC prefix gets 40 ms; a committed
            // OSC 11 partial waits for the grace deadline.
            if let Some(wait) = parser.poll_timeout(Instant::now()) {
                let mut pfd = libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `poll` only reads the one descriptor in `pfd` and
                // writes its `revents`; `pfd` is a valid local for the call.
                let timeout = wait.as_millis().min(i32::MAX as u128) as i32;
                let ready = unsafe { libc::poll(&mut pfd, 1, timeout) };
                if ready == 0 {
                    for event in parser.expire_stalled(Instant::now()) {
                        if sink.send(raw_to_panel(event)).is_err() {
                            return;
                        }
                    }
                    continue;
                }
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
            }
            // SAFETY: `read` writes at most `buf.len()` bytes into `buf`, a
            // valid mutable buffer, and reads from our own stdin descriptor.
            let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if n == 0 {
                break;
            }
            for input in parser.feed_inputs(&buf[..n as usize]) {
                if sink.send(input).is_err() {
                    return;
                }
            }
        }
    });
}

/// Spawn a thread that reads stdin and sends viewer wheel notches and quit
/// requests through `sink`. A lone ESC gets the same 40 ms wait as the panel
/// reader so Escape quits immediately while a split mouse report is still
/// parsed as a report.
pub fn spawn_viewer_reader(
    stop: Arc<AtomicBool>,
    sink: std::sync::mpsc::Sender<ViewerInput>,
    guard: Arc<OscGuard>,
) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 256];
        let mut parser = SgrReader::with_guard(guard);
        while !stop.load(Ordering::Relaxed) {
            // A lone ESC or uncommitted OSC prefix gets 40 ms; a committed
            // OSC 11 partial waits for the grace deadline.
            if let Some(wait) = parser.poll_timeout(Instant::now()) {
                let mut pfd = libc::pollfd {
                    fd: libc::STDIN_FILENO,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: `poll` only reads the one descriptor in `pfd` and
                // writes its `revents`; `pfd` is a valid local for the call.
                let timeout = wait.as_millis().min(i32::MAX as u128) as i32;
                let ready = unsafe { libc::poll(&mut pfd, 1, timeout) };
                if ready == 0 {
                    for event in parser.expire_stalled(Instant::now()) {
                        if let Some(input) = raw_to_viewer(event)
                            && sink.send(input).is_err()
                        {
                            return;
                        }
                    }
                    continue;
                }
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
            }
            // SAFETY: `read` writes at most `buf.len()` bytes into `buf`, a
            // valid mutable buffer, and reads from our own stdin descriptor.
            let n = unsafe { libc::read(libc::STDIN_FILENO, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if n == 0 {
                break;
            }
            for input in parser.feed_viewer(&buf[..n as usize]) {
                if sink.send(input).is_err() {
                    return;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_left_press_as_zero_based() {
        // \x1b[<0;6;4M is (col 6, row 4) 1-based — the sequence the live
        // probe recorded for a click at the 0-based cell (5, 3).
        let clicks = SgrReader::clicks(b"\x1b[<0;6;4M");
        assert_eq!(
            clicks,
            vec![Click { row: 3, col: 5 }],
            "coordinates arrive 1-based and are converted"
        );
    }

    #[test]
    fn modified_left_press_still_counts() {
        // Ctrl-left is button 16+0: the panel's rows do not care which
        // modifier was held, only that the left button went down.
        assert_eq!(SgrReader::clicks(b"\x1b[<16;2;2M").len(), 1);
    }

    #[test]
    fn shift_left_press_is_reported_as_shift_click() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"\x1b[<4;6;4M"),
            vec![PanelInput::ShiftClick(Click { row: 3, col: 5 })]
        );
        // Shift-click still counts as a click for panel surfaces that ignore
        // the modifier.
        assert_eq!(SgrReader::clicks(b"\x1b[<4;6;4M").len(), 1);
    }

    #[test]
    fn a_right_press_is_a_right_click_input_but_not_a_left_click() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"\x1b[<2;6;4M"),
            vec![PanelInput::RightClick(Click { row: 3, col: 5 })]
        );
        assert!(SgrReader::clicks(b"\x1b[<2;6;4M").is_empty());
        assert!(SgrReader::scrolls(b"\x1b[<2;6;4M").is_empty());
    }

    #[test]
    fn backspace_is_recognized_for_inline_project_rename() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"ab\x7fc"),
            vec![
                PanelInput::Key(Key::Char('a')),
                PanelInput::Key(Key::Char('b')),
                PanelInput::Key(Key::Backspace),
                PanelInput::Key(Key::Char('c')),
            ]
        );
    }

    #[test]
    fn releases_wheel_and_other_buttons_are_ignored() {
        // Release (m final byte) and wheel (64) must not become clicks;
        // otherwise the wheel would switch sessions while scrolling.
        assert!(SgrReader::clicks(b"\x1b[<0;6;4m").is_empty(), "release");
        assert!(SgrReader::clicks(b"\x1b[<64;6;4M").is_empty(), "wheel up");
        assert!(SgrReader::clicks(b"\x1b[<65;6;4M").is_empty(), "wheel down");
        assert!(SgrReader::clicks(b"\x1b[<2;6;4M").is_empty(), "right");
        assert!(SgrReader::clicks(b"\x1b[<1;6;4M").is_empty(), "middle");
    }

    #[test]
    fn wheel_notches_become_scrolls_not_clicks() {
        // SGR button 64 = wheel up, 65 = wheel down. A release (`m`) and
        // horizontal wheel (66/67) are ignored so one notch never double
        // scrolls and sideways gestures do nothing.
        assert_eq!(
            SgrReader::scrolls(b"\x1b[<64;6;4M\x1b[<65;6;4M"),
            vec![Scroll::Up, Scroll::Down]
        );
        assert!(
            SgrReader::scrolls(b"\x1b[<64;6;4m").is_empty(),
            "release form"
        );
        assert!(
            SgrReader::scrolls(b"\x1b[<66;6;4M").is_empty(),
            "wheel left"
        );
        assert!(
            SgrReader::scrolls(b"\x1b[<67;6;4M").is_empty(),
            "wheel right"
        );
        // Modifier bits (shift=4) do not change the wheel direction.
        assert_eq!(SgrReader::scrolls(b"\x1b[<68;6;4M"), vec![Scroll::Up]);
        // A left press stays a click and produces no scroll.
        assert!(SgrReader::scrolls(b"\x1b[<0;6;4M").is_empty());
        assert_eq!(
            SgrReader::clicks(b"\x1b[<0;6;4M\x1b[<65;7;5M"),
            vec![Click { row: 3, col: 5 }]
        );
    }

    #[test]
    fn viewer_quits_on_lowercase_q_but_not_uppercase() {
        let mut parser = SgrReader::new();
        assert_eq!(parser.feed_viewer(b"q"), vec![ViewerInput::Quit]);
        assert!(parser.feed_viewer(b"Q").is_empty());
    }

    #[test]
    fn viewer_ignores_mouse_and_csi_sequences_instead_of_quitting() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_viewer(b"\x1b[<65;4;4M\x1b[<64;5;4M"),
            vec![
                ViewerInput::Scroll(Scroll::Down),
                ViewerInput::Scroll(Scroll::Up)
            ]
        );
        assert!(parser.feed_viewer(b"\x1b[A").is_empty());
        assert!(parser.feed_viewer(b"\x1b[5~").is_empty());
    }

    #[test]
    fn viewer_resolves_a_lone_escape_as_quit_but_keeps_split_reports() {
        let mut parser = SgrReader::new();
        assert!(parser.feed_viewer(b"\x1b").is_empty());
        assert!(parser.has_stalled_sequence());
        assert_eq!(parser.take_stalled_viewer(), vec![ViewerInput::Quit]);
        assert!(parser.take_stalled_viewer().is_empty());

        let mut split = SgrReader::new();
        assert!(split.feed_viewer(b"\x1b").is_empty());
        assert_eq!(
            split.feed_viewer(b"[<65;4;4M"),
            vec![ViewerInput::Scroll(Scroll::Down)],
            "a split wheel report is not mistaken for Escape"
        );
    }

    #[test]
    fn key_sequences_are_not_clicks() {
        // The panel takes no keys: an arrow key, a plain letter, and a
        // truncated mouse report all produce nothing and do not disturb a
        // later real click in the same buffer.
        let bytes = b"\x1b[Aq\x1b[<0;6\x1b[<0;9;2M";
        let clicks = SgrReader::clicks(bytes);
        assert_eq!(clicks, vec![Click { row: 1, col: 8 }]);
    }

    #[test]
    fn a_report_split_across_reads_is_kept_pending() {
        // A sustained wheel burst arrives in 256-byte reads that can end in
        // the middle of an SGR report. Feeding the stream in small chunks
        // must still yield every notch, in order.
        let stream = b"\x1b[<65;10;10M\x1b[<65;11;10M\x1b[<64;12;10M";
        let mut parser = SgrReader::new();
        let mut scrolls = Vec::new();
        for chunk in stream.chunks(5) {
            scrolls.extend(parser.feed_scrolls(chunk));
        }
        assert_eq!(
            scrolls,
            vec![Scroll::Down, Scroll::Down, Scroll::Up],
            "no notch lost at a chunk boundary"
        );
        assert_eq!(scrolls.len(), 3);
    }

    #[test]
    fn malformed_reports_are_dropped() {
        assert!(SgrReader::clicks(b"\x1b[<0;0;4M").is_empty(), "x=0");
        assert!(SgrReader::clicks(b"\x1b[<0;6;0M").is_empty(), "y=0");
        assert!(
            SgrReader::clicks(b"\x1b[<0;6;4;1M").is_empty(),
            "extra field"
        );
        assert!(SgrReader::clicks(b"\x1b[<a;b;cM").is_empty(), "not numeric");
    }

    #[test]
    fn the_live_cursor_is_hidden_and_restored_on_exit() {
        assert!(MOUSE_ON.ends_with(b"\x1b[?25l"));
        assert!(MOUSE_OFF.starts_with(b"\x1b[?25h"));
    }

    #[test]
    fn feed_inputs_preserves_clicks_and_wheel_order() {
        let mut parser = SgrReader::new();
        let inputs = parser.feed_inputs(b"\x1b[<0;6;4M\x1b[<65;6;4M\x1b[<64;6;4M");
        assert_eq!(
            inputs,
            vec![
                PanelInput::Click(Click { row: 3, col: 5 }),
                PanelInput::Scroll(Scroll::Down),
                PanelInput::Scroll(Scroll::Up),
            ]
        );
    }

    #[test]
    fn left_release_is_reported_and_other_releases_are_dropped() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"\x1b[<0;6;4m"),
            vec![PanelInput::Release]
        );
        assert!(SgrReader::clicks(b"\x1b[<0;6;4m").is_empty());
        assert!(SgrReader::scrolls(b"\x1b[<0;6;4m").is_empty());
        assert!(parser.feed_inputs(b"\x1b[<2;6;4m").is_empty(), "right");
        assert!(parser.feed_inputs(b"\x1b[<1;6;4m").is_empty(), "middle");
        assert!(parser.feed_inputs(b"\x1b[<32;6;4m").is_empty(), "motion");
    }

    #[test]
    fn motion_becomes_hover_not_click_or_scroll() {
        // 1003 motion with no button is SGR button 35.
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"\x1b[<35;7;5M"),
            vec![PanelInput::Hover(Click { row: 4, col: 6 })]
        );
        assert!(SgrReader::clicks(b"\x1b[<35;7;5M").is_empty());
        assert!(SgrReader::scrolls(b"\x1b[<35;7;5M").is_empty());
        // A drag (motion + left button, 32) is reported as a drag, not a
        // press, so the workspace pane can move its layer.
        assert_eq!(
            parser.feed_inputs(b"\x1b[<32;8;5M"),
            vec![PanelInput::Drag(Click { row: 4, col: 7 })]
        );
        assert!(SgrReader::clicks(b"\x1b[<32;8;5M").is_empty());
        assert!(SgrReader::scrolls(b"\x1b[<32;8;5M").is_empty());
    }

    #[test]
    fn focus_events_parse_in_and_out() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"\x1b[I\x1b[O"),
            vec![PanelInput::Focus(true), PanelInput::Focus(false)]
        );
        assert!(SgrReader::clicks(b"\x1b[I\x1b[O").is_empty());
        assert!(SgrReader::scrolls(b"\x1b[I\x1b[O").is_empty());
        // Split across reads.
        let mut split = SgrReader::new();
        assert!(split.feed_inputs(b"\x1b[").is_empty());
        assert_eq!(split.feed_inputs(b"O"), vec![PanelInput::Focus(false)]);
    }

    #[test]
    fn panel_keys_share_the_input_stream_with_mouse_reports() {
        let mut parser = SgrReader::new();
        let inputs = parser.feed_inputs(b"\x1b[A\x1b[B\x1bOA\x1b[5~\x1b[6~\x1b[<35;3;2M\r1nq");
        assert_eq!(
            inputs,
            vec![
                PanelInput::Key(Key::Up),
                PanelInput::Key(Key::Down),
                PanelInput::Key(Key::Up),
                PanelInput::Key(Key::PageUp),
                PanelInput::Key(Key::PageDown),
                PanelInput::Hover(Click { row: 1, col: 2 }),
                PanelInput::Key(Key::Enter),
                PanelInput::Key(Key::Char('1')),
                PanelInput::Key(Key::Char('n')),
                PanelInput::Key(Key::Char('q')),
            ]
        );
    }

    #[test]
    fn a_key_sequence_split_across_reads_is_kept_pending() {
        let mut parser = SgrReader::new();
        assert!(parser.feed_inputs(b"\x1b[").is_empty());
        assert_eq!(parser.feed_inputs(b"A"), vec![PanelInput::Key(Key::Up)]);
    }

    #[test]
    fn a_lone_escape_flushes_as_escape_without_waiting_for_another_key() {
        let mut parser = SgrReader::new();
        assert!(parser.feed_inputs(b"\x1b").is_empty());
        assert!(parser.has_stalled_sequence());
        assert_eq!(
            parser.take_stalled_inputs(),
            vec![PanelInput::Key(Key::Escape)]
        );
        assert!(!parser.has_stalled_sequence());
        assert!(parser.take_stalled_inputs().is_empty());
        // A pending escape followed by a report byte is still a key + input,
        // and a split CSI sequence is never mistaken for a lone escape.
        assert!(parser.feed_inputs(b"\x1b[").is_empty());
        assert!(!parser.has_stalled_sequence());
        assert_eq!(parser.feed_inputs(b"A"), vec![PanelInput::Key(Key::Up)]);
    }

    fn pending_parser() -> SgrReader {
        let mut parser = SgrReader::new();
        parser.set_background_pending(true);
        parser
    }

    #[test]
    fn osc11_replies_parse_as_background_only_while_a_query_is_pending() {
        // BEL-terminated 4-digit channels.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:0a0a/0a0a/0a0a\x07"),
            vec![PanelInput::Background((10, 10, 10))]
        );
        // ST-terminated, 1-digit channels.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:f/f/f\x1b\\"),
            vec![PanelInput::Background((255, 255, 255))]
        );
        // 2-digit channels.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:fa/f8/f0\x07"),
            vec![PanelInput::Background((250, 248, 240))]
        );
        // rgba: alpha is ignored.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgba:fdf6/e3e3/ffff/ffff\x07"),
            vec![PanelInput::Background((253, 227, 255))]
        );
        // A reply split across reads still parses, and nothing becomes a key.
        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]11;rgb:ffff/ff").is_empty());
        assert_eq!(
            parser.feed_inputs(b"ff/ffff\x1b\\"),
            vec![PanelInput::Background((255, 255, 255))]
        );
        // Garbage after a reply is parsed as the next input, not swallowed.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:ffff/ffff/ffff\x07x"),
            vec![
                PanelInput::Background((255, 255, 255)),
                PanelInput::Key(Key::Char('x')),
            ]
        );
        // The viewer reader also parses them and does not mistake them for q.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_viewer(b"\x1b]11;rgb:ffff/ffff/ffff\x07"),
            vec![ViewerInput::Background((255, 255, 255))]
        );
    }

    #[test]
    fn alt_bracket_without_a_pending_query_does_not_swallow_input() {
        let mut parser = SgrReader::new();
        assert_eq!(
            parser.feed_inputs(b"\x1b]"),
            vec![
                PanelInput::Key(Key::Escape),
                PanelInput::Key(Key::Char(']')),
            ]
        );
        assert_eq!(
            parser.feed_inputs(b"jjk\r"),
            vec![
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('k')),
                PanelInput::Key(Key::Enter),
            ]
        );
    }

    #[test]
    fn alt_bracket_while_pending_aborts_on_non_reply_bytes() {
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]jjk\r"),
            vec![
                PanelInput::Key(Key::Escape),
                PanelInput::Key(Key::Char(']')),
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('k')),
                PanelInput::Key(Key::Enter),
            ]
        );
    }

    #[test]
    fn pending_query_parses_keys_around_a_split_reply_and_clears_after_reply() {
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"j\x1b]11;rgb:ffff/ff"),
            vec![PanelInput::Key(Key::Char('j'))]
        );
        assert_eq!(
            parser.feed_inputs(b"ff/ffff\x07k"),
            vec![
                PanelInput::Background((255, 255, 255)),
                PanelInput::Key(Key::Char('k')),
            ]
        );
        // The reply cleared the pending flag, so ESC ] is normal input again.
        assert_eq!(
            parser.feed_inputs(b"\x1b]"),
            vec![
                PanelInput::Key(Key::Escape),
                PanelInput::Key(Key::Char(']')),
            ]
        );
    }

    #[test]
    fn complete_osc11_replies_are_consumed_even_without_a_pending_query() {
        let mut parser = SgrReader::new();
        assert!(
            parser
                .feed_inputs(b"\x1b]11;rgb:dddd/cccc/ffff\x1b\\")
                .is_empty()
        );
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:dddd/cccc/ffff\x07j"),
            vec![PanelInput::Key(Key::Char('j'))]
        );
        let mut parser = SgrReader::new();
        assert!(
            parser
                .feed_viewer(b"\x1b]11;rgb:dddd/cccc/ffff\x1b\\")
                .is_empty()
        );
    }

    #[test]
    fn garbage_after_osc11_prefix_is_dropped_and_following_keys_delivered() {
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;garbage\x07j"),
            vec![PanelInput::Key(Key::Char('j'))]
        );
        // An invalid reply byte drops only the partial reply bytes and is
        // itself delivered as normal input.
        let mut parser = pending_parser();
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;xjjk\r"),
            vec![
                PanelInput::Key(Key::Char('x')),
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('k')),
                PanelInput::Key(Key::Enter),
            ]
        );
    }

    #[test]
    fn held_osc11_partial_releases_keys_on_invalid_byte() {
        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]").is_empty());
        assert!(parser.feed_inputs(b"11;").is_empty());
        assert_eq!(
            parser.feed_inputs(b"jjk\r"),
            vec![
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('j')),
                PanelInput::Key(Key::Char('k')),
                PanelInput::Key(Key::Enter),
            ]
        );
    }

    #[test]
    fn osc11_partial_survives_500ms_gap_but_1_5s_gap_releases_following_keys() {
        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]11;rgb:ffff/ff").is_empty());
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(
            parser.feed_inputs(b"ff/ffff\x1b\\"),
            vec![PanelInput::Background((255, 255, 255))]
        );

        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]11;rgb:ff").is_empty());
        assert!(parser.poll_timeout(Instant::now()).is_some());
        assert!(
            parser
                .expire_stalled(Instant::now() + Duration::from_millis(1500))
                .is_empty()
        );
        assert_eq!(
            parser.feed_inputs(b"ff"),
            vec![
                PanelInput::Key(Key::Char('f')),
                PanelInput::Key(Key::Char('f')),
            ]
        );
    }

    #[test]
    fn outside_grace_a_fresh_partial_is_not_held() {
        let mut parser = SgrReader::new();
        let inputs = parser.feed_inputs(b"\x1b]11;rgb:ff");
        assert_eq!(
            inputs.first(),
            Some(&PanelInput::Key(Key::Escape)),
            "fresh partial outside grace must not be held"
        );
        assert!(inputs.len() > 1);
    }

    #[test]
    fn committed_osc11_partial_expires_silently_not_as_keys() {
        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]11;rgb:ff").is_empty());
        assert!(parser.poll_timeout(Instant::now()).is_some());
        assert!(
            parser
                .expire_stalled(Instant::now() + Duration::from_millis(1500))
                .is_empty()
        );
        assert_eq!(
            parser.feed_inputs(b"j"),
            vec![PanelInput::Key(Key::Char('j'))]
        );
    }

    #[test]
    fn bare_osc_start_keeps_the_40ms_fallback_and_alt_bracket_works() {
        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]").is_empty());
        assert!(parser.poll_timeout(Instant::now()).is_some());
        assert_eq!(
            parser.take_stalled_inputs(),
            vec![
                PanelInput::Key(Key::Escape),
                PanelInput::Key(Key::Char(']')),
            ]
        );
        // The query is still pending, so a real reply still parses.
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:ffff/ffff/ffff\x07"),
            vec![PanelInput::Background((255, 255, 255))]
        );
    }

    #[test]
    fn stalled_committed_partial_is_dropped_not_emitted() {
        let mut parser = pending_parser();
        assert!(parser.feed_inputs(b"\x1b]11;rgb:ff").is_empty());
        assert!(!parser.has_stalled_sequence());
        assert!(parser.poll_timeout(Instant::now()).is_some());
        assert!(
            parser
                .expire_stalled(Instant::now() + Duration::from_millis(1500))
                .is_empty()
        );
        // Still inside the grace window, a real reply parses normally.
        assert_eq!(
            parser.feed_inputs(b"\x1b]11;rgb:ffff/ffff/ffff\x07"),
            vec![PanelInput::Background((255, 255, 255))]
        );
    }

    #[test]
    fn mouse_mode_tracks_motion_and_resets_the_pointer() {
        // 1000/1002/1003 are mutually exclusive; the last mode set wins, so
        // the last tracking mode in MOUSE_ON must be 1003 (all motion).
        let modes: Vec<u16> = parse_decset_modes(MOUSE_ON);
        let last_tracking = modes
            .iter()
            .rev()
            .find(|mode| matches!(**mode, 1000 | 1002 | 1003))
            .copied();
        assert_eq!(last_tracking, Some(1003), "modes: {modes:?}");
        assert!(modes.contains(&1006), "SGR coordinates: {modes:?}");
        assert!(modes.contains(&1004), "focus events: {modes:?}");
        assert!(MOUSE_OFF.windows(8).any(|w| w == b"\x1b[?1002l"));
        assert!(MOUSE_OFF.windows(8).any(|w| w == b"\x1b[?1004l"));
        assert!(
            MOUSE_OFF
                .windows(b"\x1b]22;default\x1b\\".len())
                .any(|w| w == b"\x1b]22;default\x1b\\"),
            "leaving the panel must not leave a hand pointer behind"
        );
    }

    /// Parse every `ESC [ ? <mode> h` set in `bytes` in the order written.
    fn parse_decset_modes(bytes: &[u8]) -> Vec<u16> {
        let mut modes = Vec::new();
        let mut i = 0;
        while i + 3 < bytes.len() {
            if &bytes[i..i + 3] == b"\x1b[?" {
                let mut j = i + 3;
                let mut mode = 0u16;
                let mut digits = 0;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    mode = mode * 10 + u16::from(bytes[j] - b'0');
                    digits += 1;
                    j += 1;
                }
                if digits > 0 && j < bytes.len() && bytes[j] == b'h' {
                    modes.push(mode);
                    i = j + 1;
                    continue;
                }
            }
            i += 1;
        }
        modes
    }
}
