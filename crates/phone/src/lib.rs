uniffi::setup_scaffolding!();

mod api;
mod copy;
mod core;
mod gather;
mod marks;
mod model;
mod moonlight;
mod outgoing;
mod terminal;
mod unanswered;
mod verbs;
pub mod waits;

pub use crate::copy::{CopyKey, FormattedCopy, copy_text};
pub use crate::core::{
    Asking, Backoff, Chat, Conversation, Core, MoveFlowTarget, Observer, TACKLE, pair,
    pair_over_socket, tailnet_name,
};
pub use crate::gather::{MACHINES_MAX, Watched, admitted, gathered, matched_host, watchable};
pub use crate::marks::{
    Badge, Mark, Stamp, Tally, VISITS_MAX, Visit, Visits, badge_of, mark_is_news,
};
pub use crate::model::{
    Agent, At, Flow, FlowControl, FlowEntry, FlowState, FlowTerminal, Found, Harness, Held, Holds,
    LandAfter, LandAfterTarget, LandHold, LaunchOptions, LaunchWarning, Machine, Model, Need,
    PermissionMode, Placed, Project, ProjectTag, PushEnvironment, Reached, Seen, Status,
    Subscription, Telling, TerminalKey, Unopened, UsageWindow, View, Why, Worktree, WorktreeFlow,
    effort_levels, land_after_typed, permission_notice, terminal_key_from_parts,
};
pub use crate::moonlight::{
    Moonlight, MoonlightContrast, MoonlightHue, MoonlightScheme, flow_hue, moonlight,
};
pub use crate::outgoing::Outgoing;
pub use crate::terminal::{
    ChangedRow, Cursor, CursorShape, Framed, Grid, GridDelta, GridScroll, HoldEnd, HoldResize,
    HoldStart, KeyName, Rgb, Row, Run, SAID_HELD, SIDE_MAX, SIZE_SAID_HELD, SizeHold, TerminalSize,
    TerminalView, terminal_side_max,
};
pub use crate::unanswered::{Explained, Refusals, Unanswered};
pub use crate::verbs::{
    Answer, Asks, Issue, IssueNumber, Issues, Landed, Listed, Marked, Mergeability,
    OvernightAdmission, OvernightOrder, OvernightOrderState, OvernightQueue, OvernightQueueLimits,
    Pull, PullNumber, Screen, Step, TalkBrief, Waiting, issue_number_from_raw,
    pull_number_from_raw,
};
pub use crate::waits::NonZeroDuration;
