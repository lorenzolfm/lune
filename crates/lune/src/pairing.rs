use std::num::NonZeroU64;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use luned::api::{StartPairingRequest, start_pairing_response};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::oneshot;
use tokio_stream::StreamExt as _;

use crate::cadence::Cadence;
use crate::daemon;
use crate::devices_cli::pairing_url;
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::qr::{self, QrCode};
use crate::reach::{self, Luned};
use crate::sidebar::{ACCENT, ERROR, SpinnerFrame};

const MARGIN: u16 = 1;
const WIDTH_MIN: u16 = 34;
const WIDTH_MAX: u16 = 86;
const HEIGHT_MIN: u16 = 7;

const _: () = {
    assert!(WIDTH_MIN <= WIDTH_MAX);
    assert!(HEIGHT_MIN >= 5);
};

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
    Started {
        host: String,
        token: String,
        ttl_seconds: u32,
    },
    Claimed {
        id: String,
        label: String,
    },
    Expired,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Close,
    Retry,
    YankUrl(String),
}

#[derive(Debug)]
enum PairingState {
    Starting,
    Ready {
        url: String,
        qr: Option<QrCode>,
        qr_error: Option<String>,
        started_at: Instant,
        expires_at: Instant,
    },
    Claimed {
        id: String,
        label: String,
    },
    Expired,
    Failed(String),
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
        self.id = id;
        self.state = PairingState::Starting;
    }

    pub fn apply_update(&mut self, id: PairingId, update: PairingUpdate, now: Instant) -> bool {
        if id != self.id {
            return false;
        }
        self.state = match update {
            PairingUpdate::Started {
                host,
                token,
                ttl_seconds,
            } => {
                let url = pairing_url(&host, &token);
                let (qr, qr_error) = match QrCode::encode(url.as_bytes()) {
                    Ok(qr) => (Some(qr), None),
                    Err(why) => (None, Some(why)),
                };
                let expires_at = now
                    .checked_add(Duration::from_secs(u64::from(ttl_seconds)))
                    .unwrap_or(now);
                PairingState::Ready {
                    url,
                    qr,
                    qr_error,
                    started_at: now,
                    expires_at,
                }
            }
            PairingUpdate::Claimed { id, label } => PairingState::Claimed { id, label },
            PairingUpdate::Expired => PairingState::Expired,
            PairingUpdate::Failed(why) => PairingState::Failed(why),
        };
        true
    }

    #[must_use]
    pub fn key(&mut self, key: KeyEvent) -> Keyed {
        if key.kind == KeyEventKind::Release {
            return Keyed::Nothing;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => Keyed::Close,
            KeyCode::Char('c') if control => Keyed::Close,
            KeyCode::Char('q') if !control => Keyed::Close,
            KeyCode::Char('y' | 'c') if !control => match &self.state {
                PairingState::Ready { url, .. } => Keyed::YankUrl(url.clone()),
                PairingState::Starting
                | PairingState::Claimed { .. }
                | PairingState::Expired
                | PairingState::Failed(_) => Keyed::Nothing,
            },
            KeyCode::Char('r') if !control => match &self.state {
                PairingState::Expired | PairingState::Failed(_) => Keyed::Retry,
                PairingState::Starting
                | PairingState::Ready { .. }
                | PairingState::Claimed { .. } => Keyed::Nothing,
            },
            KeyCode::Enter => match &self.state {
                PairingState::Claimed { .. } => Keyed::Close,
                PairingState::Expired | PairingState::Failed(_) => Keyed::Retry,
                PairingState::Starting | PairingState::Ready { .. } => Keyed::Nothing,
            },
            _ => Keyed::Nothing,
        }
    }

    pub fn draw(&self, buffer: &mut Buffer, over: Rect, now: Instant, wall: SystemTime) -> Cadence {
        let mut cadence = Cadence::default();
        if over.width < 10 || over.height < HEIGHT_MIN {
            return cadence;
        }

        let max_w = over.width.saturating_sub(MARGIN * 2).max(10);
        let max_h = over.height.saturating_sub(MARGIN * 2).max(HEIGHT_MIN);

        let (desired_w, desired_h) = match &self.state {
            PairingState::Ready {
                qr: Some(qr), url, ..
            } => {
                let qr_w = u16::try_from(qr.rendered_width()).unwrap_or(u16::MAX);
                let qr_h = u16::try_from(qr.rendered_height()).unwrap_or(u16::MAX);
                let url_w = u16::try_from(url.len()).unwrap_or(WIDTH_MAX);
                let w = qr_w
                    .max(url_w)
                    .saturating_add(4)
                    .clamp(WIDTH_MIN, WIDTH_MAX);
                let h = qr_h.saturating_add(7);
                (w, h)
            }
            PairingState::Ready { qr: None, url, .. } => {
                let url_w = u16::try_from(url.len()).unwrap_or(WIDTH_MAX);
                (url_w.saturating_add(4).clamp(WIDTH_MIN, WIDTH_MAX), 11)
            }
            PairingState::Starting => (48, 7),
            PairingState::Claimed { .. } => (56, 8),
            PairingState::Expired => (54, 8),
            PairingState::Failed(_) => (64, 10),
        };

        let width = desired_w.min(max_w);
        let height = desired_h.min(max_h);
        let x = over.x + (over.width.saturating_sub(width)) / 2;
        let y = over.y + (over.height.saturating_sub(height)) / 2;
        let box_rect = Rect::new(x, y, width, height);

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
        let inner_width = box_rect.width.saturating_sub(4);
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

        match &self.state {
            PairingState::Starting => {
                cadence.spin();
                let spin = SpinnerFrame::at(wall).glyph();
                let line = Line::from(Span::styled(
                    format!("{spin} Starting pairing session…"),
                    moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                ));
                if body_rows > 0 {
                    buffer.set_line(inner_x, body_top + body_rows / 2, &line, inner_width);
                }
                draw_footer(buffer, inner_x, footer_y, inner_width, &[Hint::Esc]);
            }
            PairingState::Ready {
                url,
                qr,
                qr_error,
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

                let qr_fits = qr.as_ref().is_some_and(|code| {
                    let qr_w = u16::try_from(code.rendered_width()).unwrap_or(u16::MAX);
                    let qr_h = u16::try_from(code.rendered_height()).unwrap_or(u16::MAX);
                    inner_width >= qr_w && body_rows >= qr_h.saturating_add(3)
                });

                if let (Some(code), true) = (qr, qr_fits) {
                    let qr_w = u16::try_from(code.rendered_width()).unwrap_or(0);
                    let qr_h = u16::try_from(code.rendered_height()).unwrap_or(0);
                    let qr_x = inner_x + (inner_width.saturating_sub(qr_w)) / 2;
                    let qr_style = Style::new().fg(Color::Black).bg(Color::White);
                    for cell_row in 0..code.rendered_height() {
                        let y_pos = body_top + u16::try_from(cell_row).unwrap_or(0);
                        for col in 0..code.rendered_width() {
                            let x_pos = qr_x + u16::try_from(col).unwrap_or(0);
                            if let Some(cell) = buffer.cell_mut((x_pos, y_pos)) {
                                let glyph =
                                    qr::half_block_char(code.half_block_pair(cell_row, col));
                                let mut buf = [0u8; 4];
                                cell.set_symbol(glyph.encode_utf8(&mut buf))
                                    .set_style(qr_style);
                            }
                        }
                    }
                    let info_y = body_top + qr_h + 1;
                    if info_y < footer_y {
                        let link_line = Line::from(Span::styled(
                            url.as_str(),
                            moonlight::on(ACCENT, moonlight::LIFTED),
                        ));
                        buffer.set_line(inner_x, info_y, &link_line, inner_width);
                    }
                    if info_y + 1 < footer_y {
                        let timer_line = Line::from(Span::styled(
                            status_text,
                            moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                        ));
                        buffer.set_line(inner_x, info_y + 1, &timer_line, inner_width);
                    }
                } else {
                    let hint = match (qr, qr_error) {
                        (Some(code), _) => {
                            let need_w = code.rendered_width() + 4;
                            let need_h = code.rendered_height() + 7;
                            format!(
                                "Viewport too small for QR code (need {need_w}×{need_h}). Resize or open link:"
                            )
                        }
                        (None, Some(why)) => {
                            format!("Could not encode QR code ({why}). Open link:")
                        }
                        (None, None) => "Open this one-time link in the Lune iOS app:".to_owned(),
                    };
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
                    for line in menu::wrap(
                        url,
                        inner_width_usize,
                        moonlight::on(ACCENT, moonlight::LIFTED),
                    ) {
                        if row_y >= footer_y {
                            break;
                        }
                        buffer.set_line(inner_x, row_y, &line, inner_width);
                        row_y += 1;
                    }
                    if row_y < footer_y {
                        let timer_line = Line::from(Span::styled(
                            status_text,
                            moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                        ));
                        buffer.set_line(inner_x, row_y, &timer_line, inner_width);
                    }
                }

                let footer = Line::from(vec![
                    Span::styled("y", moonlight::on(ACCENT, moonlight::LIFTED)),
                    Span::styled(
                        " copy link  ",
                        moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                    ),
                    Span::styled("Esc", moonlight::on(ACCENT, moonlight::LIFTED)),
                    Span::styled(" cancel", moonlight::on(moonlight::MUTE, moonlight::LIFTED)),
                ]);
                buffer.set_line(inner_x, footer_y, &footer, inner_width);
            }
            PairingState::Claimed { id, label } => {
                let text = if label.is_empty() {
                    format!("Paired {id}.")
                } else {
                    format!("Paired {id} ({label}).")
                };
                let wrapped = menu::wrap(
                    &text,
                    inner_width_usize,
                    moonlight::on(ACCENT, moonlight::LIFTED).add_modifier(Modifier::BOLD),
                );
                for (offset, line) in wrapped.into_iter().take(usize::from(body_rows)).enumerate() {
                    let row_y = body_top + u16::try_from(offset).unwrap_or(0);
                    buffer.set_line(inner_x, row_y, &line, inner_width);
                }
                draw_footer(buffer, inner_x, footer_y, inner_width, &[Hint::Esc]);
            }
            PairingState::Expired => {
                let line = Line::from(Span::styled(
                    "Pairing token expired.",
                    moonlight::on(ERROR, moonlight::LIFTED),
                ));
                if body_rows > 0 {
                    buffer.set_line(inner_x, body_top, &line, inner_width);
                }
                let footer = Line::from(vec![
                    Span::styled("r", moonlight::on(ACCENT, moonlight::LIFTED)),
                    Span::styled(
                        " retry  ",
                        moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                    ),
                    Span::styled("Esc", moonlight::on(ACCENT, moonlight::LIFTED)),
                    Span::styled(" close", moonlight::on(moonlight::MUTE, moonlight::LIFTED)),
                ]);
                buffer.set_line(inner_x, footer_y, &footer, inner_width);
            }
            PairingState::Failed(why) => {
                let wrapped = menu::wrap(
                    why,
                    inner_width_usize,
                    moonlight::on(ERROR, moonlight::LIFTED),
                );
                for (offset, line) in wrapped.into_iter().take(usize::from(body_rows)).enumerate() {
                    let row_y = body_top + u16::try_from(offset).unwrap_or(0);
                    buffer.set_line(inner_x, row_y, &line, inner_width);
                }
                let footer = Line::from(vec![
                    Span::styled("r", moonlight::on(ACCENT, moonlight::LIFTED)),
                    Span::styled(
                        " retry  ",
                        moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                    ),
                    Span::styled("Esc", moonlight::on(ACCENT, moonlight::LIFTED)),
                    Span::styled(" close", moonlight::on(moonlight::MUTE, moonlight::LIFTED)),
                ]);
                buffer.set_line(inner_x, footer_y, &footer, inner_width);
            }
        }

        cadence
    }
}

fn draw_footer(buffer: &mut Buffer, x: u16, y: u16, width: u16, hints: &[Hint]) {
    let mut spans = Vec::new();
    for (index, hint) in hints.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                "  ",
                moonlight::on(moonlight::MUTE, moonlight::LIFTED),
            ));
        }
        let label = match hint {
            Hint::Esc => "Esc close",
            _ => "",
        };
        if !label.is_empty() {
            spans.push(Span::styled(
                label,
                moonlight::on(moonlight::MUTE, moonlight::LIFTED),
            ));
        }
    }
    let line = Line::from(spans);
    buffer.set_line(x, y, &line, width);
}

fn draw_border(buffer: &mut Buffer, area: Rect) {
    if area.width < 2 || area.height < 2 {
        return;
    }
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

        loop {
            let next = tokio::select! {
                _ = &mut cancel_rx => {
                    drop(stream);
                    return;
                }
                item = stream.next() => item,
            };
            match next {
                Some(Ok(message)) => match message.event {
                    Some(start_pairing_response::Event::Started(started)) => {
                        to_loop.deliver(Event::Pairing {
                            id,
                            update: PairingUpdate::Started {
                                host: started.host,
                                token: started.token,
                                ttl_seconds: started.ttl_seconds,
                            },
                        });
                    }
                    Some(start_pairing_response::Event::Claimed(device)) => {
                        to_loop.deliver(Event::Pairing {
                            id,
                            update: PairingUpdate::Claimed {
                                id: device.id,
                                label: device.label,
                            },
                        });
                        return;
                    }
                    Some(start_pairing_response::Event::Expired(())) => {
                        to_loop.deliver(Event::Pairing {
                            id,
                            update: PairingUpdate::Expired,
                        });
                        return;
                    }
                    None => {
                        to_loop.deliver(Event::Pairing {
                            id,
                            update: PairingUpdate::Failed(
                                "unexpected empty pairing event from luned".to_owned(),
                            ),
                        });
                        return;
                    }
                },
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
                            "pairing session ended unexpectedly".to_owned(),
                        ),
                    });
                    return;
                }
            }
        }
    });
    cancel_tx
}

pub fn revoke_device(
    folder: &Path,
    id: String,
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
    fn renders_qr_with_explicit_black_and_white_styles_when_viewport_fits() {
        let mut counter = 0;
        let id = next_id(&mut counter);
        let mut modal = PairingModal::open(id);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        assert!(modal.apply_update(
            id,
            PairingUpdate::Started {
                host: "mac.tail1234.ts.net".to_owned(),
                token: "abcdefghijklmnopqrstuvwxyz012345".to_owned(),
                ttl_seconds: 300,
            },
            now,
        ));

        let area = Rect::new(0, 0, 100, 40);
        let mut buffer = Buffer::empty(area);
        let cadence = modal.draw(&mut buffer, area, now, wall);
        assert!(!cadence.spinning());

        let mut qr_cells = 0usize;
        for y in 0..area.height {
            for x in 0..area.width {
                let cell = buffer.cell((x, y)).unwrap();
                if cell.fg == Color::Black && cell.bg == Color::White {
                    qr_cells += 1;
                    assert!(
                        matches!(cell.symbol(), "█" | "▀" | "▄" | " "),
                        "unexpected QR cell symbol {:?}",
                        cell.symbol()
                    );
                }
            }
        }
        let url = pairing_url("mac.tail1234.ts.net", "abcdefghijklmnopqrstuvwxyz012345");
        let qr = QrCode::encode(url.as_bytes()).unwrap();
        assert_eq!(qr_cells, qr.rendered_width() * qr.rendered_height());

        let rendered = buffer_text(&buffer);
        assert!(rendered.contains("Expires in 5m 00s"));
        assert!(rendered.contains("lune://pair?host=mac.tail1234.ts.net"));
    }

    #[test]
    fn shows_link_and_resize_hint_instead_of_clipping_on_small_viewport() {
        let mut counter = 0;
        let id = next_id(&mut counter);
        let mut modal = PairingModal::open(id);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;
        modal.apply_update(
            id,
            PairingUpdate::Started {
                host: "mac.tail1234.ts.net".to_owned(),
                token: "abcdefghijklmnopqrstuvwxyz012345".to_owned(),
                ttl_seconds: 300,
            },
            now,
        );

        let area = Rect::new(0, 0, 40, 12);
        let mut buffer = Buffer::empty(area);
        modal.draw(&mut buffer, area, now, wall);

        for y in 0..area.height {
            for x in 0..area.width {
                let cell = buffer.cell((x, y)).unwrap();
                assert!(
                    !(cell.fg == Color::Black && cell.bg == Color::White),
                    "must not draw clipped QR cells on small viewport"
                );
            }
        }
        let rendered = buffer_text(&buffer);
        assert!(rendered.contains("too small"));
        assert!(rendered.contains("lune://pair?"));
    }

    #[test]
    fn ignores_stale_updates_and_handles_claimed_expired_failed_and_keys() {
        let mut counter = 0;
        let id1 = next_id(&mut counter);
        let id2 = next_id(&mut counter);
        let mut modal = PairingModal::open(id1);
        let now = Instant::now();
        let wall = SystemTime::UNIX_EPOCH;

        assert!(!modal.apply_update(id2, PairingUpdate::Expired, now));
        assert!(modal.apply_update(
            id1,
            PairingUpdate::Failed("Tailscale is not ready for pairing: logged out".to_owned()),
            now,
        ));
        let area = Rect::new(0, 0, 80, 20);
        let mut buffer = Buffer::empty(area);
        modal.draw(&mut buffer, area, now, wall);
        assert!(buffer_text(&buffer).contains("Tailscale is not ready"));

        assert_eq!(
            modal.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE)),
            Keyed::Retry
        );
        modal.restart(id2);
        assert!(modal.apply_update(
            id2,
            PairingUpdate::Started {
                host: "mac.tail1.ts.net".to_owned(),
                token: "tok123".to_owned(),
                ttl_seconds: 120,
            },
            now,
        ));
        assert_eq!(
            modal.key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)),
            Keyed::YankUrl("lune://pair?host=mac.tail1.ts.net&token=tok123".to_owned())
        );
        assert_eq!(
            modal.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Keyed::Close
        );

        assert!(modal.apply_update(
            id2,
            PairingUpdate::Claimed {
                id: "node-1".to_owned(),
                label: "iPhone".to_owned(),
            },
            now,
        ));
        let mut claimed_buf = Buffer::empty(area);
        modal.draw(&mut claimed_buf, area, now, wall);
        assert!(buffer_text(&claimed_buf).contains("Paired node-1 (iPhone)."));
    }
}
