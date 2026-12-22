use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use lune_domain::flows::{FlowStatus, StepAt};
use lune_protocol::telemetry::UsedPermille;
use ratatui::style::{Color, Style};
use unicode_width::UnicodeWidthStr as _;

use crate::indicators;
use crate::moonlight;

pub const METER_WARN_PERMILLE: u16 = 800;
pub const METER_CRIT_PERMILLE: u16 = 950;
pub const PACE_WARN_FLOOR_PERMILLE: u16 = 500;

const BRAILLE_BASE: u32 = 0x2800;
const BRAILLE_LEFT: [u32; 4] = [0x40, 0x04, 0x02, 0x01];
const BRAILLE_RIGHT: [u32; 4] = [0x80, 0x20, 0x10, 0x08];
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3_600;
const SECONDS_PER_DAY: u64 = 86_400;

const _: () = assert!(PACE_WARN_FLOOR_PERMILLE < METER_WARN_PERMILLE);
const _: () = assert!(METER_WARN_PERMILLE < METER_CRIT_PERMILLE);
const _: () = assert!(METER_CRIT_PERMILLE <= 1000);

#[must_use]
pub fn sanitize_inline(text: &str) -> String {
    if !text.chars().any(char::is_control) {
        return text.to_owned();
    }
    text.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seg {
    pub text: String,
    pub style: Style,
}

impl Seg {
    #[must_use]
    pub fn new(text: impl Into<String>, style: Style) -> Seg {
        let raw = text.into();
        let clean = if raw.chars().any(char::is_control) {
            sanitize_inline(&raw)
        } else {
            raw
        };
        Seg { text: clean, style }
    }
}

#[must_use]
pub fn mute() -> Style {
    Style::new().fg(moonlight::MUTE)
}

#[must_use]
pub fn text() -> Style {
    Style::new().fg(moonlight::TEXT)
}

#[must_use]
pub fn rule() -> Style {
    Style::new().fg(moonlight::RULE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    elapsed_secs: u64,
    window_secs: NonZeroU64,
}

impl Pace {
    #[must_use]
    pub fn new(elapsed_secs: u64, window_secs: NonZeroU64) -> Option<Pace> {
        if elapsed_secs > window_secs.get() {
            return None;
        }
        Some(Pace {
            elapsed_secs,
            window_secs,
        })
    }

    #[cfg(test)]
    #[must_use]
    pub fn elapsed_permille(self) -> u16 {
        let scaled = u128::from(self.elapsed_secs) * 1000 / u128::from(self.window_secs.get());
        debug_assert!(scaled <= 1000);
        u16::try_from(scaled).expect("bounded permille fits in u16")
    }

    #[must_use]
    pub fn column(self, cells: usize) -> usize {
        assert!(cells > 0, "a quota meter has at least one cell");
        let scaled =
            u128::from(self.elapsed_secs) * (cells as u128) / u128::from(self.window_secs.get());
        let col = usize::try_from(scaled)
            .expect("bounded pace column fits in usize")
            .min(cells - 1);
        assert!(col < cells);
        col
    }

    #[must_use]
    pub fn is_ahead(self, used: UsedPermille) -> bool {
        u128::from(used.get()) * u128::from(self.window_secs.get())
            > u128::from(self.elapsed_secs) * 1000
    }
}

#[must_use]
pub fn parse_window_duration(label: &str) -> Option<Duration> {
    let trimmed = label.trim();
    let (digits, unit_secs) = if let Some(rest) = trimmed.strip_suffix('m') {
        (rest, SECONDS_PER_MINUTE)
    } else if let Some(rest) = trimmed.strip_suffix('h') {
        (rest, SECONDS_PER_HOUR)
    } else {
        let rest = trimmed.strip_suffix('d')?;
        (rest, SECONDS_PER_DAY)
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let count: u64 = digits.parse().ok()?;
    if count == 0 {
        return None;
    }
    let secs = count.checked_mul(unit_secs)?;
    Some(Duration::from_secs(secs))
}

#[must_use]
pub fn pace_of(label: &str, resets_at: Option<SystemTime>, wall: SystemTime) -> Option<Pace> {
    let window = parse_window_duration(label)?;
    let resets_at = resets_at?;
    let remaining = resets_at.duration_since(wall).ok()?;
    if remaining.is_zero() || remaining > window {
        return None;
    }
    let window_secs = NonZeroU64::new(window.as_secs())?;
    let remaining_secs = remaining.as_secs();
    let elapsed_secs = window_secs.get().saturating_sub(remaining_secs);
    Pace::new(elapsed_secs, window_secs)
}

#[must_use]
pub const fn meter_colour(used: UsedPermille) -> Color {
    let permille = used.get();
    if permille >= METER_CRIT_PERMILLE {
        moonlight::RED
    } else if permille >= METER_WARN_PERMILLE {
        moonlight::YELLOW
    } else {
        moonlight::MUTE
    }
}

#[must_use]
pub fn quota_colour(used: UsedPermille, pace: Option<Pace>) -> Color {
    let permille = used.get();
    if permille >= METER_CRIT_PERMILLE {
        moonlight::RED
    } else if permille >= METER_WARN_PERMILLE
        || (permille >= PACE_WARN_FLOOR_PERMILLE && pace.is_some_and(|pace| pace.is_ahead(used)))
    {
        moonlight::YELLOW
    } else {
        moonlight::MUTE
    }
}

#[must_use]
pub fn meter(used: UsedPermille, cells: usize) -> Vec<Seg> {
    assert!(cells > 0, "a meter has at least one cell");
    let fill_colour = meter_colour(used);
    let filled = ((usize::from(used.get()) * cells + 500) / 1000).min(cells);
    let empty = cells - filled;
    let mut segs = Vec::with_capacity(4);
    segs.push(Seg::new("▕", rule()));
    if filled > 0 {
        segs.push(Seg::new("█".repeat(filled), Style::new().fg(fill_colour)));
    }
    if empty > 0 {
        segs.push(Seg::new("░".repeat(empty), rule()));
    }
    segs.push(Seg::new("▏", rule()));
    debug_assert_eq!(
        segs.iter().map(|seg| seg.text.width()).sum::<usize>(),
        cells + 2
    );
    segs
}

#[must_use]
pub fn quota_meter(used: UsedPermille, pace: Option<Pace>, cells: usize) -> Vec<Seg> {
    assert!(cells > 0, "a quota meter has at least one cell");
    let fill_colour = quota_colour(used, pace);
    let filled = ((usize::from(used.get()) * cells + 500) / 1000).min(cells);
    let marker = pace.map(|pace| pace.column(cells));
    let mut segs = Vec::with_capacity(6);
    segs.push(Seg::new("▕", rule()));
    let mut run = String::new();
    let mut run_style: Option<Style> = None;
    for col in 0..cells {
        let (ch, style) = if marker == Some(col) {
            ('┃', text())
        } else if col < filled {
            ('█', Style::new().fg(fill_colour))
        } else {
            ('░', rule())
        };
        if run_style == Some(style) {
            run.push(ch);
        } else {
            if let Some(prev) = run_style.replace(style) {
                segs.push(Seg::new(std::mem::take(&mut run), prev));
            }
            run.push(ch);
        }
    }
    if let Some(prev) = run_style {
        segs.push(Seg::new(run, prev));
    }
    segs.push(Seg::new("▏", rule()));
    debug_assert_eq!(
        segs.iter().map(|seg| seg.text.width()).sum::<usize>(),
        cells + 2
    );
    segs
}

#[must_use]
pub fn spend_bar(cost: u64, max: u64, cells: usize) -> Vec<Seg> {
    assert!(cells > 0, "a spend bar has at least one cell");
    assert!(
        max == 0 || cost <= max,
        "a spend bar item cannot exceed the series maximum"
    );
    let filled = if max == 0 || cost == 0 {
        0
    } else if cost == max {
        cells
    } else {
        let scaled = (u128::from(cost) * (cells as u128) + u128::from(max) / 2) / u128::from(max);
        usize::try_from(scaled)
            .expect("bounded spend bar fill fits in usize")
            .clamp(1, cells)
    };
    let empty = cells - filled;
    let mut segs = Vec::with_capacity(4);
    segs.push(Seg::new("▕", rule()));
    if filled > 0 {
        segs.push(Seg::new("█".repeat(filled), mute()));
    }
    if empty > 0 {
        segs.push(Seg::new(" ".repeat(empty), rule()));
    }
    segs.push(Seg::new("▏", rule()));
    debug_assert_eq!(
        segs.iter().map(|seg| seg.text.width()).sum::<usize>(),
        cells + 2
    );
    segs
}

#[must_use]
pub fn step_tracker(step: StepAt, status: FlowStatus) -> Vec<Seg> {
    let total = usize::try_from(step.total()).expect("flow stage count fits in usize");
    let current = usize::try_from(step.number()).expect("flow stage number fits in usize");
    assert!(current >= 1);
    assert!(current <= total);
    let mut segs = Vec::with_capacity(total);
    for idx in 1..=total {
        let ordering = idx.cmp(&current);
        let glyph = indicators::step_stage_glyph(ordering, status);
        let style = match ordering {
            std::cmp::Ordering::Less | std::cmp::Ordering::Greater => mute(),
            std::cmp::Ordering::Equal => match status {
                FlowStatus::Running | FlowStatus::StoppingForTakeOver => {
                    Style::new().fg(moonlight::BLUE)
                }
                FlowStatus::Queued => Style::new().fg(moonlight::YELLOW),
                FlowStatus::Merged | FlowStatus::PrOpen | FlowStatus::Reviewed => {
                    Style::new().fg(moonlight::GREEN)
                }
                FlowStatus::WaitingInteractive
                | FlowStatus::Held { .. }
                | FlowStatus::ConfirmMerge
                | FlowStatus::Paused { .. } => mute(),
            },
        };
        segs.push(Seg::new(glyph, style));
    }
    assert_eq!(segs.len(), total);
    segs
}

#[must_use]
pub fn spark(samples: &[UsedPermille], cells: usize) -> String {
    let taken = samples.len().min(cells * 2);
    let shown = &samples[samples.len() - taken..];
    let height = |used: UsedPermille| {
        let permille = usize::from(used.get());
        if permille == 0 {
            0
        } else {
            (permille * 4).div_ceil(1000).clamp(1, 4)
        }
    };
    let dots = |column: &[u32; 4], high: usize| column[..high].iter().sum::<u32>();
    let spark: String = shown
        .chunks(2)
        .map(|pair| {
            let left = dots(&BRAILLE_LEFT, height(pair[0]));
            let right = pair
                .get(1)
                .map_or(0, |used| dots(&BRAILLE_RIGHT, height(*used)));
            char::from_u32(BRAILLE_BASE + left + right).expect("braille is a char")
        })
        .collect();
    assert!(spark.chars().count() <= cells);
    spark
}

#[must_use]
pub fn spark_3m(samples: &[UsedPermille], cells: usize) -> String {
    assert!(cells > 0, "a 3m sparkline has at least one cell");
    let columns = cells * 2;
    if samples.len() <= columns {
        return spark(samples, cells);
    }
    let mut bucketed = Vec::with_capacity(columns);
    for idx in 0..columns {
        let start = usize::try_from((idx as u128) * (samples.len() as u128) / (columns as u128))
            .expect("bucket start fits in usize");
        let end =
            usize::try_from(((idx + 1) as u128) * (samples.len() as u128) / (columns as u128))
                .expect("bucket end fits in usize")
                .max(start + 1)
                .min(samples.len());
        let peak = samples[start..end]
            .iter()
            .copied()
            .max()
            .expect("each downsample bucket is non-empty");
        bucketed.push(peak);
    }
    assert_eq!(bucketed.len(), columns);
    spark(&bucketed, cells)
}

#[must_use]
pub fn format_age(since: SystemTime, wall: SystemTime) -> String {
    let secs = wall
        .duration_since(since)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    if secs < SECONDS_PER_MINUTE {
        format!("{secs}s")
    } else if secs < SECONDS_PER_HOUR {
        format!("{}m", secs / SECONDS_PER_MINUTE)
    } else if secs < SECONDS_PER_DAY {
        let hours = secs / SECONDS_PER_HOUR;
        let mins = (secs % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h{mins}m")
        }
    } else {
        let days = secs / SECONDS_PER_DAY;
        let hours = (secs % SECONDS_PER_DAY) / SECONDS_PER_HOUR;
        if hours == 0 {
            format!("{days}d")
        } else {
            format!("{days}d{hours}h")
        }
    }
}
