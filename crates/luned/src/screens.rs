use lune_domain::mux::TerminalKey;

use crate::mux::own::api::Dumped;
pub use crate::mux::own::server::Dump;
use crate::mux::own::server::Terminals;

pub fn terminal(key: TerminalKey) -> Result<Dump, String> {
    Ok(Terminals.dumped(key, Dumped::Screen)?)
}
