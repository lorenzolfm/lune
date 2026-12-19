use std::path::Path;

use lune_protocol::folder::Claimant;
pub use lune_protocol::folder::{ANOTHER_RUNS, Claim, Refusal};

pub const SOCKET: &str = Claimant::LuneMux.socket();

pub const LOCK: &str = Claimant::LuneMux.lock();

pub fn claim(path: &Path) -> Result<Claim, Refusal> {
    let uid = rustix::process::getuid().as_raw();
    lune_protocol::folder::claim(path, uid, Claimant::LuneMux)
}
