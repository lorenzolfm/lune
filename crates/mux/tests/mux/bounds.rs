use std::thread;

use lune_mux::api;
use lune_waits::{QUIET, Span};
use rustix::process::{Pid, Signal};

use crate::host::{Server, Viewer, new_terminal, run, script, size, watched_until};

#[test]
fn answers_a_program_never_reads_are_held_to_a_bound() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let asks = "stty raw -echo; \
            yes \"$(printf '\\033[c')\" | tr -d '\\n' | head -c 30000000; read x";
        new_terminal(
            &mut mux,
            script(asks, api::Ends::Holds),
            b"asks",
            size(80, 24),
        )
        .await;
        let before = server.resident_kib();
        let quiet = const { Span::of(QUIET.saturating_mul(4)) };
        lune_waits::through_async(quiet, "the server grows by 64 MiB or more, in KiB", || {
            Some(server.resident_kib().saturating_sub(before)).filter(|grown| *grown >= 64 * 1024)
        })
        .await;
    });
}

#[test]
fn a_folder_named_in_no_utf_8_breaks_no_terminal() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let mut watch = mux.watch(api::WatchRequest {}).await.unwrap().into_inner();
        let says = "printf '\\033]7;file://host/\\376\\007'; echo after; read x";
        let key = new_terminal(
            &mut mux,
            script(says, api::Ends::Holds),
            b"odd",
            size(20, 4),
        )
        .await;
        let mut viewer = Viewer::new(&mut mux).await;
        viewer.show(&[key]).await;
        viewer.until_row(key.id, "after").await;
        let ended = |listing: &api::Listing| {
            let program = listing
                .terminals
                .first()
                .and_then(|terminal| terminal.program.as_ref());
            matches!(program, Some(api::terminal::Program::Ended(_)))
        };
        assert!(!ended(
            &mux.list(api::ListRequest {}).await.unwrap().into_inner()
        ));
        viewer.press_enter(key).await;
        watched_until(&mut watch, "the program ended", ended).await;
    });
}

#[test]
fn a_server_holds_more_files_than_it_started_with_and_its_programs_get_that_back() {
    run(async {
        let server = Server::start_with_files(64).await;
        let mut mux = server.client().await;
        let says = script("ulimit -Sn; read x", api::Ends::Holds);
        let key = new_terminal(&mut mux, says, b"many", size(20, 4)).await;
        let mut viewer = Viewer::new(&mut mux).await;
        viewer.show(&[key]).await;
        viewer.until_row(key.id, "64").await;
        for _ in 0..20 {
            new_terminal(
                &mut mux,
                script("read x", api::Ends::Holds),
                b"more",
                size(20, 4),
            )
            .await;
        }
    });
}

#[test]
fn a_flood_of_answers_leaves_a_terminal_drawing_and_taking_ctrl_c() {
    ctrl_c_ends_a_program_asked_by("4000000");
}

#[test]
fn ctrl_c_behind_a_line_of_answers_the_kernel_no_longer_takes_ends_the_program() {
    ctrl_c_ends_a_program_asked_by("4000");
}

fn ctrl_c_ends_a_program_asked_by(asked_bytes: &str) {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let mut watch = mux.watch(api::WatchRequest {}).await.unwrap().into_inner();
        let asks = format!(
            "stty -icanon -echo; \
            yes \"$(printf '\\033[6n')\" | tr -d '\\n' | head -c {asked_bytes}; \
            echo; echo drawn; exec sleep 1000"
        );
        let opens = script(&asks, api::Ends::Holds);
        let key = new_terminal(&mut mux, opens, b"asks", size(80, 24)).await;
        let mut viewer = Viewer::new(&mut mux).await;
        viewer.show(&[key]).await;
        viewer.until_row(key.id, "drawn").await;
        viewer.press_ctrl(key, 'c').await;
        let interrupted = api::terminal::Program::Ended(api::Exit {
            how: Some(api::exit::How::Signal(2)),
            statuses: None,
        });
        watched_until(&mut watch, "the program ended on SIGINT", |listing| {
            let program = listing
                .terminals
                .first()
                .and_then(|terminal| terminal.program.as_ref());
            program == Some(&interrupted)
        })
        .await;
    });
}

#[test]
fn ctrl_c_behind_a_flood_of_answers_flushes_them() {
    ctrl_c_behind_a_flood_of_answers_leaves("-noflsh", "input left: none");
}

#[test]
fn ctrl_c_behind_a_flood_of_answers_keeps_them_under_noflsh() {
    ctrl_c_behind_a_flood_of_answers_leaves("noflsh", "input left: some");
}

fn ctrl_c_behind_a_flood_of_answers_leaves(flushes: &str, left: &str) {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let asks = format!(
            "stty -icanon -echo min 0 time 10 {flushes}; \
            trap 'n=$(( $(cat | wc -c) )); \
                if [ \"$n\" -eq 0 ]; then echo \"input left: none\"; \
                else echo \"input left: some\"; fi' INT; \
            yes \"$(printf '\\033[6n')\" | tr -d '\\n' | head -c 4000000; \
            echo; echo drawn; while :; do sleep 1 & wait; done"
        );
        let opens = script(&asks, api::Ends::Holds);
        let key = new_terminal(&mut mux, opens, b"asks", size(80, 24)).await;
        let mut viewer = Viewer::new(&mut mux).await;
        viewer.show(&[key]).await;
        viewer.until_row(key.id, "drawn").await;
        viewer.press_ctrl(key, 'c').await;
        viewer.until_row(key.id, left).await;
    });
}

fn running_pid(listing: &api::Listing) -> Option<Pid> {
    let program = listing.terminals.first()?.program.as_ref()?;
    let api::terminal::Program::Runs(running) = program else {
        return None;
    };
    Pid::from_raw(running.pid.cast_signed())
}

struct KilledIfLeftOnFailure(Pid);

impl Drop for KilledIfLeftOnFailure {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = rustix::process::kill_process_group(self.0, Signal::KILL);
        }
    }
}

#[test]
fn a_program_ends_with_its_terminal_under_a_server_started_with_hangups_ignored() {
    run(async {
        let server = Server::start_with_hangups_ignored().await;
        let mut mux = server.client().await;
        let mut watch = mux.watch(api::WatchRequest {}).await.unwrap().into_inner();
        let loops = script("while :; do sleep 1; done", api::Ends::Holds);
        new_terminal(&mut mux, loops, b"loops", size(20, 4)).await;
        let listing = watched_until(&mut watch, "the program runs", |listing| {
            running_pid(listing).is_some()
        })
        .await;
        let program = KilledIfLeftOnFailure(running_pid(&listing).unwrap());
        drop(watch);
        drop(mux);
        drop(server);
        lune_waits::eventually_async("the program ended with its terminal", async || {
            rustix::process::test_kill_process(program.0)
                .is_err()
                .then_some(())
        })
        .await;
    });
}
