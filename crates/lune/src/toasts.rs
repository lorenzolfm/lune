use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::menu;
use crate::moonlight;
use crate::notices::{Level, Notice};

pub const SHOWN_MAX: usize = 3;

const WIDTH_MAX: u16 = 48;

const BORDERS: u16 = 2;

const PADDING: usize = 2;

const TITLE_CHROME: usize = 3;

pub const LINE_MAX: usize = WIDTH_MAX as usize - BORDERS as usize - PADDING;

const _: () = assert!(LINE_MAX > 0, "a toast's line holds some words");

pub fn draw<'n>(
    buffer: &mut Buffer,
    over: Rect,
    toasts: impl ExactSizeIterator<Item = &'n Notice>,
) {
    let total = toasts.len();
    let widest = over.width.min(WIDTH_MAX);
    if total == 0 || widest <= BORDERS {
        return;
    }
    let mut y = over.y;
    let mut shown = 0;
    for toast in toasts.take(SHOWN_MAX) {
        let inner = inner(toast, usize::from(widest - BORDERS));
        let body = menu::wrap(toast.text(), inner, Style::new().fg(moonlight::TEXT));
        let width = u16::try_from(inner).expect("a toast is no wider than its area") + BORDERS;
        let Ok(height) = u16::try_from(body.len() + usize::from(BORDERS)) else {
            break;
        };
        let more = u16::from(total > shown + 1);
        if u32::from(y) + u32::from(height) + u32::from(more) > u32::from(over.bottom()) {
            break;
        }
        let area = Rect::new(over.right() - width, y, width, height);
        menu::boxed(buffer, area, &titled(toast.level(), inner), &body);
        y += height;
        shown += 1;
    }
    assert!(shown <= total, "no more toasts show than are held");
    let more = total - shown;
    if more == 0 || y >= over.bottom() {
        return;
    }
    let said = format!("+{more} more ");
    let Ok(said_width) = u16::try_from(said.width()) else {
        return;
    };
    if said_width > over.width {
        return;
    }
    let dim = Style::new().fg(moonlight::MUTE);
    buffer.set_string(over.right() - said_width, y, said, dim);
}

fn inner(toast: &Notice, width_max: usize) -> usize {
    assert!(width_max > 0, "a toast has room inside its borders");
    let title_width = toast.level().name().width() + TITLE_CHROME + 1;
    let text_width = toast.text().width() + PADDING;
    text_width.max(title_width).min(width_max)
}

fn titled(level: Level, width: usize) -> Line<'static> {
    let dim = Style::new().fg(moonlight::LIFTED);
    let name = level.name();
    let stretch = width.saturating_sub(name.width() + TITLE_CHROME);
    let title = Line::from(vec![
        Span::styled("─ ", dim),
        Span::styled(
            name,
            Style::new().fg(level.colour()).add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled("─".repeat(stretch), dim),
    ]);
    if width >= name.width() + TITLE_CHROME {
        assert_eq!(title.width(), width, "the title fills the toast's rule");
    }
    title
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::time::{Duration, Instant, SystemTime};

    use lune_protocol::said::Said;

    use super::*;
    use crate::clock::Moment;
    use crate::notices::Notices;

    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    fn notices(said: &[(Level, &str)]) -> Notices {
        let mut notices = Notices::new(Moment {
            system: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            steady: *START,
        });
        for (level, text) in said {
            notices.push(*level, Said::new((*text).to_owned()).unwrap());
        }
        notices
    }

    fn drawn(notices: &Notices, area: Rect) -> Vec<String> {
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, notices.toasts());
        (area.y..area.bottom())
            .map(|y| {
                let row = (area.x..area.right()).map(|x| buffer[(x, y)].symbol());
                row.collect::<String>().trim_end().to_owned()
            })
            .collect()
    }

    #[test]
    fn toasts_stack_in_the_top_right_corner_newest_on_top_titled_by_level() {
        let notices = notices(&[
            (Level::Warn, "folds: unread"),
            (Level::Error, "width: denied"),
        ]);
        let lines = drawn(&notices, Rect::new(0, 0, 40, 8));
        let left = " ".repeat(23);
        assert_eq!(
            lines,
            [
                format!("{left}┌─ error ───────┐"),
                format!("{left}│ width: denied │"),
                format!("{left}└───────────────┘"),
                format!("{left}┌─ warn ────────┐"),
                format!("{left}│ folds: unread │"),
                format!("{left}└───────────────┘"),
                String::new(),
                String::new(),
            ]
        );
    }

    #[test]
    fn a_long_toast_wraps_and_is_never_cut() {
        let said = "luned could not read all of lune's hosts file: its log says why";
        let notices = notices(&[(Level::Error, said)]);
        let lines = drawn(&notices, Rect::new(0, 0, 30, 8));
        let inside: Vec<String> = lines
            .iter()
            .filter_map(|line| line.trim().strip_prefix('│'))
            .map(|line| line.trim_end_matches('│').trim().to_owned())
            .collect();
        assert!(inside.len() > 1, "{lines:#?}");
        assert_eq!(inside.join(" "), said, "{lines:#?}");
    }

    #[test]
    fn toasts_that_do_not_fit_are_counted_on_a_more_line() {
        let said: Vec<(Level, String)> =
            (0..5).map(|n| (Level::Info, format!("note {n}"))).collect();
        let said: Vec<(Level, &str)> = said
            .iter()
            .map(|(level, text)| (*level, text.as_str()))
            .collect();
        let notices = notices(&said);
        let roomy = drawn(&notices, Rect::new(0, 0, 30, 20));
        assert!(
            roomy.iter().any(|line| line.contains("note 4")),
            "{roomy:#?}"
        );
        assert!(
            !roomy.iter().any(|line| line.contains("note 1")),
            "{roomy:#?}"
        );
        assert_eq!(
            roomy.iter().filter(|line| line.contains("+2 more")).count(),
            1,
            "{roomy:#?}"
        );
        let short = drawn(&notices, Rect::new(0, 0, 30, 4));
        assert!(
            short.iter().any(|line| line.contains("note 4")),
            "{short:#?}"
        );
        assert!(
            short.iter().any(|line| line.contains("+4 more")),
            "{short:#?}"
        );
    }

    #[test]
    fn nothing_draws_without_toasts() {
        let lines = drawn(&notices(&[]), Rect::new(0, 0, 20, 4));
        assert!(lines.iter().all(String::is_empty), "{lines:#?}");
    }
}
