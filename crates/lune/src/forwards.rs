use std::num::NonZeroU64;
use std::path::Path;
use std::time::SystemTime;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lune_domain::mux::TerminalKey;
use lune_protocol::forwards::{
    BindAddress, FORWARDS_MAX, ForwardId, ForwardSpec, ForwardUrl, LISTENING_PORTS_MAX, UrlPath,
    UrlScheme,
};
use luned::Destination;
use luned::api::ActiveForward;
use luned::forwards::{
    CloseTarget, ForwardEntry, ForwardHealth, ForwardReason, OpenSpec, OpenedForward,
};
use luned::log;
use luned::ports::ListeningPort;
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::cadence::Cadence;
use crate::fuzzy::SingleLine;
use crate::host::{Event, Events};
use crate::jobs;
use crate::machines::Machine;
use crate::menu::{self, Hint};
use crate::moonlight;
use crate::reach::{self, Luned};
use crate::sidebar::{ACCENT, ERROR, SpinnerFrame, WAITING};
use crate::sweep;

const WIDTH_MAX: u16 = 106;

const WIDTH_MIN: u16 = 40;

const HEIGHT_MAX: u16 = 22;

const HEIGHT_MIN: u16 = 9;

const MARGIN: u16 = 1;

const INPUT_BYTES_MAX: usize = 128;

const _: () = {
    assert!(WIDTH_MIN <= WIDTH_MAX);
    assert!(WIDTH_MIN >= 4);
    assert!(HEIGHT_MIN <= HEIGHT_MAX);
    assert!(HEIGHT_MIN >= 5);
    assert!(INPUT_BYTES_MAX > 0);
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FetchToken(NonZeroU64);

impl FetchToken {
    fn next(counter: &mut u64) -> Self {
        *counter = counter
            .checked_add(1)
            .expect("ports fetch token never overflows u64");
        Self(NonZeroU64::new(*counter).expect("incremented token is non-zero"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterOpenAction {
    OpenBrowser,
    YankUrl,
    NotifyOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AfterOpen {
    pub action: AfterOpenAction,
    pub scheme: UrlScheme,
    pub path: Option<UrlPath>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveAction {
    OpenBrowser,
    YankUrl,
}

impl ActiveAction {
    const fn after_open_action(self) -> AfterOpenAction {
        match self {
            Self::OpenBrowser => AfterOpenAction::OpenBrowser,
            Self::YankUrl => AfterOpenAction::YankUrl,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Keyed {
    Nothing,
    Close,
    FetchPorts {
        destination: Destination,
        token: FetchToken,
    },
    OpenForward {
        spec: OpenSpec,
        then: AfterOpen,
        close_modal: bool,
    },
    CloseForward {
        destination: Destination,
        id: ForwardId,
    },
    OpenUrl(ForwardUrl),
    YankUrl(ForwardUrl),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemotesUpdate {
    Kept,
    Switched {
        destination: Destination,
        token: FetchToken,
    },
    Empty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectedReplace {
    Kept,
    Switched(Destination),
    Empty,
}
#[derive(Debug)]
struct SelectedRemotes {
    items: Vec<Destination>,
    selected: usize,
}

impl SelectedRemotes {
    fn new(items: Vec<Destination>, initial: Option<&Destination>) -> Option<Self> {
        if items.is_empty() {
            return None;
        }
        let selected = initial
            .and_then(|destination| items.iter().position(|remote| remote == destination))
            .unwrap_or(0);
        assert!(selected < items.len());
        Some(Self { items, selected })
    }

    fn current(&self) -> &Destination {
        assert_ne!(self.items.len(), 0);
        assert!(self.selected < self.items.len());
        &self.items[self.selected]
    }

    fn len(&self) -> usize {
        assert_ne!(self.items.len(), 0);
        self.items.len()
    }

    fn index(&self) -> usize {
        assert!(self.selected < self.items.len());
        self.selected
    }

    fn next(&mut self) {
        assert_ne!(self.items.len(), 0);
        self.selected = (self.selected + 1) % self.items.len();
        assert!(self.selected < self.items.len());
    }

    fn prev(&mut self) {
        assert_ne!(self.items.len(), 0);
        self.selected = if self.selected == 0 {
            self.items.len() - 1
        } else {
            self.selected - 1
        };
        assert!(self.selected < self.items.len());
    }

    fn replace(&mut self, items: Vec<Destination>) -> SelectedReplace {
        if items.is_empty() {
            return SelectedReplace::Empty;
        }
        let previous = self.current().clone();
        self.items = items;
        if let Some(index) = self
            .items
            .iter()
            .position(|destination| *destination == previous)
        {
            self.selected = index;
            assert!(self.selected < self.items.len());
            SelectedReplace::Kept
        } else {
            self.selected = 0;
            assert!(self.selected < self.items.len());
            SelectedReplace::Switched(self.current().clone())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PortsState {
    Loading(FetchToken),
    Loaded(Vec<ListeningPort>),
    Failed(ForwardReason),
}

#[derive(Clone, Debug)]
enum Row {
    Manual {
        spec: ForwardSpec,
        label: String,
    },
    Active {
        forward: ForwardEntry,
        detail: String,
    },
    Listening {
        port: ListeningPort,
        detail: String,
    },
}

#[derive(Debug)]
pub struct ForwardsModal {
    remotes: SelectedRemotes,
    focused_terminal: Option<TerminalKey>,
    focused_worktree: Option<String>,
    ports: PortsState,
    next_fetch: u64,
    active: Vec<ForwardEntry>,
    input: SingleLine<INPUT_BYTES_MAX>,
    cursor: usize,
}

#[must_use]
pub fn fits(over: Rect) -> bool {
    over.width >= WIDTH_MIN && over.height >= HEIGHT_MIN + 2 * MARGIN
}

#[must_use]
pub fn parse_active_forwards(raw: &[ActiveForward]) -> Vec<ForwardEntry> {
    let mut parsed = Vec::with_capacity(raw.len().min(FORWARDS_MAX));
    let mut dropped = 0usize;
    for item in raw.iter().take(FORWARDS_MAX) {
        match ForwardEntry::parse_api(item) {
            Ok(entry) => parsed.push(entry),
            Err(why) => {
                dropped += 1;
                if dropped == 1 {
                    log::say(&format!(
                        "forwards: ignored malformed active forward: {why}"
                    ));
                }
            }
        }
    }
    if dropped > 1 {
        log::say(&format!(
            "forwards: ignored {dropped} malformed active forwards in total"
        ));
    }
    if raw.len() > FORWARDS_MAX {
        log::say(&format!(
            "forwards: truncated {} active forwards to {FORWARDS_MAX}",
            raw.len()
        ));
    }
    assert!(parsed.len() <= FORWARDS_MAX);
    parsed
}

impl ForwardsModal {
    #[must_use]
    pub fn open(
        remotes: Vec<Destination>,
        initial: Option<&Destination>,
        focused_terminal: Option<TerminalKey>,
        focused_worktree: Option<String>,
        active: Vec<ForwardEntry>,
    ) -> Option<(Self, FetchToken)> {
        assert!(active.len() <= FORWARDS_MAX);
        let remotes = SelectedRemotes::new(remotes, initial)?;
        let mut next_fetch = 0;
        let token = FetchToken::next(&mut next_fetch);
        Some((
            Self {
                remotes,
                focused_terminal,
                focused_worktree,
                ports: PortsState::Loading(token),
                next_fetch,
                active,
                input: SingleLine::new(),
                cursor: 0,
            },
            token,
        ))
    }

    fn begin_fetch(&mut self) -> FetchToken {
        let token = FetchToken::next(&mut self.next_fetch);
        self.ports = PortsState::Loading(token);
        token
    }

    #[must_use]
    pub fn destination(&self) -> &Destination {
        self.remotes.current()
    }

    pub fn update_active(&mut self, active: Vec<ForwardEntry>) {
        assert!(active.len() <= FORWARDS_MAX);
        self.active = active;
        let row_count = self.rows().len();
        self.clamp_cursor_to(row_count);
    }

    pub fn update_remotes(&mut self, remotes: Vec<Destination>) -> RemotesUpdate {
        match self.remotes.replace(remotes) {
            SelectedReplace::Kept => RemotesUpdate::Kept,
            SelectedReplace::Switched(destination) => {
                let token = self.begin_fetch();
                self.cursor = 0;
                RemotesUpdate::Switched { destination, token }
            }
            SelectedReplace::Empty => RemotesUpdate::Empty,
        }
    }

    pub fn heard_ports(
        &mut self,
        destination: &Destination,
        token: FetchToken,
        ports: Result<Vec<ListeningPort>, String>,
    ) {
        if self.destination() != destination {
            return;
        }
        if !matches!(self.ports, PortsState::Loading(expected) if expected == token) {
            return;
        }
        self.ports = match ports {
            Ok(list) => {
                assert!(list.len() <= LISTENING_PORTS_MAX);
                PortsState::Loaded(list)
            }
            Err(why) => PortsState::Failed(
                ForwardReason::clean(&why)
                    .or_else(|| ForwardReason::clean("unknown error"))
                    .expect("non-empty fallback"),
            ),
        };
        let row_count = self.rows().len();
        self.clamp_cursor_to(row_count);
    }

    pub fn key(&mut self, key: &KeyEvent) -> Keyed {
        if key.kind == KeyEventKind::Release {
            return Keyed::Nothing;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Esc => return Keyed::Close,
            KeyCode::Char('c') if ctrl => return Keyed::Close,
            KeyCode::Tab if self.remotes.len() > 1 => {
                self.remotes.next();
                let token = self.begin_fetch();
                self.cursor = 0;
                return Keyed::FetchPorts {
                    destination: self.destination().clone(),
                    token,
                };
            }
            KeyCode::BackTab if self.remotes.len() > 1 => {
                self.remotes.prev();
                let token = self.begin_fetch();
                self.cursor = 0;
                return Keyed::FetchPorts {
                    destination: self.destination().clone(),
                    token,
                };
            }
            KeyCode::Down => {
                self.step_down();
                return Keyed::Nothing;
            }
            KeyCode::Up => {
                self.step_up();
                return Keyed::Nothing;
            }
            KeyCode::Char('n') if ctrl => {
                self.step_down();
                return Keyed::Nothing;
            }
            KeyCode::Char('p') if ctrl => {
                self.step_up();
                return Keyed::Nothing;
            }
            KeyCode::Enter => return self.activate(ActiveAction::OpenBrowser, true),
            KeyCode::Char('f') if ctrl => return self.toggle_selected(),
            KeyCode::Char('y') if ctrl => {
                return self.activate(ActiveAction::YankUrl, false);
            }
            KeyCode::Char('d') if ctrl => return self.close_selected(),
            KeyCode::Char('r') if ctrl => {
                let token = self.begin_fetch();
                return Keyed::FetchPorts {
                    destination: self.destination().clone(),
                    token,
                };
            }
            _ => {
                if self.input.edit(key) {
                    self.cursor = 0;
                }
            }
        }
        Keyed::Nothing
    }

    fn step_down(&mut self) {
        let row_count = self.rows().len();
        if row_count == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = self.cursor.saturating_add(1).min(row_count - 1);
        assert!(self.cursor < row_count);
    }

    fn step_up(&mut self) {
        let row_count = self.rows().len();
        if row_count == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = self.cursor.saturating_sub(1).min(row_count - 1);
        assert!(self.cursor < row_count);
    }

    fn clamp_cursor_to(&mut self, row_count: usize) {
        if row_count == 0 {
            self.cursor = 0;
            return;
        }
        if self.cursor < row_count {
            return;
        }
        self.cursor = row_count - 1;
        assert!(self.cursor < row_count);
    }

    fn activate(&self, action: ActiveAction, close_modal: bool) -> Keyed {
        let rows = self.rows();
        let Some(row) = rows.get(self.cursor) else {
            return Keyed::Nothing;
        };
        match row {
            Row::Active { forward, .. } => {
                let url = forward.url();
                match action {
                    ActiveAction::OpenBrowser => Keyed::OpenUrl(url),
                    ActiveAction::YankUrl => Keyed::YankUrl(url),
                }
            }
            Row::Listening { port, .. } => {
                self.open_listening(port, action.after_open_action(), close_modal)
            }
            Row::Manual { spec, .. } => {
                self.open_manual(spec, action.after_open_action(), close_modal)
            }
        }
    }

    fn open_listening(
        &self,
        port: &ListeningPort,
        action: AfterOpenAction,
        close_modal: bool,
    ) -> Keyed {
        Keyed::OpenForward {
            spec: OpenSpec {
                destination: self.destination().clone(),
                remote_host: port.bind_address.remote_host(),
                remote_port: port.port,
                local_port: None,
                bind_address: BindAddress::localhost(),
                process_name: port.process_name.clone(),
                terminal: Some(port.terminal),
            },
            then: AfterOpen {
                action,
                scheme: UrlScheme::Http,
                path: None,
            },
            close_modal,
        }
    }

    fn open_manual(&self, spec: &ForwardSpec, action: AfterOpenAction, close_modal: bool) -> Keyed {
        Keyed::OpenForward {
            spec: OpenSpec {
                destination: self.destination().clone(),
                remote_host: spec.remote_host.clone(),
                remote_port: spec.remote_port,
                local_port: spec.local_port,
                bind_address: BindAddress::localhost(),
                process_name: None,
                terminal: None,
            },
            then: AfterOpen {
                action,
                scheme: spec.scheme,
                path: spec.path.clone(),
            },
            close_modal,
        }
    }

    fn toggle_selected(&self) -> Keyed {
        let rows = self.rows();
        let Some(row) = rows.get(self.cursor) else {
            return Keyed::Nothing;
        };
        match row {
            Row::Active { forward, .. } => Keyed::CloseForward {
                destination: self.destination().clone(),
                id: forward.id,
            },
            Row::Listening { port, .. } => {
                self.open_listening(port, AfterOpenAction::NotifyOnly, false)
            }
            Row::Manual { spec, .. } => self.open_manual(spec, AfterOpenAction::NotifyOnly, false),
        }
    }

    fn close_selected(&self) -> Keyed {
        let rows = self.rows();
        let Some(Row::Active { forward, .. }) = rows.get(self.cursor) else {
            return Keyed::Nothing;
        };
        Keyed::CloseForward {
            destination: self.destination().clone(),
            id: forward.id,
        }
    }

    fn rows(&self) -> Vec<Row> {
        assert!(self.active.len() <= FORWARDS_MAX);
        let destination = self.destination();
        let query = self.input.as_str().trim().to_ascii_lowercase();
        let mut rows = Vec::new();

        let detected = match &self.ports {
            PortsState::Loaded(list) => {
                assert!(list.len() <= LISTENING_PORTS_MAX);
                list.as_slice()
            }
            PortsState::Loading(_) | PortsState::Failed(_) => &[],
        };

        let active_here: Vec<&ForwardEntry> = self
            .active
            .iter()
            .filter(|forward| forward.destination == *destination)
            .collect();

        let mut active_rows = Vec::new();
        for forward in &active_here {
            let matched_port = detected.iter().find(|port| {
                port.port == forward.remote_port
                    && port.bind_address.remote_host() == forward.remote_host
            });
            let detail = match matched_port {
                Some(port) => port_detail(port),
                None => forward
                    .process_name
                    .as_ref()
                    .map_or_else(String::new, |label| label.as_str().to_owned()),
            };
            let remote_host = forward.remote_host.to_string();
            let remote_endpoint = forward.remote_host.format_endpoint(forward.remote_port);
            if matches_query(
                &query,
                &[
                    &forward.local_port.to_string(),
                    &forward.remote_port.to_string(),
                    &remote_host,
                    &remote_endpoint,
                    &detail,
                ],
            ) {
                active_rows.push(Row::Active {
                    forward: (*forward).clone(),
                    detail,
                });
            }
        }

        let mut listening: Vec<&ListeningPort> = detected
            .iter()
            .filter(|port| {
                let target_host = port.bind_address.remote_host();
                !active_here.iter().any(|forward| {
                    forward.remote_port == port.port && forward.remote_host == target_host
                })
            })
            .collect();
        listening.sort_by_key(|port| {
            let same_terminal = self.focused_terminal == Some(port.terminal);
            let same_worktree = self.focused_worktree.as_deref().is_some_and(|worktree| {
                port.worktree_name
                    .as_ref()
                    .is_some_and(|name| name.as_str() == worktree)
            });
            (!same_terminal, !same_worktree, port.port)
        });
        let mut listening_rows = Vec::new();
        for port in listening {
            let detail = port_detail(port);
            let process_name = port
                .process_name
                .as_ref()
                .map_or("", |label| label.as_str());
            let bind_address = port.bind_address.to_string();
            let remote_endpoint = port.bind_address.remote_host().format_endpoint(port.port);
            if matches_query(
                &query,
                &[
                    &port.port.to_string(),
                    &bind_address,
                    &remote_endpoint,
                    process_name,
                    &detail,
                ],
            ) {
                listening_rows.push(Row::Listening {
                    port: (*port).clone(),
                    detail,
                });
            }
        }

        if !query.is_empty()
            && let Ok(spec) = ForwardSpec::parse(self.input.as_str())
        {
            let already_visible = active_rows.iter().any(|row| {
                matches!(
                    row,
                    Row::Active { forward, .. }
                        if forward.remote_port == spec.remote_port
                            && forward.remote_host == spec.remote_host
                )
            }) || listening_rows.iter().any(|row| {
                matches!(
                    row,
                    Row::Listening { port, .. }
                        if port.port == spec.remote_port
                            && port.bind_address.remote_host() == spec.remote_host
                )
            });
            let has_url_override = spec.scheme != UrlScheme::Http || spec.path.is_some();
            if spec.local_port.is_some() || has_url_override || !already_visible {
                let endpoint = spec.remote_host.format_endpoint(spec.remote_port);
                let target = if has_url_override {
                    let path = spec.path.as_ref().map_or("", UrlPath::as_str);
                    format!("{}://{endpoint}{path}", spec.scheme)
                } else {
                    endpoint
                };
                let label = match spec.local_port {
                    Some(local) => format!("Forward localhost:{local} → {target}"),
                    None => format!("Forward {target}"),
                };
                rows.push(Row::Manual { spec, label });
            }
        }

        rows.extend(active_rows);
        rows.extend(listening_rows);
        rows
    }

    pub fn draw(
        &mut self,
        buffer: &mut Buffer,
        over: Rect,
        wall: SystemTime,
    ) -> (Cadence, Option<crate::cursor::CursorPlacement>) {
        if !fits(over) {
            return (Cadence::default(), None);
        }
        let width = over.width.saturating_sub(2 * MARGIN).min(WIDTH_MAX);
        let height = over.height.saturating_sub(2 * MARGIN).min(HEIGHT_MAX);
        assert!(width >= 4);
        assert!(height >= HEIGHT_MIN);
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
        let mut cadence = Cadence::default();

        let title = if self.remotes.len() > 1 {
            format!(
                " Forwards — {} ({}/{}) ",
                self.destination(),
                self.remotes.index() + 1,
                self.remotes.len()
            )
        } else {
            format!(" Forwards — {} ", self.destination())
        };
        buffer.set_stringn(
            box_rect.x + 2,
            box_rect.y,
            &title,
            inner_width_usize,
            Style::new()
                .bg(moonlight::LIFTED)
                .fg(moonlight::TEXT)
                .add_modifier(Modifier::BOLD),
        );

        let input_y = box_rect.y + 1;
        let field_width = inner_width_usize.saturating_sub(2);
        let viewport = self.input.viewport(field_width);
        let viewport_cursor_col = viewport.cursor_col;
        let prompt = if self.input.is_empty() {
            Line::from(vec![
                Span::styled("> ", moonlight::on(ACCENT, moonlight::LIFTED)),
                Span::styled(
                    "filter or type port (e.g. 3000, 8080:3000)",
                    moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled("> ", moonlight::on(ACCENT, moonlight::LIFTED)),
                Span::styled(
                    viewport.text,
                    moonlight::on(moonlight::TEXT, moonlight::LIFTED),
                ),
            ])
        };
        buffer.set_line(inner_x, input_y, &prompt, inner_width);

        let separator_y = box_rect.y + 2;
        for col in box_rect.x + 1..box_rect.x + box_rect.width - 1 {
            if let Some(cell) = buffer.cell_mut((col, separator_y)) {
                cell.set_symbol("─")
                    .set_style(Style::new().bg(moonlight::LIFTED).fg(menu::BOX_EDGE));
            }
        }

        let list_top = box_rect.y + 3;
        let footer_y = box_rect.y + box_rect.height - 2;
        let list_rows = usize::from(footer_y.saturating_sub(list_top));

        let rows = self.rows();
        self.clamp_cursor_to(rows.len());
        if rows.is_empty() {
            match &self.ports {
                PortsState::Loading(_) => {
                    cadence.spin();
                    let spin = SpinnerFrame::at(wall).glyph();
                    let empty_line = Line::from(Span::styled(
                        format!("{spin} scanning listening ports on {}…", self.destination()),
                        moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                    ));
                    buffer.set_line(inner_x, list_top, &empty_line, inner_width);
                }
                PortsState::Failed(why) => {
                    let message = format!(
                        "could not read ports: {why} (type a port number above to forward)"
                    );
                    let wrapped = menu::wrap(
                        &message,
                        inner_width_usize,
                        moonlight::on(ERROR, moonlight::LIFTED),
                    );
                    for (offset, line) in wrapped.into_iter().take(list_rows).enumerate() {
                        let row_y = list_top + u16::try_from(offset).expect("offset < HEIGHT_MAX");
                        buffer.set_line(inner_x, row_y, &line, inner_width);
                    }
                }
                PortsState::Loaded(_) => {
                    let empty_line = Line::from(Span::styled(
                        "no listening ports detected — type a port number above (e.g. 3000)",
                        moonlight::on(moonlight::MUTE, moonlight::LIFTED),
                    ));
                    buffer.set_line(inner_x, list_top, &empty_line, inner_width);
                }
            }
        } else if list_rows > 0 {
            let scan_error = match &self.ports {
                PortsState::Failed(why) if list_rows >= 2 => Some(why.as_str()),
                _ => None,
            };
            let visible_rows = if scan_error.is_some() {
                list_rows - 1
            } else {
                list_rows
            };
            let offset = if self.cursor < visible_rows {
                0
            } else {
                self.cursor + 1 - visible_rows
            };
            for (index, row) in rows.iter().enumerate().skip(offset).take(visible_rows) {
                assert!(index >= offset);
                let visible_offset = index - offset;
                assert!(visible_offset < visible_rows);
                let row_y =
                    list_top + u16::try_from(visible_offset).expect("visible_offset < HEIGHT_MAX");
                let selected = index == self.cursor;
                let (state, row_bg) = if selected {
                    (moonlight::SelectionState::Focused, menu::BOX_HIGHLIGHT)
                } else {
                    (moonlight::SelectionState::None, moonlight::LIFTED)
                };
                if selected {
                    let highlight = Rect::new(box_rect.x + 1, row_y, box_rect.width - 2, 1);
                    buffer.set_style(highlight, Style::new().bg(menu::BOX_HIGHLIGHT));
                }
                let line = render_row(row, state, row_bg, inner_width_usize);
                buffer.set_line(inner_x, row_y, &line, inner_width);
            }
            if let Some(why) = scan_error {
                let notice_y =
                    list_top + u16::try_from(list_rows - 1).expect("list_rows < HEIGHT_MAX");
                let notice = Line::from(Span::styled(
                    format!("! port scan failed: {why}"),
                    moonlight::on(ERROR, moonlight::LIFTED),
                ));
                buffer.set_line(inner_x, notice_y, &notice, inner_width);
            }
        }

        let active_selected = matches!(rows.get(self.cursor), Some(Row::Active { .. }));
        let mut hints = vec![
            (Hint::Enter, "open", HintDropOrder::Open),
            (Hint::Ctrl('f'), "toggle", HintDropOrder::Toggle),
            (Hint::Ctrl('y'), "yank", HintDropOrder::Yank),
        ];
        if active_selected {
            hints.push((Hint::Ctrl('d'), "stop", HintDropOrder::Stop));
        }
        hints.push((Hint::Ctrl('r'), "refresh", HintDropOrder::Refresh));
        if self.remotes.len() > 1 {
            hints.push((Hint::Tab, "machine", HintDropOrder::SwitchMachine));
        }
        hints.push((Hint::Esc, "dismiss", HintDropOrder::Dismiss));
        let footer_x = box_rect.x + 1;
        let footer_area_width = box_rect.width - 2;
        assert!(footer_area_width >= 2);
        let footer_area_width_usize = usize::from(footer_area_width);
        let hints = menu::fit_hints(footer_area_width_usize, hints);
        let footer = moonlight::line_on(
            menu::keys_line(footer_area_width_usize, &hints),
            moonlight::LIFTED,
        );
        let footer_width = u16::try_from(footer.width().min(footer_area_width_usize))
            .expect("footer width <= footer_area_width <= WIDTH_MAX");
        assert!(footer_x + footer_width < box_rect.right());
        buffer.set_line(footer_x, footer_y, &footer, footer_width);
        let input_area = Rect::new(inner_x, input_y, inner_width, 1);
        let input_col = 2u16.saturating_add(viewport_cursor_col);
        let cursor = crate::cursor::CursorPlacement::text_input(
            ratatui::layout::Position::new(inner_x.saturating_add(input_col), input_y),
            input_area,
        );
        (cadence, cursor)
    }
}

fn draw_border(buffer: &mut Buffer, rect: Rect) {
    assert!(rect.width >= 2);
    assert!(rect.height >= 2);
    let style = Style::new().bg(moonlight::LIFTED).fg(menu::BOX_EDGE);
    let right = rect.x + rect.width - 1;
    let bottom = rect.y + rect.height - 1;
    for col in rect.x + 1..right {
        if let Some(cell) = buffer.cell_mut((col, rect.y)) {
            cell.set_symbol("─").set_style(style);
        }
        if let Some(cell) = buffer.cell_mut((col, bottom)) {
            cell.set_symbol("─").set_style(style);
        }
    }
    for row in rect.y + 1..bottom {
        if let Some(cell) = buffer.cell_mut((rect.x, row)) {
            cell.set_symbol("│").set_style(style);
        }
        if let Some(cell) = buffer.cell_mut((right, row)) {
            cell.set_symbol("│").set_style(style);
        }
    }
    for ((col, row), ch) in [
        ((rect.x, rect.y), "╭"),
        ((right, rect.y), "╮"),
        ((rect.x, bottom), "╰"),
        ((right, bottom), "╯"),
    ] {
        if let Some(cell) = buffer.cell_mut((col, row)) {
            cell.set_symbol(ch).set_style(style);
        }
    }
}

fn render_row(
    row: &Row,
    state: moonlight::SelectionState,
    row_bg: ratatui::style::Color,
    inner_width: usize,
) -> Line<'static> {
    let base = moonlight::on(moonlight::TEXT, row_bg);
    let mute = moonlight::on(moonlight::MUTE, row_bg);
    let accent = moonlight::on(ACCENT, row_bg).add_modifier(Modifier::BOLD);
    let spans = match row {
        Row::Manual { label, .. } => vec![
            Span::styled("+ ", accent),
            Span::styled(label.clone(), base),
        ],
        Row::Active { forward, detail } => {
            let local = format!(
                "{}:{}",
                forward.bind_address.display_host(),
                forward.local_port
            );
            let remote = forward.remote_label();
            let glyph = format!(
                "{} ",
                crate::indicators::forward_health_glyph(&forward.health)
            );
            let (glyph_style, status_span) = match &forward.health {
                ForwardHealth::Healthy => (accent, None),
                ForwardHealth::Disconnected(reason) => {
                    let warn_style = moonlight::on(WAITING, row_bg);
                    let warn = warn_style.add_modifier(Modifier::BOLD);
                    let text = match reason {
                        Some(why) => format!("  disconnected: {why}"),
                        None => "  disconnected".to_owned(),
                    };
                    (warn, Some(Span::styled(text, warn_style)))
                }
                ForwardHealth::Error(reason) => {
                    let err_style = moonlight::on(ERROR, row_bg);
                    let err = err_style.add_modifier(Modifier::BOLD);
                    let text = match reason {
                        Some(why) => format!("  error: {why}"),
                        None => "  error".to_owned(),
                    };
                    (err, Some(Span::styled(text, err_style)))
                }
            };
            let mut spans = vec![
                Span::styled(glyph, glyph_style),
                Span::styled(local, base.add_modifier(Modifier::BOLD)),
                Span::styled(format!(" → {remote}"), mute),
            ];
            if let Some(status) = status_span {
                spans.push(status);
            }
            if !detail.is_empty() {
                spans.push(Span::styled(format!("  {detail}"), mute));
            }
            spans
        }
        Row::Listening { port, detail } => {
            let mut spans = vec![
                Span::styled("  ", base),
                Span::styled(format!(":{:<5}", port.port), base),
            ];
            if !detail.is_empty() {
                spans.push(Span::styled(format!("  {detail}"), mute));
            }
            spans
        }
    };
    let line = moonlight::selection_line(Line::from(spans), state, row_bg);
    truncate_line(line, inner_width)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum HintDropOrder {
    Dismiss,
    Open,
    Stop,
    Toggle,
    SwitchMachine,
    Yank,
    Refresh,
}

fn line_cells(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|span| sweep::cells(&span.content)).sum()
}

fn truncate_line(line: Line<'static>, max_width: usize) -> Line<'static> {
    let line_style = line.style;
    let total = line_cells(&line.spans);
    if total <= max_width {
        return line;
    }
    if max_width == 0 {
        return Line::default().style(line_style);
    }
    let mut budget = max_width - 1;
    let mut out = Vec::with_capacity(line.spans.len());
    let mut truncated = false;
    for span in line.spans {
        let width = sweep::cells(&span.content);
        if width <= budget {
            out.push(span);
            budget -= width;
        } else {
            let style = span.style;
            let mut text = String::new();
            for grapheme in span.styled_graphemes(Style::new()) {
                let grapheme_width = usize::from(grapheme.symbol.cell_width());
                if grapheme_width > budget {
                    break;
                }
                text.push_str(grapheme.symbol);
                budget -= grapheme_width;
            }
            text.push('…');
            out.push(Span::styled(text, style));
            truncated = true;
            break;
        }
    }
    assert!(truncated, "overflowing line must emit an ellipsis");
    assert!(
        line_cells(&out) <= max_width,
        "truncated line must fit max_width"
    );
    Line::from(out).style(line_style)
}

fn port_detail(port: &ListeningPort) -> String {
    let mut parts = Vec::new();
    if let Some(process_name) = port.process_name.as_ref() {
        parts.push(process_name.as_str().to_owned());
    }
    if let Some(location) = port.location_label() {
        parts.push(location);
    }
    parts.join(" · ")
}

fn matches_query(query: &str, fields: &[&str]) -> bool {
    if query.is_empty() {
        return true;
    }
    fields
        .iter()
        .any(|field| field.to_ascii_lowercase().contains(query))
}

pub fn fetch_ports(
    folder: &Path,
    on: Destination,
    token: FetchToken,
    events: &Events,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let folder = folder.to_owned();
    let asked = on.clone();
    slot.run_due(
        events,
        move |ports| Event::ListeningPorts {
            on: asked,
            token,
            ports,
        },
        move |due| {
            let machine = Machine::Remote(on);
            due.pay(
                Luned::at(&folder, &machine, reach::ANSWER)
                    .and_then(|mut luned| luned.listening_ports()),
            );
        },
    );
    Ok(())
}

pub fn open_forward(
    folder: &Path,
    spec: OpenSpec,
    then: AfterOpen,
    events: &Events,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let folder = folder.to_owned();
    slot.run_due(
        events,
        move |opened| Event::ForwardOpened { opened, then },
        move |due| {
            due.pay(
                Luned::at(&folder, &Machine::Local, reach::ANSWER)
                    .and_then(|mut luned| luned.open_forward(&spec)),
            );
        },
    );
    Ok(())
}

pub fn close_forward(
    folder: &Path,
    destination: &Destination,
    id: ForwardId,
    events: &Events,
) -> Result<(), jobs::Busy> {
    let slot = jobs::try_slot()?;
    let folder = folder.to_owned();
    let asked = destination.clone();
    slot.run_due(
        events,
        move |closed| Event::ForwardClosed {
            destination: asked,
            closed,
        },
        move |due| {
            let target = CloseTarget::Id(id);
            due.pay(
                Luned::at(&folder, &Machine::Local, reach::ANSWER)
                    .and_then(|mut luned| luned.close_forward(&target)),
            );
        },
    );
    Ok(())
}

#[must_use]
pub fn opened_notice(opened: &OpenedForward, then: &AfterOpen) -> (ForwardUrl, String) {
    let forward = &opened.entry;
    let url = forward
        .bind_address
        .format_url(forward.local_port, then.scheme, then.path.as_ref());
    let note = if opened.already_open {
        format!(
            "already forwarding {}:{} → {url}",
            forward.destination, forward.remote_port
        )
    } else {
        format!(
            "forwarding {}:{} → {url}",
            forward.destination, forward.remote_port
        )
    };
    (url, note)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use lune_domain::mux::OwnMade;
    use lune_protocol::forwards::{BindAddress, Port, RemoteHost, SafeLabel};
    use luned::api::OpenForwardResponse;
    use luned::ports::AgentPid;

    use super::*;

    fn destination(name: &str) -> Destination {
        name.parse().unwrap()
    }

    fn terminal_key(id: u32) -> TerminalKey {
        TerminalKey {
            id: NonZeroU32::new(id).unwrap(),
            made: OwnMade::from_nanos(1),
        }
    }

    fn key_char(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
    }

    #[test]
    fn modal_orders_active_then_focused_terminal_ports_and_handles_keys() {
        let (mut modal, initial_token) = ForwardsModal::open(
            vec![destination("vps"), destination("box")],
            Some(&destination("vps")),
            None,
            Some("feat".to_owned()),
            vec![ForwardEntry {
                id: ForwardId::new(7).unwrap(),
                destination: destination("vps"),
                bind_address: BindAddress::localhost(),
                local_port: Port::new(3000).unwrap(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                process_name: SafeLabel::clean("node"),
                terminal: None,
                health: ForwardHealth::Healthy,
            }],
        )
        .unwrap();
        modal.heard_ports(
            &destination("vps"),
            initial_token,
            Ok(vec![
                ListeningPort {
                    port: Port::new(5432).unwrap(),
                    bind_address: BindAddress::localhost(),
                    pid: AgentPid::new(10).unwrap(),
                    process_name: SafeLabel::clean("postgres"),
                    terminal: terminal_key(1),
                    project_name: SafeLabel::clean("db"),
                    worktree_name: SafeLabel::clean("main"),
                    terminal_name: None,
                },
                ListeningPort {
                    port: Port::new(5173).unwrap(),
                    bind_address: BindAddress::localhost(),
                    pid: AgentPid::new(11).unwrap(),
                    process_name: SafeLabel::clean("vite"),
                    terminal: terminal_key(2),
                    project_name: SafeLabel::clean("web"),
                    worktree_name: SafeLabel::clean("feat"),
                    terminal_name: None,
                },
            ]),
        );

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Keyed::OpenUrl(BindAddress::localhost().url(Port::new(3000).unwrap()))
        );
        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL)),
            Keyed::CloseForward {
                destination: destination("vps"),
                id: ForwardId::new(7).unwrap(),
            }
        );
        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Keyed::Nothing
        );
        let opened = modal.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            opened,
            Keyed::OpenForward {
                spec: OpenSpec {
                    remote_port,
                    ..
                },
                then: AfterOpen {
                    action: AfterOpenAction::OpenBrowser,
                    scheme: UrlScheme::Http,
                    path: None,
                },
                close_modal: true,
            } if remote_port.get() == 5173
        ));
    }

    #[test]
    fn switching_remote_and_refresh_ignore_stale_port_fetches() {
        let (mut modal, token1) = ForwardsModal::open(
            vec![destination("vps"), destination("box")],
            Some(&destination("vps")),
            None,
            None,
            Vec::new(),
        )
        .unwrap();
        let Keyed::FetchPorts {
            destination: refreshed_on,
            token: token2,
        } = modal.key(&KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL))
        else {
            panic!("expected FetchPorts on Ctrl+r");
        };
        assert_eq!(refreshed_on, destination("vps"));
        assert_ne!(token1, token2);

        modal.heard_ports(&destination("vps"), token1, Err("stale timeout".to_owned()));
        assert!(matches!(modal.ports, PortsState::Loading(t) if t == token2));

        modal.heard_ports(
            &destination("vps"),
            token2,
            Ok(vec![ListeningPort {
                port: Port::new(3000).unwrap(),
                bind_address: BindAddress::localhost(),
                pid: AgentPid::new(10).unwrap(),
                process_name: SafeLabel::clean("node"),
                terminal: terminal_key(1),
                project_name: None,
                worktree_name: None,
                terminal_name: None,
            }]),
        );
        assert_eq!(modal.rows().len(), 1);

        modal.heard_ports(&destination("vps"), token1, Ok(Vec::new()));
        assert_eq!(modal.rows().len(), 1);

        assert!(matches!(
            modal.update_remotes(vec![destination("box")]),
            RemotesUpdate::Switched {
                destination: switched,
                token: token3,
            } if switched == destination("box") && token3 != token2
        ));
        assert_eq!(modal.destination(), &destination("box"));
        assert!(matches!(modal.ports, PortsState::Loading(_)));
        assert_eq!(modal.rows().len(), 0);

        assert_eq!(
            modal.update_remotes(vec![destination("box")]),
            RemotesUpdate::Kept
        );
        assert_eq!(modal.update_remotes(Vec::new()), RemotesUpdate::Empty);
    }

    #[test]
    fn opened_forward_rejects_missing_or_invalid_forward_and_notice_preserves_scheme_and_path() {
        assert!(
            OpenedForward::parse_api(&OpenForwardResponse {
                forward: None,
                already_open: false,
            })
            .is_err()
        );
        assert!(
            OpenedForward::parse_api(&OpenForwardResponse {
                forward: Some(ActiveForward {
                    id: 0,
                    destination: "vps".to_owned(),
                    bind_address: "127.0.0.1".to_owned(),
                    local_port: 3000,
                    remote_host: "127.0.0.1".to_owned(),
                    remote_port: 3000,
                    process_name: None,
                    terminal: None,
                    health: None,
                    error: None,
                }),
                already_open: false,
            })
            .is_err()
        );

        let (mut modal, token) =
            ForwardsModal::open(vec![destination("vps")], None, None, None, Vec::new()).unwrap();
        modal.heard_ports(&destination("vps"), token, Ok(Vec::new()));
        for ch in "https://localhost:3000/app?tab=1".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        let Keyed::OpenForward { spec, then, .. } =
            modal.key(&KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL))
        else {
            panic!("expected OpenForward on Ctrl+f");
        };
        assert_eq!(then.action, AfterOpenAction::NotifyOnly);
        let opened = OpenedForward {
            entry: ForwardEntry {
                id: ForwardId::new(1).unwrap(),
                destination: spec.destination,
                bind_address: BindAddress::localhost(),
                local_port: Port::new(4000).unwrap(),
                remote_host: spec.remote_host,
                remote_port: spec.remote_port,
                process_name: None,
                terminal: None,
                health: ForwardHealth::Healthy,
            },
            already_open: false,
        };
        let (url, note) = opened_notice(&opened, &then);
        assert_eq!(url.as_str(), "https://localhost:4000/app?tab=1");
        assert!(note.contains("https://localhost:4000/app?tab=1"));
    }

    #[test]
    fn typing_manual_port_creates_manual_forward_row() {
        let (mut modal, token) =
            ForwardsModal::open(vec![destination("vps")], None, None, None, Vec::new()).unwrap();
        modal.heard_ports(&destination("vps"), token, Ok(Vec::new()));
        for ch in "8080:3000".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        let keyed = modal.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            keyed,
            Keyed::OpenForward {
                spec: OpenSpec {
                    local_port: Some(local),
                    remote_port,
                    ..
                },
                then: AfterOpen {
                    action: AfterOpenAction::OpenBrowser,
                    scheme: UrlScheme::Http,
                    path: None,
                },
                close_modal: true,
            } if local.get() == 8080 && remote_port.get() == 3000
        ));
    }

    #[test]
    fn listening_row_uses_detected_bind_address_and_manual_row_allows_other_host() {
        let (mut modal, token) =
            ForwardsModal::open(vec![destination("vps")], None, None, None, Vec::new()).unwrap();
        modal.heard_ports(
            &destination("vps"),
            token,
            Ok(vec![
                ListeningPort {
                    port: Port::new(5173).unwrap(),
                    bind_address: "::1".parse().unwrap(),
                    pid: AgentPid::new(10).unwrap(),
                    process_name: SafeLabel::clean("vite"),
                    terminal: terminal_key(1),
                    project_name: None,
                    worktree_name: None,
                    terminal_name: None,
                },
                ListeningPort {
                    port: Port::new(8080).unwrap(),
                    bind_address: "10.0.0.5".parse().unwrap(),
                    pid: AgentPid::new(11).unwrap(),
                    process_name: SafeLabel::clean("api"),
                    terminal: terminal_key(2),
                    project_name: None,
                    worktree_name: None,
                    terminal_name: None,
                },
            ]),
        );

        let ipv6 = modal.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            ipv6,
            Keyed::OpenForward {
                spec: OpenSpec {
                    remote_port,
                    ref remote_host,
                    ..
                },
                ..
            } if remote_port.get() == 5173 && *remote_host == RemoteHost::parse("::1").unwrap()
        ));

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            Keyed::Nothing
        );
        let iface = modal.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            iface,
            Keyed::OpenForward {
                spec: OpenSpec {
                    remote_port,
                    ref remote_host,
                    ..
                },
                ..
            } if remote_port.get() == 8080 && *remote_host == RemoteHost::parse("10.0.0.5").unwrap()
        ));

        for ch in "10.0.0.2:5173".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        let manual = modal.key(&KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(matches!(
            manual,
            Keyed::OpenForward {
                spec: OpenSpec {
                    remote_port,
                    ref remote_host,
                    local_port: None,
                    ..
                },
                ..
            } if remote_port.get() == 5173 && *remote_host == RemoteHost::parse("10.0.0.2").unwrap()
        ));
    }

    #[test]
    fn plain_letters_filter_instead_of_closing_or_triggering_actions() {
        let (mut modal, token) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            vec![ForwardEntry {
                id: ForwardId::new(7).unwrap(),
                destination: destination("vps"),
                bind_address: BindAddress::localhost(),
                local_port: Port::new(3000).unwrap(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                process_name: SafeLabel::clean("node"),
                terminal: None,
                health: ForwardHealth::Healthy,
            }],
        )
        .unwrap();
        modal.heard_ports(
            &destination("vps"),
            token,
            Ok(vec![ListeningPort {
                port: Port::new(6379).unwrap(),
                bind_address: BindAddress::localhost(),
                pid: AgentPid::new(10).unwrap(),
                process_name: SafeLabel::clean("redis"),
                terminal: terminal_key(1),
                project_name: None,
                worktree_name: None,
                terminal_name: None,
            }]),
        );

        for word in ["docker", "redis", "yarn", "qdrant", "jupyter", "kibana"] {
            for ch in word.chars() {
                assert_eq!(
                    modal.key(&key_char(ch)),
                    Keyed::Nothing,
                    "plain '{ch}' in {word:?} must filter"
                );
            }
            assert_eq!(modal.input.as_str(), word);
            assert_eq!(
                modal.key(&KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
                Keyed::Nothing
            );
            assert_eq!(modal.input.as_str(), "");
        }

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT)),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('k'), KeyModifiers::SUPER)),
            Keyed::Nothing
        );
        assert_eq!(modal.input.as_str(), "");

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Keyed::CloseForward {
                destination: destination("vps"),
                id: ForwardId::new(7).unwrap(),
            }
        );
        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL)),
            Keyed::YankUrl(BindAddress::localhost().url(Port::new(3000).unwrap()))
        );
        assert!(matches!(
            modal.key(&KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL)),
            Keyed::FetchPorts { destination: ref d, .. } if *d == destination("vps")
        ));
    }

    #[test]
    fn typing_endpoint_or_url_for_detected_or_active_port_remains_actionable() {
        let (mut modal, token) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            vec![ForwardEntry {
                id: ForwardId::new(1).unwrap(),
                destination: destination("vps"),
                bind_address: BindAddress::localhost(),
                local_port: Port::new(3000).unwrap(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                process_name: SafeLabel::clean("node"),
                terminal: None,
                health: ForwardHealth::Healthy,
            }],
        )
        .unwrap();
        modal.heard_ports(
            &destination("vps"),
            token,
            Ok(vec![
                ListeningPort {
                    port: Port::new(5173).unwrap(),
                    bind_address: "::1".parse().unwrap(),
                    pid: AgentPid::new(10).unwrap(),
                    process_name: SafeLabel::clean("vite"),
                    terminal: terminal_key(1),
                    project_name: None,
                    worktree_name: None,
                    terminal_name: None,
                },
                ListeningPort {
                    port: Port::new(8080).unwrap(),
                    bind_address: "10.0.0.5".parse().unwrap(),
                    pid: AgentPid::new(11).unwrap(),
                    process_name: SafeLabel::clean("api"),
                    terminal: terminal_key(2),
                    project_name: None,
                    worktree_name: None,
                    terminal_name: None,
                },
            ]),
        );

        let clear = KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);

        for ch in "[::1]:5173".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        assert!(matches!(
            modal.key(&enter),
            Keyed::OpenForward {
                spec: OpenSpec { remote_port, ref remote_host, .. },
                ..
            } if remote_port.get() == 5173 && *remote_host == RemoteHost::parse("::1").unwrap()
        ));

        assert_eq!(modal.key(&clear), Keyed::Nothing);
        for ch in "10.0.0.5:8080".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        assert!(matches!(
            modal.key(&enter),
            Keyed::OpenForward {
                spec: OpenSpec { remote_port, ref remote_host, .. },
                ..
            } if remote_port.get() == 8080 && *remote_host == RemoteHost::parse("10.0.0.5").unwrap()
        ));

        assert_eq!(modal.key(&clear), Keyed::Nothing);
        for ch in "127.0.0.1:3000".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        assert_eq!(
            modal.key(&enter),
            Keyed::OpenUrl(BindAddress::localhost().url(Port::new(3000).unwrap()))
        );

        assert_eq!(modal.key(&clear), Keyed::Nothing);
        for ch in "https://127.0.0.1:3000/admin".chars() {
            assert_eq!(modal.key(&key_char(ch)), Keyed::Nothing);
        }
        assert!(matches!(
            modal.key(&enter),
            Keyed::OpenForward {
                spec: OpenSpec { remote_port, .. },
                then: AfterOpen {
                    action: AfterOpenAction::OpenBrowser,
                    scheme: UrlScheme::Https,
                    path: Some(ref path),
                },
                ..
            } if remote_port.get() == 3000 && path.as_str() == "/admin"
        ));
    }

    #[test]
    fn forwards_modal_keeps_readable_contrast_in_every_theme() {
        let area = Rect::new(0, 0, 90, 24);
        let wall = SystemTime::UNIX_EPOCH;

        let (mut loading, token) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            Vec::new(),
        )
        .expect("modal opens");
        let mut buffer = Buffer::empty(area);
        loading.draw(&mut buffer, area, wall);
        moonlight::assert_buffer_contrast(&buffer, "forwards modal loading");

        loading.heard_ports(&destination("vps"), token, Err("ssh timeout".to_owned()));
        let mut failed_buf = Buffer::empty(area);
        loading.draw(&mut failed_buf, area, wall);
        moonlight::assert_buffer_contrast(&failed_buf, "forwards modal failed");

        let retry = loading.begin_fetch();
        loading.heard_ports(&destination("vps"), retry, Ok(Vec::new()));
        let mut empty_buf = Buffer::empty(area);
        loading.draw(&mut empty_buf, area, wall);
        assert!(
            buffer_lines(&empty_buf, area)
                .iter()
                .any(|line| line.contains("no listening ports detected"))
        );
        moonlight::assert_buffer_contrast(&empty_buf, "forwards modal empty");

        let (mut populated, pop_token) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            vec![
                ForwardEntry {
                    id: ForwardId::new(1).expect("id"),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(3000).expect("port"),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(3000).expect("port"),
                    process_name: SafeLabel::clean("node"),
                    terminal: None,
                    health: ForwardHealth::Healthy,
                },
                ForwardEntry {
                    id: ForwardId::new(2).expect("id"),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(4000).expect("port"),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(4000).expect("port"),
                    process_name: SafeLabel::clean("api"),
                    terminal: None,
                    health: ForwardHealth::Disconnected(ForwardReason::clean("ssh lost")),
                },
                ForwardEntry {
                    id: ForwardId::new(3).expect("id"),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(4001).expect("port"),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(4001).expect("port"),
                    process_name: SafeLabel::clean("web"),
                    terminal: None,
                    health: ForwardHealth::Error(ForwardReason::clean("connection refused")),
                },
            ],
        )
        .expect("modal opens");
        populated.heard_ports(
            &destination("vps"),
            pop_token,
            Ok(vec![ListeningPort {
                port: Port::new(5173).expect("port"),
                bind_address: "127.0.0.1".parse().expect("ip"),
                pid: AgentPid::new(10).expect("pid"),
                process_name: SafeLabel::clean("vite"),
                terminal: terminal_key(1),
                project_name: None,
                worktree_name: None,
                terminal_name: None,
            }]),
        );
        let mut pop_buf = Buffer::empty(area);
        populated.draw(&mut pop_buf, area, wall);
        moonlight::assert_buffer_contrast(&pop_buf, "forwards modal populated");
    }

    fn buffer_lines(buffer: &Buffer, area: Rect) -> Vec<String> {
        (area.y..area.y + area.height)
            .map(|row| {
                (area.x..area.x + area.width)
                    .map(|col| buffer[(col, row)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn modal_wraps_long_port_scan_error_at_min_width_and_uses_distinct_footer_labels() {
        let (mut modal, token) =
            ForwardsModal::open(vec![destination("vps")], None, None, None, Vec::new()).unwrap();
        let long_reason = "remote daemon unreachable after ssh control socket timed out while enumerating listening tcp sockets on ipv4 and ipv6 interfaces on vps host";
        assert!(long_reason.len() >= 140);
        modal.heard_ports(&destination("vps"), token, Err(long_reason.to_owned()));

        let area = Rect::new(0, 0, WIDTH_MIN, HEIGHT_MAX);
        let mut buffer = Buffer::empty(area);
        modal.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
        let lines = buffer_lines(&buffer, area);
        let joined = lines.join("\n");

        for word in [
            "remote",
            "daemon",
            "unreachable",
            "enumerating",
            "interfaces",
            "host",
            "forward)",
        ] {
            assert!(
                joined.contains(word),
                "expected wrapped error to preserve word {word:?} at WIDTH_MIN:\n{joined}"
            );
        }
        let error_rows = lines
            .iter()
            .filter(|line| {
                line.contains("could not read")
                    || line.contains("unreachable")
                    || line.contains("enumerating")
                    || line.contains("interfaces")
            })
            .count();
        assert!(
            error_rows >= 3,
            "expected error message to wrap across multiple rows:\n{joined}"
        );

        let wide = Rect::new(0, 0, WIDTH_MAX + 4, HEIGHT_MAX);
        let mut wide_buffer = Buffer::empty(wide);
        modal.draw(&mut wide_buffer, wide, SystemTime::UNIX_EPOCH);
        let wide_lines = buffer_lines(&wide_buffer, wide);
        let footer = wide_lines
            .iter()
            .find(|line| line.contains("dismiss"))
            .expect("footer line should render");
        assert!(
            !footer.contains("stop"),
            "empty modal must omit 'stop' label: {footer}"
        );
        assert!(
            footer.contains("dismiss"),
            "footer missing 'dismiss': {footer}"
        );
        assert!(
            !footer.contains("close"),
            "footer must not contain ambiguous 'close' label: {footer}"
        );

        let (mut active_modal, _) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            vec![ForwardEntry {
                id: ForwardId::new(1).unwrap(),
                destination: destination("vps"),
                bind_address: BindAddress::localhost(),
                local_port: Port::new(3000).unwrap(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                process_name: None,
                terminal: None,
                health: ForwardHealth::Healthy,
            }],
        )
        .unwrap();
        let mut active_buffer = Buffer::empty(wide);
        active_modal.draw(&mut active_buffer, wide, SystemTime::UNIX_EPOCH);
        let active_lines = buffer_lines(&active_buffer, wide);
        let active_footer = active_lines
            .iter()
            .find(|line| line.contains("dismiss"))
            .expect("active footer line should render");
        assert!(
            active_footer.contains("stop"),
            "active footer missing 'stop': {active_footer}"
        );
        assert!(
            active_footer.contains("dismiss"),
            "active footer missing 'dismiss': {active_footer}"
        );
        assert!(
            !active_footer.contains("close"),
            "active footer must not contain ambiguous 'close' label: {active_footer}"
        );
    }

    #[test]
    fn modal_shows_compact_port_scan_error_with_active_forwards_and_renders_degraded_rows() {
        let (mut modal, token) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            vec![
                ForwardEntry {
                    id: ForwardId::new(1).unwrap(),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(3000).unwrap(),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(3000).unwrap(),
                    process_name: SafeLabel::clean("node"),
                    terminal: None,
                    health: ForwardHealth::Disconnected(ForwardReason::clean("ssh lost")),
                },
                ForwardEntry {
                    id: ForwardId::new(2).unwrap(),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(5173).unwrap(),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(5173).unwrap(),
                    process_name: SafeLabel::clean("vite"),
                    terminal: None,
                    health: ForwardHealth::Error(ForwardReason::clean("connection refused")),
                },
            ],
        )
        .unwrap();
        modal.heard_ports(
            &destination("vps"),
            token,
            Err("permission denied reading /proc/net/tcp".to_owned()),
        );

        let area = Rect::new(0, 0, WIDTH_MAX + 4, 14);
        let mut buffer = Buffer::empty(area);
        modal.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
        let joined = buffer_lines(&buffer, area).join("\n");

        assert!(
            joined.contains("⚠ ") && joined.contains("disconnected: ssh lost"),
            "expected disconnected forward row:\n{joined}"
        );
        assert!(
            joined.contains("✕ ") && joined.contains("error: connection refused"),
            "expected errored forward row:\n{joined}"
        );
        assert!(
            joined.contains("! port scan failed: permission denied"),
            "expected compact port scan error notice alongside active forwards:\n{joined}"
        );
    }

    #[test]
    fn modal_supports_mid_line_editing_horizontal_scroll_and_keeps_ctrl_d_and_row_selection() {
        let (mut modal, _token) = ForwardsModal::open(
            vec![destination("vps")],
            Some(&destination("vps")),
            None,
            None,
            vec![
                ForwardEntry {
                    id: ForwardId::new(1).unwrap(),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(3000).unwrap(),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(3000).unwrap(),
                    process_name: SafeLabel::clean("alpha-service"),
                    terminal: None,
                    health: ForwardHealth::Healthy,
                },
                ForwardEntry {
                    id: ForwardId::new(2).unwrap(),
                    destination: destination("vps"),
                    bind_address: BindAddress::localhost(),
                    local_port: Port::new(3001).unwrap(),
                    remote_host: RemoteHost::localhost(),
                    remote_port: Port::new(3001).unwrap(),
                    process_name: SafeLabel::clean("beta-service"),
                    terminal: None,
                    health: ForwardHealth::Healthy,
                },
            ],
        )
        .unwrap();

        let type_str = |modal: &mut ForwardsModal, text: &str| {
            for ch in text.chars() {
                assert_eq!(
                    modal.key(&KeyEvent::from(KeyCode::Char(ch))),
                    Keyed::Nothing
                );
            }
        };

        type_str(&mut modal, "service");
        assert_eq!(modal.key(&KeyEvent::from(KeyCode::Down)), Keyed::Nothing);
        assert_eq!(modal.cursor, 1);

        assert_eq!(modal.key(&KeyEvent::from(KeyCode::Left)), Keyed::Nothing);
        assert_eq!(modal.key(&KeyEvent::from(KeyCode::Home)), Keyed::Nothing);
        assert_eq!(modal.key(&KeyEvent::from(KeyCode::End)), Keyed::Nothing);
        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            Keyed::Nothing
        );
        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
            Keyed::Nothing
        );
        assert_eq!(modal.cursor, 1);

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)),
            Keyed::CloseForward {
                destination: destination("vps"),
                id: ForwardId::new(2).unwrap(),
            }
        );

        assert_eq!(modal.key(&KeyEvent::from(KeyCode::Home)), Keyed::Nothing);
        type_str(&mut modal, "beta ");
        assert_eq!(modal.input.as_str(), "beta service");
        assert_eq!(modal.cursor, 0);

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            Keyed::Nothing
        );
        assert_eq!(modal.input.as_str(), "beta ");

        assert_eq!(
            modal.key(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL)),
            Keyed::Nothing
        );
        assert_eq!(modal.input.as_str(), "");

        let long_input = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        type_str(&mut modal, long_input);
        let area = Rect::new(0, 0, WIDTH_MIN, HEIGHT_MAX);
        let mut buffer = Buffer::empty(area);
        let (_, cursor_end) = modal.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
        let lines_end = buffer_lines(&buffer, area);
        let input_row_end = &lines_end[2];
        assert!(
            input_row_end.contains("XYZ"),
            "expected tail of long input to be visible: {input_row_end:?}"
        );
        assert!(
            !input_row_end.contains("0123"),
            "expected head of long input to scroll off left: {input_row_end:?}"
        );
        let cursor_end = cursor_end.expect("expected text input cursor at end");
        assert_eq!(cursor_end.role, crate::cursor::CursorRole::TextInput);
        assert!(cursor_end.position.x < area.right() - 2);

        assert_eq!(modal.key(&KeyEvent::from(KeyCode::Home)), Keyed::Nothing);
        let mut buffer_home = Buffer::empty(area);
        let (_, cursor_home) = modal.draw(&mut buffer_home, area, SystemTime::UNIX_EPOCH);
        let lines_home = buffer_lines(&buffer_home, area);
        let input_row_home = &lines_home[2];
        assert!(
            input_row_home.contains("> 0123456789"),
            "expected start of long input to be visible after Home: {input_row_home:?}"
        );
        let cursor_home = cursor_home.expect("expected text input cursor at home");
        assert_eq!(cursor_home.role, crate::cursor::CursorRole::TextInput);
        assert_eq!(cursor_home.position.x, area.x + 1 + 2 + 2);
    }

    #[test]
    fn forwards_footer_guards_stop_aligns_with_prompt_and_fits_across_widths() {
        let (mut listening_modal, token) =
            ForwardsModal::open(vec![destination("vps")], None, None, None, Vec::new()).unwrap();
        listening_modal.heard_ports(
            &destination("vps"),
            token,
            Ok(vec![ListeningPort {
                port: Port::new(3000).unwrap(),
                bind_address: BindAddress::localhost(),
                pid: AgentPid::new(42).unwrap(),
                process_name: SafeLabel::clean("node"),
                terminal: terminal_key(1),
                project_name: None,
                worktree_name: None,
                terminal_name: None,
            }]),
        );

        for width in [80u16, 120, 200] {
            let area = Rect::new(0, 0, width, HEIGHT_MAX);
            let mut buffer = Buffer::empty(area);
            listening_modal.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
            let lines = buffer_lines(&buffer, area);
            let prompt_line = lines
                .iter()
                .find(|line| line.contains("> "))
                .expect("prompt line should render");
            let footer_line = lines
                .iter()
                .find(|line| line.contains("<ENTER>"))
                .expect("footer line should render");
            assert_eq!(
                prompt_line.find('>'),
                footer_line.find("<ENTER>"),
                "footer must align with prompt at {width} cols:\n{prompt_line}\n{footer_line}"
            );
            assert!(
                !footer_line.contains(">/<"),
                "listening footer collapsed to bare keycaps at {width} cols: {footer_line}"
            );
            assert!(
                !footer_line.contains("<Ctrl d>") && !footer_line.contains("stop"),
                "listening row must omit stop hint at {width} cols: {footer_line}"
            );
            assert!(
                footer_line.contains("<ESC>") && footer_line.contains("dismiss"),
                "listening footer clipped ESC at {width} cols: {footer_line}"
            );
        }

        let area_80 = Rect::new(0, 0, 80, HEIGHT_MAX);
        let mut buf_80 = Buffer::empty(area_80);
        listening_modal.draw(&mut buf_80, area_80, SystemTime::UNIX_EPOCH);
        let lines_80 = buffer_lines(&buf_80, area_80);
        let footer_80 = lines_80
            .iter()
            .find(|line| line.contains("<ENTER>"))
            .expect("80-col footer should render");
        assert!(
            footer_80.contains(
                "<ENTER> open <Ctrl f> toggle <Ctrl y> yank <Ctrl r> refresh <ESC> dismiss"
            ),
            "unexpected 80-col listening footer: {footer_80}"
        );

        let (mut active_multi, _) = ForwardsModal::open(
            vec![destination("vps"), destination("mac")],
            Some(&destination("vps")),
            None,
            None,
            vec![ForwardEntry {
                id: ForwardId::new(1).unwrap(),
                destination: destination("vps"),
                bind_address: BindAddress::localhost(),
                local_port: Port::new(3000).unwrap(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                process_name: SafeLabel::clean("node"),
                terminal: None,
                health: ForwardHealth::Healthy,
            }],
        )
        .unwrap();

        for width in [80u16, 120, 200] {
            let area = Rect::new(0, 0, width, HEIGHT_MAX);
            let mut buffer = Buffer::empty(area);
            active_multi.draw(&mut buffer, area, SystemTime::UNIX_EPOCH);
            let lines = buffer_lines(&buffer, area);
            let footer_line = lines
                .iter()
                .find(|line| line.contains("<ENTER>"))
                .expect("active footer should render");
            assert!(
                !footer_line.contains(">/<"),
                "active footer collapsed to bare keycaps at {width} cols: {footer_line}"
            );
            assert!(
                footer_line.contains("<Ctrl d> stop"),
                "active row must show stop hint at {width} cols: {footer_line}"
            );
            assert!(
                footer_line.contains("<ESC> dismiss"),
                "active footer clipped ESC at {width} cols: {footer_line}"
            );
            if width >= 120 {
                assert!(
                    footer_line.contains(
                        "<ENTER> open <Ctrl f> toggle <Ctrl y> yank <Ctrl d> stop <Ctrl r> refresh <TAB> machine <ESC> dismiss"
                    ),
                    "expected all 7 labeled hints at {width} cols: {footer_line}"
                );
            }
        }
    }

    #[test]
    fn forwards_render_row_truncates_overflowing_details_and_status_with_ellipsis() {
        let long_detail =
            "node /srv/demo-app/packages/web/server.mjs --port 3000 --host 0.0.0.0 --watch";
        let listening_row = Row::Listening {
            port: ListeningPort {
                port: Port::new(3000).unwrap(),
                bind_address: BindAddress::localhost(),
                pid: AgentPid::new(42).unwrap(),
                process_name: None,
                terminal: terminal_key(1),
                project_name: None,
                worktree_name: None,
                terminal_name: None,
            },
            detail: long_detail.to_owned(),
        };
        let rendered_listening = render_row(
            &listening_row,
            moonlight::SelectionState::None,
            moonlight::LIFTED,
            74,
        );
        assert!(rendered_listening.width() <= 74);
        let listening_text: String = rendered_listening
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(
            listening_text.ends_with('…'),
            "expected overflowing listening row to end with ellipsis: {listening_text:?}"
        );

        let active_row = Row::Active {
            forward: ForwardEntry {
                id: ForwardId::new(2).unwrap(),
                destination: destination("vps"),
                bind_address: BindAddress::localhost(),
                local_port: Port::new(3000).unwrap(),
                remote_host: RemoteHost::localhost(),
                remote_port: Port::new(3000).unwrap(),
                process_name: None,
                terminal: None,
                health: ForwardHealth::Error(ForwardReason::clean(
                    "connection refused while tunneling upstream socket",
                )),
            },
            detail: long_detail.to_owned(),
        };
        for max_width in [36usize, 74] {
            let rendered_active = render_row(
                &active_row,
                moonlight::SelectionState::Focused,
                menu::BOX_HIGHLIGHT,
                max_width,
            );
            assert!(rendered_active.width() <= max_width);
            let active_text: String = rendered_active
                .spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect();
            assert!(
                active_text.ends_with('…'),
                "expected overflowing active row at width {max_width} to end with ellipsis: {active_text:?}"
            );
        }
    }

    #[test]
    fn truncate_line_preserves_style_and_fits_wide_and_emoji_graphemes_in_buffer() {
        let row_style = Style::new().bg(moonlight::LIFTED);
        let family = "👩\u{200d}👩\u{200d}👧";
        let sample = Line::from(vec![
            Span::styled("⚠️ ", Style::new().fg(WAITING)),
            Span::styled(
                format!("{family} 日本語 service"),
                Style::new().fg(moonlight::TEXT),
            ),
        ])
        .style(row_style);

        let zero = truncate_line(sample.clone(), 0);
        assert_eq!(zero.spans.len(), 0);
        assert_eq!(zero.style, row_style);

        let one = truncate_line(sample.clone(), 1);
        assert_eq!(one.style, row_style);
        assert_eq!(line_cells(&one.spans), 1);
        assert_eq!(one.to_string(), "…");

        let exact_width = line_cells(&sample.spans);
        let exact = truncate_line(sample.clone(), exact_width);
        assert_eq!(exact.style, row_style);
        assert!(!exact.to_string().ends_with('…'));

        for width in 2..exact_width {
            let cut = truncate_line(sample.clone(), width);
            assert_eq!(cut.style, row_style);
            assert!(line_cells(&cut.spans) <= width);
            let area = Rect::new(0, 0, u16::try_from(width).unwrap(), 1);
            let mut buffer = Buffer::empty(area);
            buffer.set_line(0, 0, &cut, area.width);
            let rendered = buffer_lines(&buffer, area).pop().unwrap();
            assert!(
                rendered.trim_end().ends_with('…'),
                "ellipsis clipped at width {width}: {rendered:?}"
            );
        }
    }
}
