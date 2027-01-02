use lune_mux::api;
use lune_waits::Patience;

use crate::host::{Server, Viewer, new_terminal, run, script, shell, size};

const TYPED_BYTES_MAX: usize = 1024 * 1024;

fn char_key(ch: char) -> api::typed::Event {
    api::typed::Event::Key(api::Key {
        press: api::Press::Down.into(),
        modifiers: Some(api::Modifiers::default()),
        key: Some(api::key::Key::Character(ch.into())),
        text: ch.to_string(),
    })
}

fn ctrl_key(ch: char) -> api::typed::Event {
    api::typed::Event::Key(api::Key {
        press: api::Press::Down.into(),
        modifiers: Some(api::Modifiers {
            ctrl: true,
            ..api::Modifiers::default()
        }),
        key: Some(api::key::Key::Character(ch.into())),
        text: String::new(),
    })
}

fn enter_key() -> api::typed::Event {
    api::typed::Event::Key(api::Key {
        press: api::Press::Down.into(),
        modifiers: Some(api::Modifiers::default()),
        key: Some(api::key::Key::Named(api::Named::Enter.into())),
        text: String::new(),
    })
}

fn paste_event(text: &str) -> api::typed::Event {
    api::typed::Event::Paste(api::Paste {
        text: text.to_owned(),
    })
}

async fn send_sequenced(
    viewer: &Viewer,
    terminal: api::TerminalKey,
    seq: u64,
    event: api::typed::Event,
) {
    viewer
        .send(api::from_viewer::Event::Typed(api::Typed {
            terminal: Some(terminal),
            event: Some(event),
            seq: Some(seq),
        }))
        .await;
}

async fn wait_for_ack(viewer: &mut Viewer, terminal_id: u32, target_seq: u64) -> u64 {
    let patience = Patience::begun();
    loop {
        let what = format!("input ack >= {target_seq} for terminal {terminal_id}");
        let event = viewer
            .next(patience, &what)
            .await
            .unwrap()
            .expect("stream stays open while waiting for input ack");
        if let api::to_viewer::Event::InputAck(ack) = event
            && ack.terminal.is_some_and(|key| key.id == terminal_id)
            && ack.ack_seq >= target_seq
        {
            return ack.ack_seq;
        }
    }
}

#[test]
fn blackhole_mid_input_replays_keys_and_paste_in_order_without_loss() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let terminal = new_terminal(&mut mux, shell(), b"ack-replay", size(80, 24)).await;

        let greeting = api::Greeting {
            client_session_id: Some("sess-blackhole-1".to_owned()),
            ..api::Greeting::default()
        };
        let mut viewer1 = Viewer::hello(&mut mux, greeting.clone()).await.unwrap();
        viewer1.show(&[terminal]).await;

        let first = viewer1
            .next(Patience::begun(), "initial input ack arrives before frame")
            .await
            .unwrap()
            .expect("stream emits initial input ack");
        match first {
            api::to_viewer::Event::InputAck(ack) => {
                assert_eq!(ack.terminal, Some(terminal));
                assert_eq!(ack.ack_seq, 0);
            }
            other => panic!("expected initial InputAck before Frame, got {other:?}"),
        }

        let _prompted = viewer1.until_prompted(terminal.id).await;

        let prefix = "echo ";
        let mut seq = 0u64;
        for ch in prefix.chars() {
            seq += 1;
            send_sequenced(&viewer1, terminal, seq, char_key(ch)).await;
        }
        let acked = wait_for_ack(&mut viewer1, terminal.id, seq).await;
        assert_eq!(acked, seq);

        let mut unacked: Vec<(u64, api::typed::Event)> = Vec::new();
        seq += 1;
        unacked.push((seq, paste_event("alpha")));
        seq += 1;
        unacked.push((seq, char_key('-')));
        seq += 1;
        unacked.push((seq, paste_event("beta")));
        seq += 1;
        unacked.push((seq, char_key('-')));
        seq += 1;
        unacked.push((seq, paste_event("gamma")));
        seq += 1;
        unacked.push((seq, enter_key()));
        let final_seq = seq;

        send_sequenced(&viewer1, terminal, unacked[0].0, unacked[0].1.clone()).await;
        drop(viewer1);

        let mut viewer2 = Viewer::hello(&mut mux, greeting).await.unwrap();
        viewer2.show(&[terminal]).await;

        let resumed_ack = match viewer2
            .next(Patience::begun(), "resumed initial input ack")
            .await
            .unwrap()
            .expect("resumed stream emits initial input ack")
        {
            api::to_viewer::Event::InputAck(ack) => {
                assert_eq!(ack.terminal, Some(terminal));
                ack.ack_seq
            }
            other => panic!("expected initial InputAck on reconnect, got {other:?}"),
        };
        assert!(resumed_ack >= 5);

        for (item_seq, event) in &unacked {
            if *item_seq > resumed_ack {
                send_sequenced(&viewer2, terminal, *item_seq, event.clone()).await;
            }
        }

        let acked = wait_for_ack(&mut viewer2, terminal.id, final_seq).await;
        assert_eq!(acked, final_seq);

        viewer2.until_row(terminal.id, "alpha-beta-gamma").await;
    });
}

#[test]
fn drop_after_pty_write_before_ack_deduplicates_replayed_input() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let terminal = new_terminal(&mut mux, shell(), b"ack-dedup", size(80, 24)).await;

        let mut observer = Viewer::new(&mut mux).await;
        observer.show(&[terminal]).await;
        let _ = observer.until_prompted(terminal.id).await;

        let greeting = api::Greeting {
            client_session_id: Some("sess-dedup-1".to_owned()),
            ..api::Greeting::default()
        };
        let viewer1 = Viewer::hello(&mut mux, greeting.clone()).await.unwrap();
        viewer1.show(&[terminal]).await;

        let first_cmd = paste_event("echo once-only-marker");
        send_sequenced(&viewer1, terminal, 1, first_cmd.clone()).await;
        send_sequenced(&viewer1, terminal, 2, enter_key()).await;

        observer.until_row(terminal.id, "once-only-marker").await;
        drop(viewer1);

        let mut viewer2 = Viewer::hello(&mut mux, greeting).await.unwrap();
        viewer2.show(&[terminal]).await;

        let initial_ack = match viewer2
            .next(Patience::begun(), "reconnect reports watermark")
            .await
            .unwrap()
            .expect("reconnect emits initial input ack")
        {
            api::to_viewer::Event::InputAck(ack) => {
                assert_eq!(ack.terminal, Some(terminal));
                ack.ack_seq
            }
            other => panic!("expected InputAck on reconnect, got {other:?}"),
        };
        assert_eq!(initial_ack, 2);

        send_sequenced(&viewer2, terminal, 1, first_cmd).await;
        send_sequenced(&viewer2, terminal, 2, enter_key()).await;
        send_sequenced(&viewer2, terminal, 3, paste_event("echo after-dedup")).await;
        send_sequenced(&viewer2, terminal, 4, enter_key()).await;

        let acked = wait_for_ack(&mut viewer2, terminal.id, 4).await;
        assert_eq!(acked, 4);
        viewer2.until_row(terminal.id, "after-dedup").await;

        let marker_count = viewer2
            .rows_of(terminal.id)
            .iter()
            .filter(|row| row.as_str() == "once-only-marker")
            .count();
        assert_eq!(
            marker_count,
            1,
            "replayed seqs 1..=2 must be deduplicated, rows: {:?}",
            viewer2.rows_of(terminal.id)
        );
    });
}

#[test]
fn legacy_viewer_without_session_id_never_receives_input_ack() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let terminal = new_terminal(&mut mux, shell(), b"legacy-viewer", size(80, 24)).await;

        let mut viewer = Viewer::new(&mut mux).await;
        viewer.show(&[terminal]).await;

        let patience = Patience::begun();
        let first = viewer
            .next(patience, "legacy viewer receives frame first")
            .await
            .unwrap()
            .expect("legacy viewer receives frame");
        assert!(
            matches!(first, api::to_viewer::Event::Frame(_)),
            "legacy viewer without client_session_id must not receive InputAck, got {first:?}"
        );

        let prompted = viewer.until_prompted(terminal.id).await;
        let typed = viewer.type_at(terminal, &prompted, "echo legacy-ok").await;
        let said = viewer.until_said(terminal.id, &typed).await;
        assert_eq!(said, ["legacy-ok"]);
    });
}

#[test]
fn sequenced_input_without_client_session_id_is_refused() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let terminal = new_terminal(&mut mux, shell(), b"no-session-seq", size(80, 24)).await;

        let mut viewer = Viewer::new(&mut mux).await;
        viewer.show(&[terminal]).await;
        let _ = viewer.until_prompted(terminal.id).await;

        send_sequenced(&viewer, terminal, 1, char_key('a')).await;

        let patience = Patience::begun();
        loop {
            let event = viewer
                .next(patience, "refusal for sequenced input without session id")
                .await
                .unwrap()
                .expect("stream stays open after refusal");
            if let api::to_viewer::Event::Refused(refused) = event {
                assert!(
                    refused.reason.contains("client_session_id"),
                    "expected client_session_id refusal, got: {}",
                    refused.reason
                );
                break;
            }
        }
    });
}

#[test]
fn ctrl_c_interrupts_behind_child_and_resumes_input_ack() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let program = "stty -icanon -echo; \
            trap 'echo interrupted; stty icanon; IFS= read -r line; echo \"got:$line\"; exit 0' INT; \
            echo ready; \
            while :; do sleep 1 & wait; done";
        let terminal = new_terminal(
            &mut mux,
            script(program, api::Ends::Holds),
            b"ctrl-c-behind",
            size(80, 24),
        )
        .await;

        let greeting = api::Greeting {
            client_session_id: Some("sess-ctrl-c-behind".to_owned()),
            ..api::Greeting::default()
        };
        let mut viewer = Viewer::hello(&mut mux, greeting).await.unwrap();
        viewer.show(&[terminal]).await;
        viewer.until_row(terminal.id, "ready").await;

        let chunk = "a".repeat(256 * 1024);
        let mut seq = 0u64;
        for _ in 0..10 {
            seq += 1;
            send_sequenced(&viewer, terminal, seq, paste_event(&chunk)).await;
        }
        seq += 1;
        let ctrl_c_seq = seq;
        send_sequenced(&viewer, terminal, ctrl_c_seq, ctrl_key('c')).await;

        let acked = wait_for_ack(&mut viewer, terminal.id, ctrl_c_seq).await;
        assert_eq!(acked, ctrl_c_seq);
        viewer.until_row(terminal.id, "interrupted").await;

        seq += 1;
        send_sequenced(&viewer, terminal, seq, paste_event("resumed")).await;
        seq += 1;
        send_sequenced(&viewer, terminal, seq, enter_key()).await;
        let acked = wait_for_ack(&mut viewer, terminal.id, seq).await;
        assert_eq!(acked, seq);
        viewer.until_row(terminal.id, "got:resumed").await;
    });
}

#[test]
fn ctrl_c_under_noflsh_raises_signal_without_acking_dropped_input() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let program = "stty -icanon -echo noflsh; \
            trap 'echo interrupted-noflsh; cat >/dev/null' INT; \
            echo ready; \
            while :; do sleep 1 & wait; done";
        let terminal = new_terminal(
            &mut mux,
            script(program, api::Ends::Holds),
            b"ctrl-c-noflsh",
            size(80, 24),
        )
        .await;

        let greeting = api::Greeting {
            client_session_id: Some("sess-ctrl-c-noflsh".to_owned()),
            ..api::Greeting::default()
        };
        let mut viewer1 = Viewer::hello(&mut mux, greeting.clone()).await.unwrap();
        viewer1.show(&[terminal]).await;
        viewer1.until_row(terminal.id, "ready").await;

        let chunk = "a".repeat(256 * 1024);
        let mut seq = 0u64;
        for _ in 0..10 {
            seq += 1;
            send_sequenced(&viewer1, terminal, seq, paste_event(&chunk)).await;
        }
        seq += 1;
        let ctrl_c_seq = seq;
        send_sequenced(&viewer1, terminal, ctrl_c_seq, ctrl_key('c')).await;

        let patience = Patience::begun();
        let status = loop {
            match viewer1
                .next(patience, "stream aborts without acking ctrl-c under noflsh")
                .await
            {
                Ok(Some(api::to_viewer::Event::InputAck(ack)))
                    if ack.terminal == Some(terminal) =>
                {
                    assert!(
                        ack.ack_seq < ctrl_c_seq,
                        "noflsh ctrl-c must not ack dropped input, got {}",
                        ack.ack_seq
                    );
                }
                Ok(Some(_)) => {}
                Ok(None) => panic!("stream ended cleanly instead of Status::aborted"),
                Err(status) => break status,
            }
        };
        assert_eq!(status.code(), tonic::Code::Aborted);

        let mut viewer2 = Viewer::hello(&mut mux, greeting).await.unwrap();
        viewer2.show(&[terminal]).await;
        let resumed_ack = match viewer2
            .next(Patience::begun(), "reconnect watermark after noflsh ctrl-c")
            .await
            .unwrap()
            .expect("reconnect emits initial input ack")
        {
            api::to_viewer::Event::InputAck(ack) => {
                assert_eq!(ack.terminal, Some(terminal));
                ack.ack_seq
            }
            other => panic!("expected InputAck on reconnect, got {other:?}"),
        };
        assert!(
            resumed_ack < ctrl_c_seq,
            "reconnect watermark must stay below ctrl-c seq {ctrl_c_seq}, got {resumed_ack}"
        );
        viewer2.until_row(terminal.id, "interrupted-noflsh").await;
    });
}

#[test]
fn unread_drain_after_refused_behind_aborts_stream_and_replays_on_reconnect() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let gate_dir = tempfile::tempdir().unwrap();
        let gate = gate_dir.path().join("go");
        let gate_path = gate.to_str().unwrap();
        let program = format!(
            "stty -icanon -echo; \
            echo ready; \
            while [ ! -f '{gate_path}' ]; do sleep 0.05; done; \
            while IFS= read -r line; do \
                if [ \"$line\" = 'REPLAY_MARKER' ]; then \
                    echo replayed-ok; \
                    break; \
                fi; \
            done; \
            while :; do sleep 1; done"
        );
        let terminal = new_terminal(
            &mut mux,
            script(&program, api::Ends::Holds),
            b"drain-abort",
            size(80, 24),
        )
        .await;
        let sentinel = new_terminal(&mut mux, shell(), b"drain-sentinel", size(80, 24)).await;

        let greeting = api::Greeting {
            client_session_id: Some("sess-drain-abort".to_owned()),
            ..api::Greeting::default()
        };
        let mut viewer1 = Viewer::hello(&mut mux, greeting.clone()).await.unwrap();
        viewer1.show(&[terminal, sentinel]).await;
        viewer1.until_row(terminal.id, "ready").await;

        let line = format!("{}\n", "a".repeat(1023));
        let chunk = line.repeat(128);
        assert_eq!(chunk.len(), 128 * 1024);
        let mut unacked: Vec<(u64, api::typed::Event)> = Vec::new();
        let mut seq = 1u64;
        let first_chunk = paste_event(&chunk);
        send_sequenced(&viewer1, terminal, seq, first_chunk.clone()).await;
        unacked.push((seq, first_chunk));
        let _ = wait_for_ack(&mut viewer1, terminal.id, 1).await;

        for _ in 0..8 {
            seq += 1;
            let event = paste_event(&chunk);
            send_sequenced(&viewer1, terminal, seq, event.clone()).await;
            unacked.push((seq, event));
        }
        seq += 1;
        let marker_seq = seq;
        let marker = paste_event("REPLAY_MARKER\n");
        send_sequenced(&viewer1, terminal, marker_seq, marker.clone()).await;
        unacked.push((marker_seq, marker));

        send_sequenced(&viewer1, sentinel, 1, char_key('x')).await;
        let _ = wait_for_ack(&mut viewer1, sentinel.id, 1).await;
        let _ = mux
            .look(api::LookRequest {
                terminal: Some(terminal),
            })
            .await
            .unwrap();

        std::fs::write(&gate, b"go").unwrap();

        let patience = Patience::begun();
        let status = loop {
            match viewer1
                .next(patience, "stream ends with Aborted after unread drains")
                .await
            {
                Ok(Some(_)) => {}
                Ok(None) => panic!("stream ended cleanly instead of Status::aborted"),
                Err(status) => break status,
            }
        };
        assert_eq!(status.code(), tonic::Code::Aborted);

        let mut viewer2 = Viewer::hello(&mut mux, greeting).await.unwrap();
        viewer2.show(&[terminal]).await;

        let resumed_ack = match viewer2
            .next(Patience::begun(), "reconnect initial input ack")
            .await
            .unwrap()
            .expect("reconnect emits initial input ack")
        {
            api::to_viewer::Event::InputAck(ack) => {
                assert_eq!(ack.terminal, Some(terminal));
                ack.ack_seq
            }
            other => panic!("expected InputAck on reconnect, got {other:?}"),
        };
        assert!(
            resumed_ack < marker_seq,
            "marker seq {marker_seq} must not be acked before replay, got {resumed_ack}"
        );

        for (item_seq, event) in &unacked {
            if *item_seq > resumed_ack {
                send_sequenced(&viewer2, terminal, *item_seq, event.clone()).await;
            }
        }
        let acked = wait_for_ack(&mut viewer2, terminal.id, marker_seq).await;
        assert_eq!(acked, marker_seq);
        viewer2.until_row(terminal.id, "replayed-ok").await;
    });
}

#[test]
fn oversized_bracketed_paste_refuses_and_acks_without_replay_loop() {
    run(async {
        let server = Server::start().await;
        let mut mux = server.client().await;
        let program = "printf '\\033[?2004h'; echo ready; while :; do sleep 1; done";
        let terminal = new_terminal(
            &mut mux,
            script(program, api::Ends::Holds),
            b"oversized-paste",
            size(80, 24),
        )
        .await;

        let greeting = api::Greeting {
            client_session_id: Some("sess-oversized-paste".to_owned()),
            ..api::Greeting::default()
        };
        let mut viewer1 = Viewer::hello(&mut mux, greeting.clone()).await.unwrap();
        viewer1.show(&[terminal]).await;
        viewer1.until_row(terminal.id, "ready").await;

        let oversized = "x".repeat(TYPED_BYTES_MAX - 4);
        send_sequenced(&viewer1, terminal, 1, paste_event(&oversized)).await;

        let patience = Patience::begun();
        let mut saw_refused = false;
        let mut saw_ack = false;
        while !saw_refused || !saw_ack {
            let event = viewer1
                .next(patience, "Refused and InputAck for oversized paste")
                .await
                .unwrap()
                .expect("stream stays open after oversized paste");
            match event {
                api::to_viewer::Event::Refused(refused) => {
                    assert!(
                        refused.reason.contains("at most"),
                        "expected Refused::Larger reason, got: {}",
                        refused.reason
                    );
                    saw_refused = true;
                }
                api::to_viewer::Event::InputAck(ack)
                    if ack.terminal == Some(terminal) && ack.ack_seq >= 1 =>
                {
                    assert_eq!(ack.ack_seq, 1);
                    saw_ack = true;
                }
                _ => {}
            }
        }
        drop(viewer1);

        let mut viewer2 = Viewer::hello(&mut mux, greeting).await.unwrap();
        viewer2.show(&[terminal]).await;
        let resumed_ack = match viewer2
            .next(
                Patience::begun(),
                "reconnect watermark after oversized paste",
            )
            .await
            .unwrap()
            .expect("reconnect emits initial input ack")
        {
            api::to_viewer::Event::InputAck(ack) => {
                assert_eq!(ack.terminal, Some(terminal));
                ack.ack_seq
            }
            other => panic!("expected InputAck on reconnect, got {other:?}"),
        };
        assert_eq!(resumed_ack, 1);
    });
}
