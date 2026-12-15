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

pub use crate::copy::{CopyKey, FormattedCopy, copy_text, unanswered_message};
pub use crate::core::{Asking, Backoff, Conversation, Core, Observer, TACKLE, tailnet_name};
pub use crate::gather::{MACHINES_MAX, Watched, admitted, gathered, watchable};
pub use crate::marks::{
    Badge, Mark, Stamp, Tally, VISITS_MAX, Visit, Visits, badge_of, mark_is_news,
};
pub use crate::model::{
    Agent, At, Flow, FlowAlert, FlowControl, FlowState, Found, Held, Holds, Machine, Model, Placed,
    Project, ProjectTag, Reached, Seen, Status, Telling, TerminalKey, Unopened, View, Why,
    Worktree, WorktreeFlow,
};
pub use crate::moonlight::{
    Moonlight, MoonlightContrast, MoonlightHue, MoonlightScheme, flow_hue, moonlight,
};
pub use crate::outgoing::Outgoing;
pub use crate::terminal::{
    Cursor, CursorShape, Framed, Grid, HoldEnd, HoldResize, HoldStart, KeyName, Rgb, Row, Run,
    SAID_HELD, SIDE_MAX, SIZE_SAID_HELD, SizeHold, TerminalSize, TerminalView, terminal_side_max,
};
pub use crate::unanswered::{Explained, Refusals, Unanswered};
pub use crate::verbs::{
    Answer, Asks, Came, Filed, Goes, Issue, IssueNumber, IssueRepository, Issues, Kept, Landed,
    Listed, Marked, Mergeability, Order, Outcome, Plan, Pruned, Pull, PullNumber, Pushed, Rebase,
    Rebased, Screen, Step, TalkBrief, Unasked, Waiting,
};
pub use crate::waits::NonZeroDuration;
