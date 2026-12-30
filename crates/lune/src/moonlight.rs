use std::env;
use std::sync::atomic::{AtomicU8, Ordering};

use lune_diff::ribbon::{Rgb as RibbonRgb, RibbonPalette};
use lune_protocol::moonlight::{self, ColorScheme, Contrast, Hue, Rgb, Theme};
use luned::theme::Chosen;
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

pub const fn colour_of(Rgb { red, green, blue }: Rgb) -> Color {
    Color::Rgb(red, green, blue)
}

pub const INK: Color = colour_of(moonlight::INK);
pub const TEXT: Color = colour_of(moonlight::TEXT);
pub const SURFACE: Color = colour_of(moonlight::SURFACE);
pub const LIFTED: Color = colour_of(moonlight::LIFTED);
pub const RAISED: Color = colour_of(moonlight::RAISED);
pub const RED: Color = colour_of(moonlight::RED);
pub const GREEN: Color = colour_of(moonlight::GREEN);
pub const YELLOW: Color = colour_of(moonlight::YELLOW);
pub const BLUE: Color = colour_of(moonlight::BLUE);
pub const MAUVE: Color = colour_of(moonlight::MAUVE);
pub const CYAN: Color = colour_of(moonlight::CYAN);
pub const PEACH: Color = colour_of(moonlight::PEACH);
pub const MUTE: Color = colour_of(moonlight::MUTE);
pub const RULE: Color = colour_of(moonlight::RULE);
pub const EDGE: Color = colour_of(moonlight::EDGE);
pub const ACCENT: Color = colour_of(moonlight::ACCENT);

pub const DELETED: Color = colour_of(DARK_TINTS.deleted);
pub const DELETED_EMPHASIS: Color = colour_of(DARK_TINTS.deleted_emphasis);
pub const ADDED: Color = colour_of(DARK_TINTS.added);
pub const ADDED_EMPHASIS: Color = colour_of(DARK_TINTS.added_emphasis);
pub const CURSOR: Color = colour_of(DARK_TINTS.cursor);
pub const SELECTED: Color = colour_of(DARK_TINTS.selected);
pub const FOUND: Color = colour_of(DARK_TINTS.found);
pub const HEADER: Color = colour_of(DARK_TINTS.header);
pub const SELECTION_FOCUSED: Color = colour_of(DARK_TINTS.selection_focused);
pub const SELECTION_BOX: Color = colour_of(DARK_TINTS.selection_box);

pub const SELECTION_GUTTER: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SelectionState {
    #[default]
    None,
    Focused,
    Resting,
}

impl SelectionState {
    #[must_use]
    pub const fn focused_if(focused: bool) -> SelectionState {
        if focused {
            SelectionState::Focused
        } else {
            SelectionState::None
        }
    }

    #[must_use]
    pub const fn pane_ground(self) -> Color {
        match self {
            SelectionState::Focused => SELECTION_FOCUSED,
            SelectionState::Resting => SURFACE,
            SelectionState::None => Color::Reset,
        }
    }

    #[must_use]
    pub const fn box_ground(self) -> Color {
        match self {
            SelectionState::Focused => SELECTION_BOX,
            SelectionState::Resting | SelectionState::None => Color::Reset,
        }
    }

    #[must_use]
    pub const fn marker(self) -> &'static str {
        match self {
            SelectionState::Focused => "▸ ",
            SelectionState::Resting => "▹ ",
            SelectionState::None => "  ",
        }
    }

    #[must_use]
    pub const fn marker_style(self, ground: Color) -> Style {
        let style = match self {
            SelectionState::Focused => Style::new().fg(ACCENT),
            SelectionState::Resting => Style::new().fg(EDGE),
            SelectionState::None => Style::new(),
        };
        match ground {
            Color::Reset => style,
            bg => style.bg(bg),
        }
    }

    #[must_use]
    pub fn marker_span(self, ground: Color) -> Span<'static> {
        Span::styled(self.marker(), self.marker_style(ground))
    }
}

#[must_use]
pub const fn hue(hue: Hue) -> Color {
    colour_of(moonlight::DARK.hue(hue))
}

#[must_use]
pub fn readable_on(foreground: Color, ground: Color) -> Color {
    let (Color::Rgb(fr, fg, fb), Color::Rgb(gr, gg, gb)) = (foreground, ground) else {
        return foreground;
    };
    colour_of(moonlight::DARK.readable_on(rgb(fr, fg, fb), rgb(gr, gg, gb)))
}

#[must_use]
pub fn on(foreground: Color, ground: Color) -> Style {
    Style::new().fg(readable_on(foreground, ground)).bg(ground)
}

#[must_use]
pub fn line_on(mut line: Line<'_>, ground: Color) -> Line<'_> {
    let inherited = line.style.fg;
    let line_bg = line.style.bg.unwrap_or(ground);
    line.style = line.style.bg(line_bg);
    if let Some(fg) = line.style.fg {
        line.style = line.style.fg(readable_on(fg, line_bg));
    }
    for span in &mut line.spans {
        let effective_bg = span.style.bg.unwrap_or(line_bg);
        if let Some(fg) = span.style.fg.or(inherited) {
            span.style = span.style.fg(readable_on(fg, effective_bg));
        }
    }
    line
}

pub fn paint_bg(cell: &mut Cell, ground: Color) {
    cell.set_bg(ground);
    cell.set_fg(readable_on(cell.fg, ground));
}

pub fn mute_cell(cell: &mut Cell) {
    cell.modifier.remove(Modifier::DIM | Modifier::REVERSED);
    match cell.bg {
        Color::Reset => {
            cell.set_fg(MUTE);
        }
        Color::Rgb(red, green, blue) => {
            let ground = rgb(red, green, blue);
            if token_at(ground).is_some() {
                let promoted = readable_on(MUTE, cell.bg);
                if let Color::Rgb(fr, fg, fb) = promoted
                    && rgb(fr, fg, fb).contrast(ground) >= moonlight::READABLE_CONTRAST_MIN
                {
                    cell.set_fg(promoted);
                } else {
                    cell.set_bg(Color::Reset);
                    cell.set_fg(MUTE);
                }
            } else {
                cell.set_fg(mute_on_foreign(ground));
            }
        }
        _ => {
            cell.set_bg(Color::Reset);
            cell.set_fg(MUTE);
        }
    }
    assert!(!cell.modifier.contains(Modifier::DIM));
    assert!(!cell.modifier.contains(Modifier::REVERSED));
}

fn mute_on_foreign(ground: Rgb) -> Color {
    let chosen = if FOREIGN_DARK_MUTE.contrast(ground) >= moonlight::READABLE_CONTRAST_MIN {
        FOREIGN_DARK_MUTE
    } else if FOREIGN_LIGHT_MUTE.contrast(ground) >= moonlight::READABLE_CONTRAST_MIN {
        FOREIGN_LIGHT_MUTE
    } else if PURE_WHITE.contrast(ground) >= PURE_BLACK.contrast(ground) {
        PURE_WHITE
    } else {
        PURE_BLACK
    };
    assert!(token_at(chosen).is_none());
    assert!(chosen.contrast(ground) >= moonlight::READABLE_CONTRAST_MIN);
    colour_of(chosen)
}

#[must_use]
pub fn selection_line(line: Line<'_>, state: SelectionState, ground: Color) -> Line<'_> {
    let mut line = if ground == Color::Reset {
        line
    } else {
        line_on(line, ground)
    };
    line.spans.insert(0, state.marker_span(ground));
    line
}

pub fn selection_lines<'a>(
    wrapped: impl IntoIterator<Item = Line<'a>>,
    state: SelectionState,
    ground: Color,
) -> impl Iterator<Item = Line<'a>> {
    wrapped.into_iter().enumerate().map(move |(at, line)| {
        let marked = if at == 0 { state } else { SelectionState::None };
        selection_line(line, marked, ground)
    })
}

pub fn paint_selection_row(buffer: &mut Buffer, area: Rect, state: SelectionState, ground: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    if ground != Color::Reset {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, area.y)) {
                paint_bg(cell, ground);
            }
        }
    }
    buffer.set_stringn(
        area.x,
        area.y,
        state.marker(),
        usize::from(area.width),
        state.marker_style(ground),
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tints {
    deleted: Rgb,
    deleted_emphasis: Rgb,
    added: Rgb,
    added_emphasis: Rgb,
    cursor: Rgb,
    selected: Rgb,
    found: Rgb,
    header: Rgb,
    selection_focused: Rgb,
    selection_box: Rgb,
}

impl Tints {
    const fn of(scheme: ColorScheme, contrast: Contrast) -> Tints {
        match (scheme, contrast) {
            (ColorScheme::Dark, Contrast::Standard) => DARK_TINTS,
            (ColorScheme::Light, Contrast::Standard) => LIGHT_TINTS,
            (ColorScheme::Dark, Contrast::High) => HIGH_CONTRAST_DARK_TINTS,
            (ColorScheme::Light, Contrast::High) => HIGH_CONTRAST_LIGHT_TINTS,
        }
    }

    const fn all(self) -> [Rgb; 10] {
        [
            self.deleted,
            self.deleted_emphasis,
            self.added,
            self.added_emphasis,
            self.cursor,
            self.selected,
            self.found,
            self.header,
            self.selection_focused,
            self.selection_box,
        ]
    }
}

const fn rgb(red: u8, green: u8, blue: u8) -> Rgb {
    Rgb::new(red, green, blue)
}

const DARK_TINTS: Tints = Tints {
    deleted: rgb(0x36, 0x22, 0x30),
    deleted_emphasis: rgb(0x5c, 0x2e, 0x42),
    added: rgb(0x21, 0x33, 0x2e),
    added_emphasis: rgb(0x31, 0x57, 0x46),
    cursor: rgb(0x2b, 0x29, 0x40),
    selected: rgb(0x3d, 0x35, 0x5c),
    found: rgb(0x59, 0x4b, 0x28),
    header: rgb(0x23, 0x24, 0x34),
    selection_focused: rgb(0x3a, 0x38, 0x53),
    selection_box: rgb(0x2c, 0x2b, 0x3d),
};

const LIGHT_TINTS: Tints = Tints {
    deleted: rgb(0xfa, 0xe4, 0xea),
    deleted_emphasis: rgb(0xf5, 0xd3, 0xdc),
    added: rgb(0xe2, 0xf3, 0xe5),
    added_emphasis: rgb(0xc7, 0xe8, 0xce),
    cursor: rgb(0xec, 0xe9, 0xf7),
    selected: rgb(0xdc, 0xd5, 0xf1),
    found: rgb(0xf6, 0xe7, 0xb9),
    header: rgb(0xf0, 0xef, 0xf7),
    selection_focused: rgb(0xe3, 0xdf, 0xf0),
    selection_box: rgb(0xef, 0xec, 0xf6),
};

const HIGH_CONTRAST_DARK_TINTS: Tints = Tints {
    deleted: rgb(0x2a, 0x12, 0x20),
    deleted_emphasis: rgb(0x4a, 0x1b, 0x30),
    added: rgb(0x0f, 0x24, 0x19),
    added_emphasis: rgb(0x1d, 0x40, 0x30),
    cursor: rgb(0x1d, 0x1a, 0x33),
    selected: rgb(0x2e, 0x26, 0x50),
    found: rgb(0x3f, 0x33, 0x10),
    header: rgb(0x15, 0x14, 0x1f),
    selection_focused: rgb(0x21, 0x20, 0x36),
    selection_box: rgb(0x16, 0x16, 0x24),
};

const HIGH_CONTRAST_LIGHT_TINTS: Tints = Tints {
    deleted: rgb(0xfd, 0xe8, 0xed),
    deleted_emphasis: rgb(0xf7, 0xd0, 0xda),
    added: rgb(0xe6, 0xf6, 0xe9),
    added_emphasis: rgb(0xcd, 0xee, 0xd4),
    cursor: rgb(0xef, 0xed, 0xf9),
    selected: rgb(0xe0, 0xda, 0xf4),
    found: rgb(0xfa, 0xed, 0xc4),
    header: rgb(0xf6, 0xf5, 0xfb),
    selection_focused: rgb(0xea, 0xe7, 0xf5),
    selection_box: rgb(0xf5, 0xf3, 0xfa),
};

const TOKENS_LEN: usize = moonlight::ALL.len() + DARK_TINTS.all().len();

const fn tokens(theme: Theme, tints: Tints) -> [Rgb; TOKENS_LEN] {
    let colours = theme.all();
    let tinted = tints.all();
    let mut tokens = [colours[0]; TOKENS_LEN];
    let mut at = 0;
    while at < colours.len() {
        tokens[at] = colours[at];
        at += 1;
    }
    while at < TOKENS_LEN {
        tokens[at] = tinted[at - colours.len()];
        at += 1;
    }
    tokens
}

const TOKENS: [Rgb; TOKENS_LEN] = tokens(moonlight::DARK, DARK_TINTS);

const REVERSED_GROUNDS: [Rgb; 13] = [
    moonlight::TEXT,
    moonlight::RED,
    moonlight::GREEN,
    moonlight::YELLOW,
    moonlight::BLUE,
    moonlight::MAUVE,
    moonlight::CYAN,
    moonlight::PEACH,
    moonlight::MUTE,
    DARK_TINTS.selected,
    DARK_TINTS.found,
    DARK_TINTS.selection_focused,
    DARK_TINTS.selection_box,
];

const fn token_at(colour: Rgb) -> Option<usize> {
    let mut at = 0;
    while at < TOKENS_LEN {
        if TOKENS[at].same(colour) {
            return Some(at);
        }
        at += 1;
    }
    None
}

const fn apart(colours: &[Rgb]) -> bool {
    let mut first = 0;
    while first < colours.len() {
        let mut second = first + 1;
        while second < colours.len() {
            if colours[first].same(colours[second]) {
                return false;
            }
            second += 1;
        }
        first += 1;
    }
    true
}

const fn stepped(colour: Rgb) -> Rgb {
    let blue = if colour.blue == u8::MAX {
        colour.blue - 1
    } else {
        colour.blue + 1
    };
    rgb(colour.red, colour.green, blue)
}

const fn foreign_rgb(colour: Rgb) -> Rgb {
    match token_at(colour) {
        Some(_) => stepped(colour),
        None => colour,
    }
}

const FOREIGN_DARK_MUTE: Rgb = foreign_rgb(moonlight::DARK.mute);
const FOREIGN_LIGHT_MUTE: Rgb = foreign_rgb(moonlight::LIGHT.mute);
const PURE_BLACK: Rgb = rgb(0x00, 0x00, 0x00);
const PURE_WHITE: Rgb = rgb(0xff, 0xff, 0xff);

const _: () = {
    assert!(apart(&TOKENS));
    assert!(token_at(FOREIGN_DARK_MUTE).is_none());
    assert!(token_at(FOREIGN_LIGHT_MUTE).is_none());
    assert!(token_at(PURE_BLACK).is_none());
    assert!(token_at(PURE_WHITE).is_none());
    let schemes = [ColorScheme::Dark, ColorScheme::Light];
    let contrasts = [Contrast::Standard, Contrast::High];
    let mut scheme = 0;
    while scheme < schemes.len() {
        let mut contrast = 0;
        while contrast < contrasts.len() {
            let theme = Theme::of(schemes[scheme], contrasts[contrast]);
            let tints = Tints::of(schemes[scheme], contrasts[contrast]);
            assert!(apart(&tokens(theme, tints)));
            contrast += 1;
        }
        scheme += 1;
    }
    let mut at = 0;
    while at < TOKENS_LEN {
        assert!(token_at(stepped(TOKENS[at])).is_none());
        at += 1;
    }
    let mut at = 0;
    while at < REVERSED_GROUNDS.len() {
        assert!(token_at(REVERSED_GROUNDS[at]).is_some());
        at += 1;
    }
};

#[must_use]
pub const fn foreign(red: u8, green: u8, blue: u8) -> Color {
    colour_of(foreign_rgb(rgb(red, green, blue)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    Moonlight(ColorScheme, Contrast),
    Colourless,
}

const RIBBON_FILL_ALPHA: u8 = 225;

const LOOK_UNSET: u8 = 0;
const LOOK_DARK: u8 = 1;
const LOOK_LIGHT: u8 = 2;
const LOOK_HIGH_CONTRAST_DARK: u8 = 3;
const LOOK_HIGH_CONTRAST_LIGHT: u8 = 4;
const LOOK_COLOURLESS: u8 = 5;

const _: () = assert!(LOOK_UNSET == 0);
const _: () = assert!(LOOK_COLOURLESS < 8);

#[cfg(not(test))]
static ACTIVE_LOOK: AtomicU8 = AtomicU8::new(LOOK_UNSET);

#[cfg(test)]
thread_local! {
    static ACTIVE_LOOK: AtomicU8 = const { AtomicU8::new(LOOK_UNSET) };
}

fn with_active_look<R>(f: impl FnOnce(&AtomicU8) -> R) -> R {
    #[cfg(not(test))]
    {
        f(&ACTIVE_LOOK)
    }
    #[cfg(test)]
    {
        ACTIVE_LOOK.with(f)
    }
}

const fn ribbon_rgb(Rgb { red, green, blue }: Rgb) -> RibbonRgb {
    RibbonRgb::new(red, green, blue)
}

#[must_use]
pub const fn ribbon_palette(look: Look) -> Option<RibbonPalette> {
    match look {
        Look::Moonlight(scheme, contrast) => {
            let theme = Theme::of(scheme, contrast);
            let tints = Tints::of(scheme, contrast);
            Some(RibbonPalette {
                red_fill: ribbon_rgb(tints.deleted_emphasis),
                green_fill: ribbon_rgb(tints.added_emphasis),
                red_edge: ribbon_rgb(theme.red),
                green_edge: ribbon_rgb(theme.green),
                fill_alpha: RIBBON_FILL_ALPHA,
            })
        }
        Look::Colourless => None,
    }
}

#[must_use]
pub fn active_look() -> Look {
    with_active_look(|slot| {
        if let Some(look) = Look::from_tag(slot.load(Ordering::Relaxed)) {
            return look;
        }
        let initial = Appearance::of_env(Chosen::Auto).look(None);
        match slot.compare_exchange(
            LOOK_UNSET,
            initial.tag(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => initial,
            Err(existing) => Look::from_tag(existing).unwrap_or(initial),
        }
    })
}

impl Look {
    pub const DARK: Look = Look::Moonlight(ColorScheme::Dark, Contrast::Standard);

    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Look::Moonlight(ColorScheme::Dark, Contrast::Standard) => LOOK_DARK,
            Look::Moonlight(ColorScheme::Light, Contrast::Standard) => LOOK_LIGHT,
            Look::Moonlight(ColorScheme::Dark, Contrast::High) => LOOK_HIGH_CONTRAST_DARK,
            Look::Moonlight(ColorScheme::Light, Contrast::High) => LOOK_HIGH_CONTRAST_LIGHT,
            Look::Colourless => LOOK_COLOURLESS,
        }
    }

    const fn from_tag(tag: u8) -> Option<Look> {
        match tag {
            LOOK_DARK => Some(Look::Moonlight(ColorScheme::Dark, Contrast::Standard)),
            LOOK_LIGHT => Some(Look::Moonlight(ColorScheme::Light, Contrast::Standard)),
            LOOK_HIGH_CONTRAST_DARK => Some(Look::Moonlight(ColorScheme::Dark, Contrast::High)),
            LOOK_HIGH_CONTRAST_LIGHT => Some(Look::Moonlight(ColorScheme::Light, Contrast::High)),
            LOOK_COLOURLESS => Some(Look::Colourless),
            _ => None,
        }
    }

    pub fn recolour(self, buffer: &mut Buffer) {
        with_active_look(|slot| slot.store(self.tag(), Ordering::Relaxed));
        match self {
            Look::DARK => {}
            Look::Moonlight(scheme, contrast) => {
                let to = tokens(Theme::of(scheme, contrast), Tints::of(scheme, contrast));
                for cell in &mut buffer.content {
                    let fg = token_of(cell.fg);
                    let bg = token_of(cell.bg);
                    let underline = token_of(cell.underline_color);
                    if let Some(at) = fg {
                        cell.fg = colour_of(to[at]);
                    }
                    if let Some(at) = bg {
                        cell.bg = colour_of(to[at]);
                    }
                    if let Some(at) = underline {
                        cell.underline_color = colour_of(to[at]);
                    }
                    let is_moonlight = fg.is_some() || bg.is_some() || underline.is_some();
                    if contrast == Contrast::High && is_moonlight {
                        cell.modifier.remove(Modifier::DIM);
                    }
                }
            }
            Look::Colourless => {
                for cell in &mut buffer.content {
                    let fg = token_of(cell.fg);
                    let bg = token_of(cell.bg);
                    let underline = token_of(cell.underline_color);
                    if let Some(at) = bg {
                        let ground = TOKENS[at];
                        if ground.same(DARK_TINTS.cursor) {
                            cell.modifier.insert(Modifier::BOLD | Modifier::UNDERLINED);
                        } else if REVERSED_GROUNDS.contains(&ground) {
                            cell.modifier.insert(Modifier::REVERSED);
                        }
                        cell.bg = Color::Reset;
                    }
                    if fg.is_some() {
                        cell.fg = Color::Reset;
                    }
                    if underline.is_some() {
                        cell.underline_color = Color::Reset;
                    }
                    let is_moonlight = fg.is_some() || bg.is_some() || underline.is_some();
                    if is_moonlight {
                        cell.modifier.remove(Modifier::DIM);
                    }
                }
            }
        }
    }
}

fn token_of(colour: Color) -> Option<usize> {
    match colour {
        Color::Rgb(red, green, blue) => token_at(rgb(red, green, blue)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    Moonlight {
        chosen: Chosen,
        guessed: Option<ColorScheme>,
    },
    Colourless,
}

impl Default for Appearance {
    fn default() -> Appearance {
        Appearance::Moonlight {
            chosen: Chosen::Auto,
            guessed: None,
        }
    }
}

impl Appearance {
    #[must_use]
    pub fn of_env(chosen: Chosen) -> Appearance {
        if env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
            return Appearance::Colourless;
        }
        let guessed = env::var("COLORFGBG")
            .ok()
            .and_then(|said| scheme_of_fgbg(&said));
        Appearance::Moonlight { chosen, guessed }
    }

    #[must_use]
    pub fn look(self, background: Option<Rgb>) -> Look {
        match self {
            Appearance::Colourless => Look::Colourless,
            Appearance::Moonlight {
                chosen: Chosen::Fixed(scheme, contrast),
                ..
            } => Look::Moonlight(scheme, contrast),
            Appearance::Moonlight {
                chosen: Chosen::Auto,
                guessed,
            } => {
                let scheme = background
                    .map(Rgb::scheme)
                    .or(guessed)
                    .unwrap_or(ColorScheme::Dark);
                Look::Moonlight(scheme, Contrast::Standard)
            }
        }
    }
}

fn scheme_of_fgbg(said: &str) -> Option<ColorScheme> {
    let background: u8 = said.rsplit(';').next()?.parse().ok()?;
    match background {
        0..=6 | 8 => Some(ColorScheme::Dark),
        7 | 9..=15 => Some(ColorScheme::Light),
        _ => None,
    }
}

#[cfg(test)]
pub fn all() -> [Color; TOKENS_LEN] {
    TOKENS.map(colour_of)
}

#[cfg(test)]
pub fn all_of(scheme: ColorScheme, contrast: Contrast) -> [Color; TOKENS_LEN] {
    tokens(Theme::of(scheme, contrast), Tints::of(scheme, contrast)).map(colour_of)
}

#[cfg(test)]
fn contrast_min_of(symbol: &str) -> Option<f64> {
    let drawn = symbol.trim();
    let is_stroke = |ch| {
        matches!(
            ch,
            '\u{2500}'..='\u{257F}' | '░' | '▏' | '▕' | '▸' | '▹' | '▶'
        )
    };
    let is_block = |ch| matches!(ch, '\u{2580}'..='\u{259F}');
    if drawn.is_empty() {
        None
    } else if drawn.chars().all(is_stroke) {
        Some(moonlight::NON_TEXT_CONTRAST_MIN)
    } else if drawn.chars().all(is_block) {
        None
    } else {
        Some(moonlight::READABLE_CONTRAST_MIN)
    }
}

#[cfg(test)]
fn dimmed(foreground: Rgb, ground: Rgb) -> Rgb {
    rgb(
        foreground.red.midpoint(ground.red),
        foreground.green.midpoint(ground.green),
        foreground.blue.midpoint(ground.blue),
    )
}

#[cfg(test)]
fn assert_buffer_contrast_in(
    buffer: &Buffer,
    scheme: ColorScheme,
    contrast: Contrast,
    context: &str,
) {
    let mut painted = buffer.clone();
    Look::Moonlight(scheme, contrast).recolour(&mut painted);
    let theme = Theme::of(scheme, contrast);
    for pos in painted.area.positions() {
        let cell = &painted[pos];
        let symbol = cell.symbol();
        let Some(floor) = contrast_min_of(symbol) else {
            continue;
        };
        let fg = match cell.fg {
            Color::Rgb(red, green, blue) => rgb(red, green, blue),
            Color::Reset => theme.text,
            _ => continue,
        };
        let bg = match cell.bg {
            Color::Rgb(red, green, blue) => rgb(red, green, blue),
            Color::Reset => theme.ink,
            _ => continue,
        };
        let effective = if cell.modifier.contains(Modifier::DIM) {
            dimmed(fg, bg)
        } else {
            fg
        };
        let ratio = effective.contrast(bg);
        assert!(
            ratio >= floor,
            "{context}: cell ({}, {}) {:?} in {scheme:?} {contrast:?} has contrast \
             {ratio:.2}:1 (fg={fg:?}, effective={effective:?}, bg={bg:?}, dim={}), below {floor}:1",
            pos.x,
            pos.y,
            symbol,
            cell.modifier.contains(Modifier::DIM),
        );
    }
}

#[cfg(test)]
pub fn assert_buffer_contrast(buffer: &Buffer, context: &str) {
    let themes = [
        (ColorScheme::Dark, Contrast::Standard),
        (ColorScheme::Light, Contrast::Standard),
        (ColorScheme::Dark, Contrast::High),
        (ColorScheme::Light, Contrast::High),
    ];
    for (scheme, contrast) in themes {
        assert_buffer_contrast_in(buffer, scheme, contrast, context);
    }
}

#[cfg(test)]
mod tests {
    use lune_protocol::moonlight::{HIGH_CONTRAST_DARK, LIGHT};
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    use super::*;

    const LOOKS: [Look; 5] = [
        Look::DARK,
        Look::Moonlight(ColorScheme::Light, Contrast::Standard),
        Look::Moonlight(ColorScheme::Dark, Contrast::High),
        Look::Moonlight(ColorScheme::Light, Contrast::High),
        Look::Colourless,
    ];

    fn painted(style: Style) -> Buffer {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        buffer[(0, 0)].set_symbol("a").set_style(style);
        buffer[(1, 0)]
            .set_symbol("b")
            .set_style(Style::new().fg(Color::Rgb(1, 2, 3)).bg(Color::Indexed(4)));
        buffer
    }

    #[test]
    fn dark_moonlight_paints_every_cell_as_drawn() {
        let style = Style::new().fg(MUTE).bg(LIFTED).underline_color(RED);
        let mut buffer = painted(style);
        let drawn = buffer.clone();
        Look::DARK.recolour(&mut buffer);
        assert_eq!(buffer, drawn);
    }

    #[test]
    fn another_theme_swaps_each_moonlight_colour_for_its_own() {
        let mut buffer = painted(Style::new().fg(ACCENT).bg(SURFACE).underline_color(RED));
        Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut buffer);
        let cell = &buffer[(0, 0)];
        assert_eq!(cell.fg, colour_of(LIGHT.mauve));
        assert_eq!(cell.bg, colour_of(LIGHT.surface));
        assert_eq!(cell.underline_color, colour_of(LIGHT.red));
        assert_eq!(buffer[(1, 0)].fg, Color::Rgb(1, 2, 3));
        assert_eq!(buffer[(1, 0)].bg, Color::Indexed(4));

        let mut buffer = painted(Style::new().fg(TEXT).bg(ADDED));
        Look::Moonlight(ColorScheme::Dark, Contrast::High).recolour(&mut buffer);
        assert_eq!(buffer[(0, 0)].fg, colour_of(HIGH_CONTRAST_DARK.text));
        assert_eq!(buffer[(0, 0)].bg, colour_of(HIGH_CONTRAST_DARK_TINTS.added));
    }

    #[test]
    fn every_moonlight_colour_has_a_place_in_every_theme() {
        let named = [
            INK,
            TEXT,
            SURFACE,
            LIFTED,
            RAISED,
            RED,
            GREEN,
            YELLOW,
            BLUE,
            MAUVE,
            CYAN,
            PEACH,
            MUTE,
            RULE,
            EDGE,
            DELETED,
            DELETED_EMPHASIS,
            ADDED,
            ADDED_EMPHASIS,
            CURSOR,
            SELECTED,
            FOUND,
            HEADER,
            SELECTION_FOCUSED,
            SELECTION_BOX,
        ];
        assert_eq!(named.len(), TOKENS_LEN);
        for look in LOOKS {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
            for colour in named {
                buffer[(0, 0)].set_style(Style::new().fg(colour));
                look.recolour(&mut buffer);
                let worn = buffer[(0, 0)].fg;
                if look == Look::DARK {
                    assert_eq!(worn, colour);
                } else {
                    assert_ne!(worn, colour, "{look:?} recolours {colour:?}");
                }
            }
        }
    }

    #[test]
    fn colourless_keeps_hierarchy_with_reverse_and_bold() {
        let mut buffer = painted(Style::new().fg(INK).bg(ACCENT).add_modifier(Modifier::BOLD));
        Look::Colourless.recolour(&mut buffer);
        let badge = &buffer[(0, 0)];
        assert_eq!((badge.fg, badge.bg), (Color::Reset, Color::Reset));
        assert!(badge.modifier.contains(Modifier::REVERSED | Modifier::BOLD));
        assert_eq!(buffer[(1, 0)].fg, Color::Rgb(1, 2, 3));

        let mut buffer = painted(Style::new().fg(TEXT).bg(LIFTED));
        Look::Colourless.recolour(&mut buffer);
        assert!(!buffer[(0, 0)].modifier.contains(Modifier::REVERSED));

        for selection_bg in [SELECTION_FOCUSED, SELECTION_BOX] {
            let mut buffer = painted(Style::new().fg(TEXT).bg(selection_bg));
            Look::Colourless.recolour(&mut buffer);
            assert!(buffer[(0, 0)].modifier.contains(Modifier::REVERSED));
        }

        let mut buffer = painted(Style::new().fg(MUTE).bg(RAISED));
        Look::Colourless.recolour(&mut buffer);
        let boxed = &buffer[(0, 0)];
        assert_eq!((boxed.fg, boxed.bg), (Color::Reset, Color::Reset));
        assert!(!boxed.modifier.contains(Modifier::REVERSED));

        for stroke in [RULE, EDGE] {
            let mut buffer = painted(Style::new().fg(stroke).bg(INK));
            Look::Colourless.recolour(&mut buffer);
            let cell = &buffer[(0, 0)];
            assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
            assert!(!cell.modifier.contains(Modifier::REVERSED));
        }
    }

    #[test]
    fn colourless_distinguishes_cursor_from_selected_modifiers() {
        let mut cursor_buf = painted(Style::new().fg(TEXT).bg(CURSOR));
        Look::Colourless.recolour(&mut cursor_buf);
        let cursor_cell = &cursor_buf[(0, 0)];
        assert_eq!(
            (cursor_cell.fg, cursor_cell.bg),
            (Color::Reset, Color::Reset)
        );
        assert!(
            cursor_cell
                .modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
        );
        assert!(!cursor_cell.modifier.contains(Modifier::REVERSED));

        let mut selected_buf = painted(Style::new().fg(TEXT).bg(SELECTED));
        Look::Colourless.recolour(&mut selected_buf);
        let selected_cell = &selected_buf[(0, 0)];
        assert_eq!(
            (selected_cell.fg, selected_cell.bg),
            (Color::Reset, Color::Reset)
        );
        assert!(selected_cell.modifier.contains(Modifier::REVERSED));
        assert!(!selected_cell.modifier.contains(Modifier::UNDERLINED));
        assert_ne!(cursor_cell.modifier, selected_cell.modifier);
    }

    #[test]
    fn a_colour_lune_did_not_pick_is_never_taken_for_a_moonlight_one() {
        let Color::Rgb(red, green, blue) = MUTE else {
            panic!("moonlight colours are rgb");
        };
        let stepped = foreign(red, green, blue);
        assert_eq!(stepped, Color::Rgb(red, green, blue + 1));
        assert_eq!(foreign(1, 2, 3), Color::Rgb(1, 2, 3));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
        buffer[(0, 0)].set_style(Style::new().fg(stepped));
        Look::Moonlight(ColorScheme::Light, Contrast::Standard).recolour(&mut buffer);
        assert_eq!(buffer[(0, 0)].fg, stepped);
    }

    #[test]
    fn the_terminal_background_picks_light_or_dark_unless_a_theme_is_set() {
        let auto = Appearance::default();
        let white = Some(rgb(0xff, 0xff, 0xff));
        let black = Some(rgb(0x10, 0x10, 0x10));
        let light = Look::Moonlight(ColorScheme::Light, Contrast::Standard);
        assert_eq!(auto.look(None), Look::DARK);
        assert_eq!(auto.look(white), light);
        assert_eq!(auto.look(black), Look::DARK);

        let guessed = Appearance::Moonlight {
            chosen: Chosen::Auto,
            guessed: Some(ColorScheme::Light),
        };
        assert_eq!(guessed.look(None), light);
        assert_eq!(guessed.look(black), Look::DARK);

        let high = Appearance::Moonlight {
            chosen: Chosen::Fixed(ColorScheme::Dark, Contrast::High),
            guessed: Some(ColorScheme::Light),
        };
        assert_eq!(
            high.look(white),
            Look::Moonlight(ColorScheme::Dark, Contrast::High)
        );

        let colourless = Appearance::Colourless;
        assert_eq!(colourless.look(white), Look::Colourless);
    }

    #[test]
    fn colorfgbg_names_the_background_last() {
        assert_eq!(scheme_of_fgbg("15;0"), Some(ColorScheme::Dark));
        assert_eq!(scheme_of_fgbg("0;15"), Some(ColorScheme::Light));
        assert_eq!(scheme_of_fgbg("0;default;7"), Some(ColorScheme::Light));
        assert_eq!(scheme_of_fgbg("15;8"), Some(ColorScheme::Dark));
        assert_eq!(scheme_of_fgbg("15;default"), None);
        assert_eq!(scheme_of_fgbg("0;16"), None);
        assert_eq!(scheme_of_fgbg(""), None);
    }

    fn floor(contrast: Contrast) -> f64 {
        match contrast {
            Contrast::Standard => moonlight::READABLE_CONTRAST_MIN,
            Contrast::High => 5.0,
        }
    }

    #[test]
    fn text_stays_readable_on_every_tint() {
        for scheme in [ColorScheme::Dark, ColorScheme::Light] {
            for contrast in [Contrast::Standard, Contrast::High] {
                let theme = Theme::of(scheme, contrast);
                let floor = floor(contrast);
                let tints = Tints::of(scheme, contrast);
                let painted_raw = [tints.deleted, tints.cursor, tints.header];
                for tint in tints.all() {
                    let promoted = (scheme, contrast) == (ColorScheme::Dark, Contrast::Standard)
                        && !painted_raw.contains(&tint);
                    for foreground in [
                        theme.text,
                        theme.mute,
                        theme.red,
                        theme.green,
                        theme.yellow,
                        theme.blue,
                        theme.mauve,
                        theme.cyan,
                        theme.peach,
                    ] {
                        let effective = if promoted {
                            theme.readable_on(foreground, tint)
                        } else {
                            foreground
                        };
                        let ratio = effective.contrast(tint);
                        assert!(
                            ratio >= floor,
                            "{foreground:?} (effective {effective:?}) on {tint:?} in \
                             {scheme:?} {contrast:?} is {ratio:.2}:1, below {floor}:1"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn inherited_foregrounds_follow_the_span_background() {
        let line = Line::from(vec![
            ratatui::text::Span::styled("x", Style::new().bg(RAISED)),
            ratatui::text::Span::styled("y", Style::new().bg(SURFACE)),
        ])
        .style(Style::new().fg(MUTE));
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        for ground in [SURFACE, LIFTED] {
            buffer.set_line(0, 0, &line_on(line.clone(), ground), 2);
            assert_eq!(buffer[(0, 0)].fg, TEXT);
            assert_eq!(buffer[(1, 0)].fg, MUTE);
            assert_buffer_contrast(&buffer, "inherited foreground");
        }
    }

    #[test]
    fn surface_safe_helpers_promote_failing_foregrounds_and_preserve_explicit_span_grounds() {
        assert_eq!(readable_on(MUTE, LIFTED), TEXT);
        assert_eq!(readable_on(MUTE, RAISED), TEXT);
        assert_eq!(readable_on(RED, RAISED), TEXT);
        assert_eq!(readable_on(BLUE, RAISED), TEXT);
        assert_eq!(readable_on(MAUVE, RAISED), TEXT);
        assert_eq!(readable_on(RED, LIFTED), RED);
        assert_eq!(readable_on(BLUE, LIFTED), BLUE);
        assert_eq!(readable_on(MAUVE, LIFTED), MAUVE);
        assert_eq!(readable_on(MUTE, SURFACE), MUTE);

        let badge = ratatui::text::Span::styled("a", Style::new().fg(INK).bg(YELLOW));
        let secondary = ratatui::text::Span::styled("meta", Style::new().fg(MUTE));
        let promoted = line_on(Line::from(vec![badge, secondary]), LIFTED);
        assert_eq!(promoted.style.bg, Some(LIFTED));
        assert_eq!(promoted.spans[0].style.fg, Some(INK));
        assert_eq!(promoted.spans[0].style.bg, Some(YELLOW));
        assert_eq!(promoted.spans[1].style.fg, Some(TEXT));

        let mut buffer = Buffer::empty(Rect::new(0, 0, 5, 1));
        buffer.set_line(0, 0, &promoted, 5);
        assert_buffer_contrast(&buffer, "promoted line_on");
    }

    #[test]
    #[should_panic(expected = "below 4.5:1")]
    fn assert_buffer_contrast_catches_muted_text_on_lifted_surface() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
        buffer[(0, 0)]
            .set_symbol("x")
            .set_style(Style::new().fg(MUTE).bg(LIFTED));
        assert_buffer_contrast(&buffer, "unpromoted mute on lifted");
    }

    #[test]
    fn assert_buffer_contrast_holds_strokes_to_the_non_text_floor() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 4, 1));
        for (x, symbol, foreground, ground) in [
            (0, "│", RULE, INK),
            (1, "░", RULE, SURFACE),
            (2, "─", EDGE, LIFTED),
            (3, "╭", EDGE, RAISED),
        ] {
            buffer[(x, 0)]
                .set_symbol(symbol)
                .set_style(Style::new().fg(foreground).bg(ground));
        }
        assert_buffer_contrast(&buffer, "strokes");
    }

    #[test]
    #[should_panic(expected = "below 3:1")]
    fn assert_buffer_contrast_catches_a_stroke_in_a_ground_colour() {
        let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
        buffer[(0, 0)]
            .set_symbol("│")
            .set_style(Style::new().fg(LIFTED).bg(INK));
        assert_buffer_contrast(&buffer, "lifted stroke on ink");
    }

    #[test]
    fn every_selection_marker_fills_the_gutter() {
        for state in [
            SelectionState::None,
            SelectionState::Focused,
            SelectionState::Resting,
        ] {
            assert_eq!(state.marker_span(INK).width(), SELECTION_GUTTER);
            for width in 0..=3 {
                let mut buffer = Buffer::with_lines(["abcd"]);
                paint_selection_row(&mut buffer, Rect::new(0, 0, width, 1), state, INK);
                let painted = usize::from(width).min(SELECTION_GUTTER);
                let marker: String = state.marker().chars().take(painted).collect();
                let expected = Buffer::with_lines([format!("{marker}{}", &"abcd"[painted..])]);
                for x in 0..4 {
                    assert_eq!(buffer[(x, 0)].symbol(), expected[(x, 0)].symbol());
                }
            }
        }
    }

    #[test]
    fn selection_markers_meet_non_text_contrast_across_all_themes_and_grounds() {
        let grounds = [
            INK,
            SURFACE,
            LIFTED,
            CURSOR,
            SELECTION_FOCUSED,
            SELECTION_BOX,
        ];
        for ground in grounds {
            for state in [SelectionState::Focused, SelectionState::Resting] {
                let line = selection_line(
                    Line::from(Span::styled("item", Style::new().fg(TEXT))),
                    state,
                    ground,
                );
                let mut buffer = Buffer::empty(Rect::new(0, 0, 8, 1));
                buffer.set_line(0, 0, &line, 8);
                assert_buffer_contrast(&buffer, "selection_line");

                let mut painted_buf = Buffer::empty(Rect::new(0, 0, 8, 1));
                painted_buf.set_string(2, 0, "item", Style::new().fg(TEXT));
                paint_selection_row(&mut painted_buf, Rect::new(0, 0, 8, 1), state, ground);
                assert_buffer_contrast(&painted_buf, "paint_selection_row");
            }
        }
    }

    #[test]
    fn colourless_reverses_only_focused_selection_rows_not_modal_interiors() {
        let mut modal = Buffer::empty(Rect::new(0, 0, 12, 2));
        let unselected = selection_line(
            Line::from(Span::styled("alpha", Style::new().fg(TEXT))),
            SelectionState::None,
            LIFTED,
        );
        let focused = selection_line(
            Line::from(Span::styled("beta", Style::new().fg(TEXT))),
            SelectionState::Focused,
            SELECTION_BOX,
        );
        modal.set_line(0, 0, &unselected, 12);
        modal.set_line(0, 1, &focused, 12);
        Look::Colourless.recolour(&mut modal);
        assert_eq!(modal[(0, 0)].symbol(), " ");
        assert!(!modal[(0, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!modal[(2, 0)].modifier.contains(Modifier::REVERSED));
        assert_eq!(modal[(0, 1)].symbol(), "▸");
        assert!(modal[(0, 1)].modifier.contains(Modifier::REVERSED));
        assert!(modal[(2, 1)].modifier.contains(Modifier::REVERSED));

        let mut pane = Buffer::empty(Rect::new(0, 0, 12, 3));
        let focused_row = selection_line(
            Line::from(Span::styled("main", Style::new().fg(TEXT))),
            SelectionState::Focused,
            SELECTION_FOCUSED,
        );
        let resting_row = selection_line(
            Line::from(Span::styled("work", Style::new().fg(TEXT))),
            SelectionState::Resting,
            SURFACE,
        );
        let plain_row = selection_line(
            Line::from(Span::styled("idle", Style::new().fg(TEXT))),
            SelectionState::None,
            Color::Reset,
        );
        pane.set_line(0, 0, &focused_row, 12);
        pane.set_line(0, 1, &resting_row, 12);
        pane.set_line(0, 2, &plain_row, 12);
        Look::Colourless.recolour(&mut pane);
        assert_eq!(pane[(0, 0)].symbol(), "▸");
        assert!(pane[(0, 0)].modifier.contains(Modifier::REVERSED));
        assert_eq!(pane[(0, 1)].symbol(), "▹");
        assert!(!pane[(0, 1)].modifier.contains(Modifier::REVERSED));
        assert_eq!(pane[(0, 2)].symbol(), " ");
        assert!(!pane[(0, 2)].modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn recolour_strips_dim_from_moonlight_cells_in_high_contrast_and_colourless() {
        let mut base = Buffer::empty(Rect::new(0, 0, 4, 1));
        base[(0, 0)].set_symbol("a").set_style(
            Style::new()
                .fg(MUTE)
                .add_modifier(Modifier::DIM | Modifier::ITALIC),
        );
        base[(1, 0)]
            .set_symbol("b")
            .set_style(Style::new().bg(SURFACE).add_modifier(Modifier::DIM));
        base[(2, 0)].set_symbol("c").set_style(
            Style::new()
                .fg(foreign(0x96, 0x92, 0xb0))
                .bg(Color::Indexed(4))
                .add_modifier(Modifier::DIM),
        );
        base[(3, 0)]
            .set_symbol("d")
            .set_style(Style::new().add_modifier(Modifier::DIM));

        for look in [
            Look::Moonlight(ColorScheme::Dark, Contrast::High),
            Look::Moonlight(ColorScheme::Light, Contrast::High),
            Look::Colourless,
        ] {
            let mut buffer = base.clone();
            look.recolour(&mut buffer);
            assert!(
                !buffer[(0, 0)].modifier.contains(Modifier::DIM),
                "{look:?} strips dim on moonlight fg"
            );
            assert!(
                buffer[(0, 0)].modifier.contains(Modifier::ITALIC),
                "{look:?} keeps italic on moonlight fg"
            );
            assert!(
                !buffer[(1, 0)].modifier.contains(Modifier::DIM),
                "{look:?} strips dim on moonlight bg"
            );
            assert!(
                buffer[(2, 0)].modifier.contains(Modifier::DIM),
                "{look:?} preserves dim on foreign child terminal cell"
            );
            assert!(
                buffer[(3, 0)].modifier.contains(Modifier::DIM),
                "{look:?} preserves dim on default child terminal cell"
            );
        }

        for look in [
            Look::DARK,
            Look::Moonlight(ColorScheme::Light, Contrast::Standard),
        ] {
            let mut buffer = base.clone();
            look.recolour(&mut buffer);
            assert!(buffer[(2, 0)].modifier.contains(Modifier::DIM));
            assert!(buffer[(3, 0)].modifier.contains(Modifier::DIM));
        }
    }

    #[test]
    fn assert_buffer_contrast_rejects_dimmed_text_and_mute_across_themes() {
        for fg in [TEXT, MUTE, Color::Reset] {
            for bg in [INK, SURFACE, LIFTED, Color::Reset] {
                let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
                buffer[(0, 0)]
                    .set_symbol("a")
                    .set_style(Style::new().fg(fg).bg(bg).add_modifier(Modifier::DIM));
                let failed = std::panic::catch_unwind(|| {
                    assert_buffer_contrast(&buffer, "dimmed cell");
                });
                assert!(
                    failed.is_err(),
                    "assert_buffer_contrast must reject dimmed fg={fg:?} on bg={bg:?}"
                );
            }
        }

        for (scheme, contrast) in [
            (ColorScheme::Dark, Contrast::Standard),
            (ColorScheme::Light, Contrast::Standard),
            (ColorScheme::Light, Contrast::High),
        ] {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
            buffer[(0, 0)]
                .set_symbol("a")
                .set_style(Style::new().add_modifier(Modifier::DIM));
            let failed = std::panic::catch_unwind(|| {
                assert_buffer_contrast_in(&buffer, scheme, contrast, "dimmed reset");
            });
            assert!(
                failed.is_err(),
                "dimmed default text must fail in {scheme:?} {contrast:?}"
            );
        }

        for (scheme, contrast) in [
            (ColorScheme::Dark, Contrast::High),
            (ColorScheme::Light, Contrast::High),
        ] {
            let theme = Theme::of(scheme, contrast);
            for bg in [theme.ink, theme.surface, theme.lifted] {
                let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
                buffer[(0, 0)].set_symbol("a").set_style(
                    Style::new()
                        .fg(foreign(theme.mute.red, theme.mute.green, theme.mute.blue))
                        .bg(foreign(bg.red, bg.green, bg.blue))
                        .add_modifier(Modifier::DIM),
                );
                let failed = std::panic::catch_unwind(|| {
                    assert_buffer_contrast_in(&buffer, scheme, contrast, "dimmed hc mute");
                });
                assert!(
                    failed.is_err(),
                    "dimmed mute must fail in {scheme:?} {contrast:?} on {bg:?}"
                );
            }
        }
    }

    #[test]
    fn mute_cell_keeps_contrast_across_moonlight_foreign_indexed_and_modified_cells() {
        let foreign_grounds = [
            foreign(0xff, 0xff, 0xff),
            foreign(0x00, 0x00, 0x00),
            foreign(0x20, 0x20, 0x20),
            foreign(0x45, 0x45, 0x45),
            foreign(0x80, 0x80, 0x80),
            foreign(0xff, 0x00, 0xff),
            foreign(0x00, 0xff, 0x00),
        ];
        for bg in foreign_grounds {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
            buffer[(0, 0)].set_symbol("a").set_style(
                Style::new()
                    .fg(foreign(0x10, 0x20, 0x30))
                    .bg(bg)
                    .add_modifier(Modifier::DIM | Modifier::REVERSED),
            );
            mute_cell(&mut buffer[(0, 0)]);
            assert_eq!(buffer[(0, 0)].bg, bg);
            assert!(token_of(buffer[(0, 0)].fg).is_none());
            assert!(!buffer[(0, 0)].modifier.contains(Modifier::DIM));
            assert!(!buffer[(0, 0)].modifier.contains(Modifier::REVERSED));
            assert_buffer_contrast(&buffer, "muted foreign rgb cell");
            let mut colourless = buffer.clone();
            Look::Colourless.recolour(&mut colourless);
            assert_eq!(colourless[(0, 0)].fg, buffer[(0, 0)].fg);
            assert_eq!(colourless[(0, 0)].bg, bg);
        }

        let mut indexed = Buffer::empty(Rect::new(0, 0, 1, 1));
        indexed[(0, 0)].set_symbol("a").set_style(
            Style::new()
                .fg(Color::Indexed(0))
                .bg(Color::Indexed(15))
                .add_modifier(Modifier::DIM | Modifier::REVERSED),
        );
        mute_cell(&mut indexed[(0, 0)]);
        assert_eq!(indexed[(0, 0)].fg, MUTE);
        assert_eq!(indexed[(0, 0)].bg, Color::Reset);
        assert!(!indexed[(0, 0)].modifier.contains(Modifier::DIM));
        assert!(!indexed[(0, 0)].modifier.contains(Modifier::REVERSED));
        assert_buffer_contrast(&indexed, "muted indexed cell");

        for ground in [Color::Reset].into_iter().chain(all()) {
            let mut buffer = Buffer::empty(Rect::new(0, 0, 1, 1));
            buffer[(0, 0)].set_symbol("a").set_style(
                Style::new()
                    .fg(TEXT)
                    .bg(ground)
                    .add_modifier(Modifier::DIM | Modifier::REVERSED),
            );
            mute_cell(&mut buffer[(0, 0)]);
            if ground != RULE && ground != EDGE {
                assert_eq!(buffer[(0, 0)].bg, ground);
            }
            assert!(!buffer[(0, 0)].modifier.contains(Modifier::DIM));
            assert!(!buffer[(0, 0)].modifier.contains(Modifier::REVERSED));
            assert_buffer_contrast(&buffer, "muted moonlight ground cell");
        }
    }

    #[test]
    fn ribbon_palette_uses_theme_and_tint_tokens_and_none_for_colourless() {
        assert!(ribbon_palette(Look::Colourless).is_none());

        let dark = ribbon_palette(Look::DARK).expect("dark look has ribbon palette");
        assert_eq!(
            Color::Rgb(dark.red_fill.r, dark.red_fill.g, dark.red_fill.b),
            DELETED_EMPHASIS
        );
        assert_eq!(
            Color::Rgb(dark.green_fill.r, dark.green_fill.g, dark.green_fill.b),
            ADDED_EMPHASIS
        );
        assert_eq!(
            Color::Rgb(dark.red_edge.r, dark.red_edge.g, dark.red_edge.b),
            RED
        );
        assert_eq!(
            Color::Rgb(dark.green_edge.r, dark.green_edge.g, dark.green_edge.b),
            GREEN
        );

        for scheme in [ColorScheme::Dark, ColorScheme::Light] {
            for contrast in [Contrast::Standard, Contrast::High] {
                let look = Look::Moonlight(scheme, contrast);
                let pal = ribbon_palette(look).expect("moonlight look has ribbon palette");
                let theme = Theme::of(scheme, contrast);
                let tints = Tints::of(scheme, contrast);
                assert_eq!(pal.red_fill, ribbon_rgb(tints.deleted_emphasis));
                assert_eq!(pal.green_fill, ribbon_rgb(tints.added_emphasis));
                assert_eq!(pal.red_edge, ribbon_rgb(theme.red));
                assert_eq!(pal.green_edge, ribbon_rgb(theme.green));

                let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
                buf[(0, 0)].set_style(Style::new().fg(DELETED_EMPHASIS));
                buf[(1, 0)].set_style(Style::new().fg(ADDED_EMPHASIS));
                look.recolour(&mut buf);
                assert_eq!(
                    buf[(0, 0)].fg,
                    Color::Rgb(pal.red_fill.r, pal.red_fill.g, pal.red_fill.b)
                );
                assert_eq!(
                    buf[(1, 0)].fg,
                    Color::Rgb(pal.green_fill.r, pal.green_fill.g, pal.green_fill.b)
                );
            }
        }
    }

    #[test]
    fn active_look_tracks_latest_recolour() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 1));
        for look in LOOKS {
            look.recolour(&mut buf);
            assert_eq!(active_look(), look);
        }
        Look::DARK.recolour(&mut buf);
        assert_eq!(active_look(), Look::DARK);
    }
}
