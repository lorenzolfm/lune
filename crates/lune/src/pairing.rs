use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use luned::api::{PairedDevice, StartPairingRequest, start_pairing_response};
pub use luned::devices::{DEVICES_MAX, DeviceId, LABEL_BYTES_MAX, sanitize_label};
use luned::keys::SingleKeyShortcuts;
use luned::log;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::oneshot;
use tokio_stream::StreamExt as _;

use crate::cadence::Cadence;
use crate::cursor::{self, CursorPlacement};
use crate::daemon;
use crate::devices_cli::pairing_url;
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::{self, PaneKey};
use crate::moonlight;
use crate::qr::{self, QrCode};
use crate::reach::{self, Luned};
use crate::sidebar::{ACCENT, ERROR, SpinnerFrame};

const MARGIN: u16 = 1;
const INNER_PAD_X: u16 = 4;
const CHROME_ROWS: u16 = 3;
const QR_GAP_ROWS: u16 = 1;
const TIMER_ROWS: u16 = 1;
const WIDTH_MIN: u16 = 34;
const WIDTH_MAX: u16 = 86;
const HEIGHT_MIN: u16 = 7;

const QR_DARK: Color = moonlight::foreign(0, 0, 0);
const QR_LIGHT: Color = moonlight::foreign(255, 255, 255);

const HOST_BYTES_MAX: usize = 256;
const TOKEN_BYTES_MAX: usize = 256;

const _: () = {
    assert!(WIDTH_MIN <= WIDTH_MAX);
    assert!(WIDTH_MIN > INNER_PAD_X);
    assert!(HEIGHT_MIN >= CHROME_ROWS + 2);
    assert!(DEVICES_MAX >= 16);
    assert!(LABEL_BYTES_MAX > 0);
    assert!(HOST_BYTES_MAX > 0);
    assert!(TOKEN_BYTES_MAX > 0);
    assert!(qr::RENDERED_WIDTH_MAX + (INNER_PAD_X as usize) <= (WIDTH_MAX as usize));
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedDevice {
    pub id: DeviceId,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRevokeOutcome {
    Removed,
    NotPaired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRevokeState {
    Removed,
    Failed,
}

#[must_use]
fn sanitize_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.len() <= LABEL_BYTES_MAX {
        return collapsed;
    }
    let mut end = LABEL_BYTES_MAX;
    while end > 0 && !collapsed.is_char_boundary(end) {
        end -= 1;
    }
    let truncated = collapsed[..end].trim_end().to_owned();
    assert!(truncated.len() <= LABEL_BYTES_MAX);
    truncated
}

#[derive(Clone, PartialEq, Eq)]
pub struct PairingUrl(String);

impl PairingUrl {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for PairingUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct StartedPairing {
    url: PairingUrl,
    ttl_seconds: NonZeroU32,
}

impl StartedPairing {
    pub fn parse(host: &str, token: &str, ttl_seconds: u32) -> Result<Self, String> {
        let host = host.trim();
        if !(1..=HOST_BYTES_MAX).contains(&host.len()) {
            return Err("pairing host is missing or too long".to_owned());
        }
        if host.chars().any(char::is_control) {
            return Err("pairing host contains control characters".to_owned());
        }
        let token = token.trim();
        if !(1..=TOKEN_BYTES_MAX).contains(&token.len()) {
            return Err("pairing token is missing or too long".to_owned());
        }
        if token.chars().any(char::is_control) {
            return Err("pairing token contains control characters".to_owned());
        }
        let ttl_seconds = NonZeroU32::new(ttl_seconds)
            .ok_or_else(|| "pairing ttl_seconds must be positive".to_owned())?;
        let url = pairing_url(host, token);
        assert!(url.starts_with("lune://pair?"));
        assert!(url.is_ascii());
        Ok(Self {
            url: PairingUrl(url),
            ttl_seconds,
        })
    }

    #[must_use]
    pub fn url(&self) -> &PairingUrl {
        &self.url
    }

    #[must_use]
    pub const fn ttl_seconds(&self) -> NonZeroU32 {
        self.ttl_seconds
    }
}

impl fmt::Debug for StartedPairing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StartedPairing")
            .field("url", &self.url)
            .field("ttl_seconds", &self.ttl_seconds)
            .finish()
    }
}

#[must_use]
pub fn parse_listed_devices(raw: Vec<PairedDevice>) -> Vec<ListedDevice> {
    let total = raw.len();
    let mut devices = Vec::with_capacity(total.min(DEVICES_MAX));
    let mut dropped = 0usize;
    for item in raw.into_iter().take(DEVICES_MAX) {
        match DeviceId::parse(&item.id) {
            Ok(id) => devices.push(ListedDevice {
                id,
                label: sanitize_label(&item.label),
            }),
            Err(why) => {
                dropped += 1;
                if dropped == 1 {
                    log::say(&format!("pairing: ignored malformed device entry: {why}"));
                }
            }
        }
    }
    if dropped > 1 {
        log::say(&format!(
            "pairing: ignored {dropped} malformed device entries in total"
        ));
    }
    if total > DEVICES_MAX {
        log::say(&format!(
            "pairing: truncated {total} paired devices to {DEVICES_MAX}"
        ));
    }
    assert!(devices.len() <= DEVICES_MAX);
    devices
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PairingId(NonZeroU64);

impl PairingId {
    #[must_use]
    pub fn next(counter: &mut u64) -> Self {
        *counter = counter
            .checked_add(1)
            .expect("pairing session id never overflows u64");
        Self(NonZeroU64::new(*counter).expect("incremented pairing id is non-zero"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingUpdate {
    Started(StartedPairing),
    Claimed(ListedDevice),
    Expired,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Close,
    Retry,
    YankUrl(PairingUrl),
}

enum PairingState {
    Starting,
    Ready {
        url: PairingUrl,
        qr: Result<QrCode, String>,
        started_at: Instant,
        expires_at: Instant,
    },
    Claimed(ListedDevice),
    Expired,
    Failed(String),
}

impl fmt::Debug for PairingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("Starting"),
            Self::Ready {
                url,
                qr,
                started_at,
                expires_at,
            } => f
                .debug_struct("Ready")
                .field("url", url)
                .field("qr_ok", &qr.is_ok())
                .field("started_at", started_at)
                .field("expires_at", expires_at)
                .finish(),
            Self::Claimed(device) => f.debug_tuple("Claimed").field(device).finish(),
            Self::Expired => f.write_str("Expired"),
            Self::Failed(why) => f.debug_tuple("Failed").field(why).finish(),
        }
    }
}

#[derive(Debug)]
pub struct PairingModal {
    id: PairingId,
    state: PairingState,
}

impl PairingModal {
    #[must_use]
    pub fn open(id: PairingId) -> Self {
        Self {
            id,
            state: PairingState::Starting,
        }
    }

    #[must_use]
    pub const fn id(&self) -> PairingId {
        self.id
    }

    pub fn restart(&mut self, id: PairingId) {
        assert_ne!(id, self.id, "restarting a pairing modal allocates a new id");
        self.id = id;
        self.state = PairingState::Starting;
    }

    pub fn apply_update(&mut self, id: PairingId, update: PairingUpdate, now: Instant) -> bool {
        if id != self.id {
            return false;
        }
        let next = match (&self.state, update) {
            (PairingState::Starting, PairingUpdate::Started(started)) => {
                let qr = QrCode::encode(started.url.as_str().as_bytes());
                let expires_at = now
                    .checked_add(Duration::from_secs(u64::from(started.ttl_seconds.get())))
                    .unwrap_or(now);
                assert!(expires_at >= now);
                PairingState::Ready {
                    url: started.url,
                    qr,
                    started_at: now,
                    expires_at,
                }
            }
            (PairingState::Ready { .. }, PairingUpdate::Claimed(device)) => {
                PairingState::Claimed(ListedDevice {
                    id: device.id,
                    label: sanitize_label(&device.label),
                })
            }
            (PairingState::Ready { .. }, PairingUpdate::Expired) => PairingState::Expired,
            (PairingState::Starting | PairingState::Ready { .. }, PairingUpdate::Failed(why)) => {
                PairingState::Failed(sanitize_text(&why))
            }
            (
                PairingState::Starting
                | PairingState::Ready { .. }
                | PairingState::Claimed(_)
                | PairingState::Expired
                | PairingState::Failed(_),
                _,
            ) => return false,
        };
        self.state = next;
        true
    }

    #[must_use]
    pub fn key(&self, key: &KeyEvent, shortcuts: SingleKeyShortcuts) -> Keyed {
        if key.kind == KeyEventKind::Release {
            return Keyed::Nothing;
        }
        match PaneKey::of(key, shortcuts) {
            PaneKey::Bare(KeyCode::Esc) | PaneKey::Ctrl('c') | PaneKey::Shortcut('q') => {
                Keyed::Close
            }
            PaneKey::Shortcut('y' | 'c') | PaneKey::Ctrl('y') => match &self.state {
                PairingState::Ready { url, .. } => Keyed::YankUrl(url.clone()),
                PairingState::Starting
                | PairingState::Claimed(_)
                | PairingState::Expired
                | PairingState::Failed(_) => Keyed::Nothing,
            },
            PaneKey::Shortcut('r') | PaneKey::Ctrl('r') => match &self.state {
                PairingState::Expired | PairingState::Failed(_) => Keyed::Retry,
                PairingState::Starting | PairingState::Ready { .. } | PairingState::Claimed(_) => {
                    Keyed::Nothing
                }
            },
            PaneKey::Bare(KeyCode::Enter) => match &self.state {
                PairingState::Claimed(_) => Keyed::Close,
                PairingState::Expired | PairingState::Failed(_) => Keyed::Retry,
                PairingState::Starting | PairingState::Ready { .. } => Keyed::Nothing,
            },
            PaneKey::Bare(_) | PaneKey::Shortcut(_) | PaneKey::Ctrl(_) | PaneKey::Other => {
                Keyed::Nothing
            }
        }
    }

    pub fn draw(
        &self,
        buffer: &mut Buffer,
        over: Rect,
        now: Instant,
        wall: SystemTime,
        shortcuts: SingleKeyShortcuts,
        colourless: bool,
    ) -> (Cadence, Option<CursorPlacement>) {
        let mut cadence = Cadence::default();
        if over.width < 10 || over.height < HEIGHT_MIN {
            return (cadence, None);
        }

        let max_w = over.width.saturating_sub(MARGIN * 2).max(10);
        let max_h = over.height.saturating_sub(MARGIN * 2).max(HEIGHT_MIN);

        let (desired_w, desired_h) = match &self.state {
            PairingState::Ready {
                qr: Ok(qr), url, ..
            } if !colourless => {
                let qr_w = u16::try_from(qr.rendered_width()).expect("qr width fits in u16");
                let qr_h = u16::try_from(qr.rendered_height()).expect("qr height fits in u16");
                let url_str = url.as_str();
                let url_w = u16::try_from(url_str.len()).unwrap_or(WIDTH_MAX);
                let w = qr_w
                    .max(url_w)
                    .saturating_add(INNER_PAD_X)
                    .clamp(WIDTH_MIN, WIDTH_MAX);
                let effective_inner = usize::from(w.min(max_w).saturating_sub(INNER_PAD_X)).max(1);
                let url_rows = u16::try_from(
                    menu::wrap(url_str, effective_inner, Style::default())
                        .len()
                        .max(1),
                )
                .unwrap_or(u16::MAX);
                let h = qr_h
                    .saturating_add(QR_GAP_ROWS)
                    .saturating_add(url_rows)
                    .saturating_add(TIMER_ROWS)
                    .saturating_add(CHROME_ROWS);
                (w, h)
            }
            PairingState::Ready { url, qr, .. } => {
                let url_str = url.as_str();
                let url_w = u16::try_from(url_str.len()).unwrap_or(WIDTH_MAX);
                let w = url_w
                    .saturating_add(INNER_PAD_X)
                    .clamp(WIDTH_MIN, WIDTH_MAX);
                let effective_inner = usize::from(w.min(max_w).saturating_sub(INNER_PAD_X)).max(1);
                let hint = fallback_hint(colourless, qr, url_str);
                let hint_rows =
                    u16::try_from(menu::wrap(&hint, effective_inner, Style::default()).len())
                        .unwrap_or(u16::MAX);
                let url_rows = u16::try_from(
                    menu::wrap(url_str, effective_inner, Style::default())
                        .len()
                        .max(1),
                )
                .unwrap_or(u16::MAX);
                let h = hint_rows
                    .saturating_add(url_rows)
                    .saturating_add(TIMER_ROWS)
                    .saturating_add(CHROME_ROWS)
                    .max(HEIGHT_MIN);
                (w, h)
            }
            PairingState::Starting => (48, 7),
            PairingState::Claimed(_) => (56, 8),
            PairingState::Expired => (54, 8),
            PairingState::Failed(_) => (64, 10),
        };

        let width = desired_w.min(max_w);
        let height = desired_h.min(max_h);
        let x = over.x + (over.width.saturating_sub(width)) / 2;
        let y = over.y + (over.height.saturating_sub(height)) / 2;
        let box_rect = Rect::new(x, y, width, height);
        assert!(box_rect.width >= 10);
        assert!(box_rect.height >= HEIGHT_MIN);

        let background = Style::new().bg(moonlight::LIFTED).fg(moonlight::TEXT);
        buffer.set_style(box_rect, background);
        for row in box_rect.y..box_rect.y + box_rect.height {
            for col in box_rect.x..box_rect.x + box_rect.width {
                if let Some(cell) = buffer.cell_mut((col, row)) {
                    cell.set_symbol(" ").set_style(background);
                }
            }
        }
        draw_border(buffer, box_rect);

        let inner_x = box_rect.x + 2;
        let inner_width = box_rect.width.saturating_sub(INNER_PAD_X);
        let inner_width_usize = usize::from(inner_width);
        let title = " Pair Phone ";
        buffer.set_stringn(
            box_rect.x + 2,
            box_rect.y,
            title,
            inner_width_usize,
            Style::new()
                .bg(moonlight::LIFTED)
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        );

        let body_top = box_rect.y + 1;
        let footer_y = box_rect.y + box_rect.height - 2;
        let body_rows = footer_y.saturating_sub(body_top);
        assert!(footer_y > body_top);
        assert!(body_rows > 0);

        let focus_y = match &self.state {
            PairingState::Starting => {
                cadence.spin();
                let spin = SpinnerFrame::at(wall).glyph();
                let line = Line::from(Span::styled(
                    format!("{spin} Starting pairing session…"),
                    moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                ));
                let row = body_top + body_rows / 2;
                buffer.set_line(inner_x, row, &line, inner_width);
                draw_footer_actions(buffer, inner_x, footer_y, inner_width, &[("Esc", "cancel")]);
                row
            }
            PairingState::Ready {
                url,
                qr,
                started_at,
                expires_at,
            } => {
                let remaining = expires_at.saturating_duration_since(now);
                if remaining > Duration::ZERO {
                    cadence.every_second(*started_at, now);
                }
                let rem_secs = remaining.as_secs();
                let minutes = rem_secs / 60;
                let seconds = rem_secs % 60;
                let status_text =
                    format!("Expires in {minutes}m {seconds:02}s · Waiting for phone to claim…");
                let url_str = url.as_str();
                let url_lines = menu::wrap(
                    url_str,
                    inner_width_usize,
                    moonlight::on(ACCENT, moonlight::LIFTED),
                );
                let url_rows = u16::try_from(url_lines.len()).unwrap_or(u16::MAX);

                let qr_fits = if colourless {
                    false
                } else if let Ok(code) = qr {
                    let qr_w = u16::try_from(code.rendered_width()).expect("qr width fits in u16");
                    let qr_h =
                        u16::try_from(code.rendered_height()).expect("qr height fits in u16");
                    let needed_body_rows = qr_h
                        .saturating_add(QR_GAP_ROWS)
                        .saturating_add(url_rows)
                        .saturating_add(TIMER_ROWS);
                    inner_width >= qr_w && body_rows >= needed_body_rows
                } else {
                    false
                };

                let focus_y = if let (Ok(code), true) = (qr, qr_fits) {
                    let qr_w = u16::try_from(code.rendered_width()).expect("qr width fits in u16");
                    let qr_h =
                        u16::try_from(code.rendered_height()).expect("qr height fits in u16");
                    assert!(qr_w <= inner_width);
                    assert!(qr_h <= body_rows);
                    let qr_x = inner_x + (inner_width.saturating_sub(qr_w)) / 2;
                    let qr_style = Style::new().fg(QR_DARK).bg(QR_LIGHT);
                    for cell_row in 0..code.rendered_height() {
                        let y_pos = body_top + u16::try_from(cell_row).expect("qr row fits in u16");
                        for col in 0..code.rendered_width() {
                            let x_pos = qr_x + u16::try_from(col).expect("qr col fits in u16");
                            if let Some(cell) = buffer.cell_mut((x_pos, y_pos)) {
                                let glyph =
                                    qr::half_block_char(code.half_block_pair(cell_row, col));
                                let mut buf = [0u8; 4];
                                cell.set_symbol(glyph.encode_utf8(&mut buf))
                                    .set_style(qr_style);
                            }
                        }
                    }
                    let url_y = body_top + qr_h + QR_GAP_ROWS;
                    let mut row_y = url_y;
                    for line in &url_lines {
                        if row_y >= footer_y {
                            break;
                        }
                        buffer.set_line(inner_x, row_y, line, inner_width);
                        row_y += 1;
                    }
                    if row_y < footer_y {
                        let timer_line = Line::from(Span::styled(
                            status_text,
                            moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                        ));
                        buffer.set_line(inner_x, row_y, &timer_line, inner_width);
                    }
                    assert!(url_y >= body_top + qr_h);
                    assert!(url_y < footer_y);
                    url_y
                } else {
                    let hint = fallback_hint(colourless, qr, url_str);
                    let mut row_y = body_top;
                    for line in menu::wrap(
                        &hint,
                        inner_width_usize,
                        moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                    ) {
                        if row_y >= footer_y {
                            break;
                        }
                        buffer.set_line(inner_x, row_y, &line, inner_width);
                        row_y += 1;
                    }
                    for line in &url_lines {
                        if row_y >= footer_y {
                            break;
                        }
                        buffer.set_line(inner_x, row_y, line, inner_width);
                        row_y += 1;
                    }
                    if row_y < footer_y {
                        let timer_line = Line::from(Span::styled(
                            status_text,
                            moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                        ));
                        buffer.set_line(inner_x, row_y, &timer_line, inner_width);
                    }
                    body_top
                };

                let copy_key = shortcut_or_ctrl('y', "Ctrl+y", shortcuts);
                draw_footer_actions(
                    buffer,
                    inner_x,
                    footer_y,
                    inner_width,
                    &[(&copy_key, "copy link"), ("Esc", "cancel")],
                );
                focus_y
            }
            PairingState::Claimed(device) => {
                let text = if device.label.is_empty() {
                    format!("Paired {}.", device.id)
                } else {
                    format!("Paired {} ({}).", device.id, device.label)
                };
                let wrapped = menu::wrap(
                    &text,
                    inner_width_usize,
                    moonlight::on(ACCENT, moonlight::LIFTED).add_modifier(Modifier::BOLD),
                );
                for (offset, line) in wrapped.into_iter().take(usize::from(body_rows)).enumerate() {
                    let row_y = body_top + u16::try_from(offset).expect("row offset fits in u16");
                    buffer.set_line(inner_x, row_y, &line, inner_width);
                }
                draw_footer_actions(
                    buffer,
                    inner_x,
                    footer_y,
                    inner_width,
                    &[("Enter", "done"), ("Esc", "close")],
                );
                body_top
            }
            PairingState::Expired => {
                let line = Line::from(Span::styled(
                    "Pairing token expired.",
                    moonlight::on(ERROR, moonlight::LIFTED),
                ));
                buffer.set_line(inner_x, body_top, &line, inner_width);
                let retry_key = shortcut_or_ctrl('r', "Ctrl+r", shortcuts);
                draw_footer_actions(
                    buffer,
                    inner_x,
                    footer_y,
                    inner_width,
                    &[(&retry_key, "retry"), ("Esc", "close")],
                );
                body_top
            }
            PairingState::Failed(why) => {
                let wrapped = menu::wrap(
                    why,
                    inner_width_usize,
                    moonlight::on(ERROR, moonlight::LIFTED),
                );
                let has_body = !wrapped.is_empty();
                for (offset, line) in wrapped.into_iter().take(usize::from(body_rows)).enumerate() {
                    let row_y = body_top + u16::try_from(offset).expect("row offset fits in u16");
                    buffer.set_line(inner_x, row_y, &line, inner_width);
                }
                let retry_key = shortcut_or_ctrl('r', "Ctrl+r", shortcuts);
                draw_footer_actions(
                    buffer,
                    inner_x,
                    footer_y,
                    inner_width,
                    &[(&retry_key, "retry"), ("Esc", "close")],
                );
                if has_body { body_top } else { footer_y }
            }
        };

        assert!(focus_y >= body_top);
        assert!(focus_y <= footer_y);
        let content = cursor::box_content(box_rect);
        let cursor = cursor::navigation_on_row(buffer, content, focus_y)
            .expect("non-empty pairing modal box places a navigation cursor");
        assert_eq!(cursor.position.y, focus_y);
        assert!(content.contains(cursor.position));
        (cadence, Some(cursor))
    }
}

fn fallback_hint(colourless: bool, qr: &Result<QrCode, String>, url: &str) -> String {
    if colourless {
        return "QR code omitted because NO_COLOR is set. Open link:".to_owned();
    }
    match qr {
        Ok(code) => {
            let (need_w, need_h) = min_viewport_for_qr(code, url);
            format!("Viewport too small for QR code (need {need_w}×{need_h}). Resize or open link:")
        }
        Err(why) => format!("Could not encode QR code ({why}). Open link:"),
    }
}

fn min_viewport_for_qr(code: &QrCode, url: &str) -> (u16, u16) {
    let qr_w = u16::try_from(code.rendered_width()).expect("qr width fits in u16");
    let qr_h = u16::try_from(code.rendered_height()).expect("qr height fits in u16");
    assert!(qr_w > 0);
    assert!(qr_h > 0);
    let box_w = qr_w.saturating_add(INNER_PAD_X).max(WIDTH_MIN);
    let min_inner = usize::from(box_w.saturating_sub(INNER_PAD_X)).max(1);
    let url_rows = u16::try_from(menu::wrap(url, min_inner, Style::default()).len().max(1))
        .unwrap_or(u16::MAX);
    let need_w = box_w.saturating_add(MARGIN * 2);
    let need_h = qr_h
        .saturating_add(QR_GAP_ROWS)
        .saturating_add(url_rows)
        .saturating_add(TIMER_ROWS)
        .saturating_add(CHROME_ROWS)
        .saturating_add(MARGIN * 2);
    (need_w, need_h)
}

fn shortcut_or_ctrl(plain: char, ctrl: &'static str, shortcuts: SingleKeyShortcuts) -> String {
    menu::pane_key_label(plain, shortcuts).unwrap_or_else(|| ctrl.to_owned())
}

fn draw_footer_actions(buffer: &mut Buffer, x: u16, y: u16, width: u16, actions: &[(&str, &str)]) {
    assert_ne!(actions, []);
    let mut spans = Vec::with_capacity(actions.len() * 3);
    for (index, (key, label)) in actions.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                "  ",
                moonlight::on(moonlight::MUTE, moonlight::LIFTED),
            ));
        }
        spans.push(Span::styled(
            (*key).to_owned(),
            moonlight::on(ACCENT, moonlight::LIFTED),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            moonlight::on(moonlight::MUTE, moonlight::LIFTED),
        ));
    }
    let line = Line::from(spans);
    buffer.set_line(x, y, &line, width);
}

fn draw_border(buffer: &mut Buffer, area: Rect) {
    assert!(area.width >= 2);
    assert!(area.height >= 2);
    let style = Style::new().bg(moonlight::LIFTED).fg(menu::BOX_EDGE);
    let left = area.x;
    let right = area.x + area.width - 1;
    let top = area.y;
    let bottom = area.y + area.height - 1;
    if let Some(cell) = buffer.cell_mut((left, top)) {
        cell.set_symbol("╭").set_style(style);
    }
    if let Some(cell) = buffer.cell_mut((right, top)) {
        cell.set_symbol("╮").set_style(style);
    }
    if let Some(cell) = buffer.cell_mut((left, bottom)) {
        cell.set_symbol("╰").set_style(style);
    }
    if let Some(cell) = buffer.cell_mut((right, bottom)) {
        cell.set_symbol("╯").set_style(style);
    }
    for col in left + 1..right {
        if let Some(cell) = buffer.cell_mut((col, top)) {
            cell.set_symbol("─").set_style(style);
        }
        if let Some(cell) = buffer.cell_mut((col, bottom)) {
            cell.set_symbol("─").set_style(style);
        }
    }
    for row in top + 1..bottom {
        if let Some(cell) = buffer.cell_mut((left, row)) {
            cell.set_symbol("│").set_style(style);
        }
        if let Some(cell) = buffer.cell_mut((right, row)) {
            cell.set_symbol("│").set_style(style);
        }
    }
}

pub fn start_pairing(folder: &Path, id: PairingId, events: &Events) -> oneshot::Sender<()> {
    let (cancel_tx, mut cancel_rx) = oneshot::channel();
    let folder = folder.to_owned();
    let to_loop = events.to_loop();
    luned::tasks::shared().spawn(async move {
        let daemon = tokio::select! {
            _ = &mut cancel_rx => return,
            reached = daemon::current(&folder) => match reached {
                Ok(current) => current.daemon,
                Err(why) => {
                    to_loop.deliver(Event::Pairing {
                        id,
                        update: PairingUpdate::Failed(why),
                    });
                    return;
                }
            },
        };

        let mut stream = tokio::select! {
            _ = &mut cancel_rx => return,
            opened = daemon.start_pairing(daemon::ASKING, StartPairingRequest {}) => match opened {
                Ok(stream) => stream,
                Err(why) => {
                    to_loop.deliver(Event::Pairing {
                        id,
                        update: PairingUpdate::Failed(why.to_string()),
                    });
                    return;
                }
            },
        };

        let first = tokio::select! {
            _ = &mut cancel_rx => {
                drop(stream);
                return;
            }
            item = stream.next() => item,
        };
        match first {
            Some(Ok(message)) => {
                if let Some(start_pairing_response::Event::Started(started)) = message.event {
                    match StartedPairing::parse(&started.host, &started.token, started.ttl_seconds)
                    {
                        Ok(parsed) => {
                            to_loop.deliver(Event::Pairing {
                                id,
                                update: PairingUpdate::Started(parsed),
                            });
                        }
                        Err(why) => {
                            to_loop.deliver(Event::Pairing {
                                id,
                                update: PairingUpdate::Failed(why),
                            });
                            return;
                        }
                    }
                } else {
                    to_loop.deliver(Event::Pairing {
                        id,
                        update: PairingUpdate::Failed(
                            "unexpected pairing start event from luned".to_owned(),
                        ),
                    });
                    return;
                }
            }
            Some(Err(status)) => {
                to_loop.deliver(Event::Pairing {
                    id,
                    update: PairingUpdate::Failed(status.message().to_owned()),
                });
                return;
            }
            None => {
                to_loop.deliver(Event::Pairing {
                    id,
                    update: PairingUpdate::Failed(
                        "pairing session ended before starting".to_owned(),
                    ),
                });
                return;
            }
        }

        let terminal = tokio::select! {
            _ = &mut cancel_rx => {
                drop(stream);
                return;
            }
            item = stream.next() => item,
        };
        let update = match terminal {
            Some(Ok(message)) => match message.event {
                Some(start_pairing_response::Event::Claimed(device)) => {
                    match DeviceId::parse(&device.id) {
                        Ok(device_id) => PairingUpdate::Claimed(ListedDevice {
                            id: device_id,
                            label: sanitize_label(&device.label),
                        }),
                        Err(why) => {
                            PairingUpdate::Failed(format!("invalid paired device id: {why}"))
                        }
                    }
                }
                Some(start_pairing_response::Event::Expired(())) => PairingUpdate::Expired,
                _ => PairingUpdate::Failed("unexpected pairing outcome from luned".to_owned()),
            },
            Some(Err(status)) => PairingUpdate::Failed(status.message().to_owned()),
            None => PairingUpdate::Failed("pairing session ended unexpectedly".to_owned()),
        };
        to_loop.deliver(Event::Pairing { id, update });
    });
    cancel_tx
}

pub fn revoke_device(
    folder: &Path,
    id: DeviceId,
    label: String,
    events: &Events,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let folder = folder.to_owned();
    let target_id = id.clone();
    slot.run_due(
        events,
        move |result| Event::DeviceRevoked {
            id: target_id,
            label,
            result,
        },
        move |due| {
            due.pay(
                Luned::at(&folder, &Machine::Local, reach::ANSWER)
                    .and_then(|mut luned| luned.revoke_device(&id)),
            );
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyModifiers;

    use super::*;

    fn next_id(counter: &mut u64) -> PairingId {
        PairingId::next(counter)
    }

    fn buffer_text(buffer: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if let Some(cell) = buffer.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn renders_qr_with_explicit_rgb_black_and_white_and_wraps_long_url() {
        let mut counter = 0;
        let id = next_id(&mut counter);
        let mut modal = PairingModal::open(id);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let host = "lorenzos-macbook-pro.tail12345.ts.net";
        let token = "abcdefghijklmnopqrstuvwxyz012345";
        let started = StartedPairing::parse(host, token, 300).unwrap();
        assert!(modal.apply_update(id, PairingUpdate::Started(started), now));

        let area = Rect::new(0, 0, 100, 40);
        let mut buffer = Buffer::empty(area);
        let (cadence, cursor) = modal.draw(
            &mut buffer,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        assert!(!cadence.spinning());
        assert!(cursor.is_some());

        let mut qr_cells = 0usize;
        for y in 0..area.height {
            for x in 0..area.width {
                let cell = buffer.cell((x, y)).unwrap();
                if cell.fg == QR_DARK && cell.bg == QR_LIGHT {
                    qr_cells += 1;
                    assert!(
                        matches!(cell.symbol(), "█" | "▀" | "▄" | " "),
                        "unexpected QR cell symbol {:?}",
                        cell.symbol()
                    );
                }
            }
        }
        let url = pairing_url(host, token);
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        assert_eq!(qr_cells, qr.rendered_width() * qr.rendered_height());

        let rendered = buffer_text(&buffer);
        assert!(rendered.contains("Expires in 5m 00s"));
        assert!(rendered.contains("lune://pair?host=lorenzos-macbook-pro"));
        assert!(
            rendered.contains(&token[token.len() - 8..]),
            "wrapped URL must preserve the token tail: {rendered}"
        );
    }

    #[test]
    fn omits_qr_grid_under_no_color_and_on_small_viewport_with_exact_resize_hint() {
        let mut counter = 0;
        let id = next_id(&mut counter);
        let mut modal = PairingModal::open(id);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let host = "mac.tail1234.ts.net";
        let token = "abcdefghijklmnopqrstuvwxyz012345";
        let started = StartedPairing::parse(host, token, 300).unwrap();
        modal.apply_update(id, PairingUpdate::Started(started), now);

        let large = Rect::new(0, 0, 100, 40);
        let mut no_color_buf = Buffer::empty(large);
        let (_, no_color_cursor) = modal.draw(
            &mut no_color_buf,
            large,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            true,
        );
        assert!(no_color_cursor.is_some());
        for y in 0..large.height {
            for x in 0..large.width {
                let cell = no_color_buf.cell((x, y)).unwrap();
                assert!(
                    !(cell.fg == QR_DARK && cell.bg == QR_LIGHT),
                    "NO_COLOR must not paint QR colors"
                );
            }
        }
        let no_color_text = buffer_text(&no_color_buf);
        assert!(no_color_text.contains("NO_COLOR"), "{no_color_text}");
        assert!(no_color_text.contains("lune://pair?"), "{no_color_text}");

        let small = Rect::new(0, 0, 40, 12);
        let mut small_buf = Buffer::empty(small);
        let (_, small_cursor) = modal.draw(
            &mut small_buf,
            small,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        assert!(small_cursor.is_some());
        for y in 0..small.height {
            for x in 0..small.width {
                let cell = small_buf.cell((x, y)).unwrap();
                assert!(
                    !(cell.fg == QR_DARK && cell.bg == QR_LIGHT),
                    "must not draw clipped QR cells on small viewport"
                );
            }
        }
        let small_text = buffer_text(&small_buf);
        assert!(small_text.contains("too small"), "{small_text}");
        assert!(small_text.contains("lune://pair?"), "{small_text}");

        let url = pairing_url(host, token);
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        let (need_w, need_h) = min_viewport_for_qr(&qr, &url);
        let exact = Rect::new(0, 0, need_w, need_h);
        let mut exact_buf = Buffer::empty(exact);
        let (_, exact_cursor) = modal.draw(
            &mut exact_buf,
            exact,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        assert!(exact_cursor.is_some());
        let exact_qr_cells = exact
            .positions()
            .filter(|pos| {
                let cell = exact_buf.cell(*pos).unwrap();
                cell.fg == QR_DARK && cell.bg == QR_LIGHT
            })
            .count();
        assert_eq!(exact_qr_cells, qr.rendered_width() * qr.rendered_height());
    }

    #[test]
    fn enforces_state_transitions_redacts_debug_and_respects_single_key_shortcuts() {
        let mut counter = 0;
        let id1 = next_id(&mut counter);
        let id2 = next_id(&mut counter);
        let mut modal = PairingModal::open(id1);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;

        let node1 = DeviceId::parse("node1").unwrap();
        assert!(!modal.apply_update(id2, PairingUpdate::Expired, now));
        assert!(
            !modal.apply_update(
                id1,
                PairingUpdate::Claimed(ListedDevice {
                    id: node1.clone(),
                    label: "iPhone".to_owned(),
                }),
                now,
            ),
            "Starting must not jump directly to Claimed"
        );
        assert!(
            !modal.apply_update(id1, PairingUpdate::Expired, now),
            "Starting must not jump directly to Expired"
        );

        let started_update = PairingUpdate::Started(
            StartedPairing::parse("mac.tail1.ts.net", "supersecrettoken123456", 120).unwrap(),
        );
        let update_debug = format!("{started_update:?}");
        assert!(!update_debug.contains("supersecrettoken123456"));
        assert!(update_debug.contains("<redacted>"));

        assert!(modal.apply_update(
            id1,
            PairingUpdate::Failed("Tailscale is not ready for pairing: logged out".to_owned()),
            now,
        ));
        assert!(
            !modal.apply_update(id1, started_update.clone(), now),
            "terminal Failed state must ignore subsequent updates"
        );

        assert_eq!(
            modal.key(
                &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled,
            ),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(
                &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                SingleKeyShortcuts::Disabled,
            ),
            Keyed::Retry
        );
        assert_eq!(
            modal.key(
                &KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            Keyed::Retry
        );

        modal.restart(id2);
        assert!(modal.apply_update(id2, started_update, now));
        let modal_debug = format!("{modal:?}");
        assert!(!modal_debug.contains("supersecrettoken123456"));
        assert!(modal_debug.contains("<redacted>"));

        let expected_url =
            PairingUrl("lune://pair?host=mac.tail1.ts.net&token=supersecrettoken123456".to_owned());
        assert_eq!(
            modal.key(
                &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled,
            ),
            Keyed::Nothing
        );
        let ctrl_y = modal.key(
            &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
            SingleKeyShortcuts::Disabled,
        );
        assert!(!format!("{ctrl_y:?}").contains("supersecrettoken123456"));
        assert_eq!(ctrl_y, Keyed::YankUrl(expected_url.clone()));
        assert_eq!(
            modal.key(
                &KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
                SingleKeyShortcuts::Enabled,
            ),
            Keyed::YankUrl(expected_url)
        );
        assert_eq!(
            modal.key(
                &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                SingleKeyShortcuts::Disabled,
            ),
            Keyed::Close
        );

        assert!(modal.apply_update(
            id2,
            PairingUpdate::Claimed(ListedDevice {
                id: node1,
                label: "iPhone".to_owned(),
            }),
            now,
        ));
        assert!(
            !modal.apply_update(id2, PairingUpdate::Expired, now),
            "terminal Claimed state must ignore subsequent updates"
        );
        let area = Rect::new(0, 0, 80, 20);
        let mut claimed_buf = Buffer::empty(area);
        let (_, claimed_cursor) = modal.draw(
            &mut claimed_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        assert!(claimed_cursor.is_some());
        assert!(buffer_text(&claimed_buf).contains("Paired node1 (iPhone)."));
    }

    #[test]
    fn draw_places_navigation_cursor_in_every_state_outside_qr_and_none_when_undersized() {
        use crate::cursor::CursorRole;

        let mut counter = 0;
        let id = next_id(&mut counter);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        let area = Rect::new(0, 0, 100, 40);

        let starting = PairingModal::open(id);
        let mut starting_buf = Buffer::empty(area);
        let (_, starting_cursor) = starting.draw(
            &mut starting_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let starting_cursor = starting_cursor.expect("Starting places a cursor");
        assert_eq!(starting_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(starting_cursor.position));

        for undersized in [
            Rect::new(0, 0, 9, 20),
            Rect::new(0, 0, 40, HEIGHT_MIN - 1),
            Rect::new(0, 0, 0, 0),
        ] {
            let mut buf = Buffer::empty(undersized);
            let (_, cursor) = starting.draw(
                &mut buf,
                undersized,
                now,
                wall,
                SingleKeyShortcuts::Enabled,
                false,
            );
            assert_eq!(cursor, None, "undersized {undersized:?} returns None");
        }

        let host = "mac.tail1234.ts.net";
        let token = "abcdefghijklmnopqrstuvwxyz012345";
        let started = StartedPairing::parse(host, token, 300).unwrap();

        let mut ready = PairingModal::open(id);
        assert!(ready.apply_update(id, PairingUpdate::Started(started.clone()), now));

        let mut qr_buf = Buffer::empty(area);
        let (_, qr_cursor) = ready.draw(
            &mut qr_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let qr_cursor = qr_cursor.expect("Ready QR places a cursor");
        assert_eq!(qr_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(qr_cursor.position));
        let cursor_cell = qr_buf.cell(qr_cursor.position).unwrap();
        assert!(
            !(cursor_cell.fg == QR_DARK && cursor_cell.bg == QR_LIGHT),
            "Ready QR cursor must not land on a QR cell"
        );
        let mut cursor_row = String::new();
        for x in area.left()..area.right() {
            cursor_row.push_str(qr_buf.cell((x, qr_cursor.position.y)).unwrap().symbol());
        }
        assert!(
            cursor_row.contains("lune://pair?"),
            "Ready QR cursor row should be the URL row: {cursor_row:?}"
        );

        let offset_over = Rect::new(20, 2, 80, 36);
        let mut offset_buf = Buffer::empty(area);
        let (_, offset_cursor) = ready.draw(
            &mut offset_buf,
            offset_over,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let offset_cursor = offset_cursor.expect("offset Ready QR places a cursor");
        assert_eq!(offset_cursor.role, CursorRole::NavigationRow);
        assert!(offset_over.contains(offset_cursor.position));
        let offset_cell = offset_buf.cell(offset_cursor.position).unwrap();
        assert!(
            !(offset_cell.fg == QR_DARK && offset_cell.bg == QR_LIGHT),
            "offset Ready QR cursor must not land on a QR cell"
        );

        let min_accepted = Rect::new(0, 0, 10, HEIGHT_MIN);
        let mut min_buf = Buffer::empty(min_accepted);
        let (_, min_cursor) = starting.draw(
            &mut min_buf,
            min_accepted,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let min_cursor = min_cursor.expect("minimum accepted viewport places a cursor");
        assert_eq!(min_cursor.role, CursorRole::NavigationRow);
        assert!(min_accepted.contains(min_cursor.position));

        let mut no_color_buf = Buffer::empty(area);
        let (_, no_color_cursor) = ready.draw(
            &mut no_color_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            true,
        );
        let no_color_cursor = no_color_cursor.expect("Ready NO_COLOR places a cursor");
        assert_eq!(no_color_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(no_color_cursor.position));

        let small = Rect::new(0, 0, 40, 12);
        let mut small_buf = Buffer::empty(small);
        let (_, small_cursor) = ready.draw(
            &mut small_buf,
            small,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let small_cursor = small_cursor.expect("Ready small-viewport fallback places a cursor");
        assert_eq!(small_cursor.role, CursorRole::NavigationRow);
        assert!(small.contains(small_cursor.position));

        let mut claimed = PairingModal::open(id);
        assert!(claimed.apply_update(id, PairingUpdate::Started(started.clone()), now));
        assert!(claimed.apply_update(
            id,
            PairingUpdate::Claimed(ListedDevice {
                id: DeviceId::parse("node1").unwrap(),
                label: "iPhone".to_owned(),
            }),
            now,
        ));
        let mut claimed_buf = Buffer::empty(area);
        let (_, claimed_cursor) = claimed.draw(
            &mut claimed_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let claimed_cursor = claimed_cursor.expect("Claimed places a cursor");
        assert_eq!(claimed_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(claimed_cursor.position));

        let mut expired = PairingModal::open(id);
        assert!(expired.apply_update(id, PairingUpdate::Started(started), now));
        assert!(expired.apply_update(id, PairingUpdate::Expired, now));
        let mut expired_buf = Buffer::empty(area);
        let (_, expired_cursor) = expired.draw(
            &mut expired_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let expired_cursor = expired_cursor.expect("Expired places a cursor");
        assert_eq!(expired_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(expired_cursor.position));

        let mut failed = PairingModal::open(id);
        assert!(failed.apply_update(
            id,
            PairingUpdate::Failed("Tailscale is not ready".to_owned()),
            now,
        ));
        let mut failed_buf = Buffer::empty(area);
        let (_, failed_cursor) = failed.draw(
            &mut failed_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let failed_cursor = failed_cursor.expect("Failed places a cursor");
        assert_eq!(failed_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(failed_cursor.position));

        let mut empty_failed = PairingModal::open(id);
        assert!(empty_failed.apply_update(id, PairingUpdate::Failed(String::new()), now));
        let mut empty_failed_buf = Buffer::empty(area);
        let (_, empty_failed_cursor) = empty_failed.draw(
            &mut empty_failed_buf,
            area,
            now,
            wall,
            SingleKeyShortcuts::Enabled,
            false,
        );
        let empty_failed_cursor = empty_failed_cursor.expect("empty Failed places a cursor");
        assert_eq!(empty_failed_cursor.role, CursorRole::NavigationRow);
        assert!(area.contains(empty_failed_cursor.position));
        let mut empty_failed_row = String::new();
        for x in area.left()..area.right() {
            empty_failed_row.push_str(
                empty_failed_buf
                    .cell((x, empty_failed_cursor.position.y))
                    .unwrap()
                    .symbol(),
            );
        }
        assert!(
            empty_failed_row.contains("retry"),
            "empty Failed cursor should fall back to footer row: {empty_failed_row:?}"
        );
    }

    #[test]
    fn started_pairing_rejects_empty_control_or_zero_ttl_inputs() {
        assert!(StartedPairing::parse("", "tok", 300).is_err());
        assert!(StartedPairing::parse("mac.tail1.ts.net", "", 300).is_err());
        assert!(StartedPairing::parse("mac.tail1.ts.net", "tok", 0).is_err());
        assert!(StartedPairing::parse("mac\x1b.tail1.ts.net", "tok", 300).is_err());
        assert!(StartedPairing::parse("mac.tail1.ts.net", "tok\n", 300).is_ok());
        assert!(StartedPairing::parse("mac.tail1.ts.net", "tok\x1ben", 300).is_err());
    }

    #[test]
    fn device_id_and_label_parsing_rejects_invalid_and_sanitizes_control_chars() {
        assert!(DeviceId::parse("").is_err());
        assert!(DeviceId::parse("   ").is_err());
        assert!(DeviceId::parse("dev-1").is_err());
        assert!(DeviceId::parse(&"a".repeat(luned::devices::ID_BYTES_MAX + 1)).is_err());
        assert_eq!(
            DeviceId::parse("  n12345CNTRL ").unwrap().as_str(),
            "n12345CNTRL"
        );

        let parsed = parse_listed_devices(vec![
            PairedDevice {
                id: "n12345".to_owned(),
                label: "My\x1b[31m\nPhone\t".to_owned(),
            },
            PairedDevice {
                id: "bad-id!".to_owned(),
                label: "Ignored".to_owned(),
            },
        ]);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id.as_str(), "n12345");
        assert_eq!(parsed[0].label, "My [31m Phone");
    }
}
