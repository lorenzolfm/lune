use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use lune_waits::{Began, Lasted};
use tokio::runtime;
use tokio::sync::oneshot;

use super::tests::place_stand_in;
use super::{MetaUpdate, Mux};
use crate::asked::{Colours, Ends, Greeting, ShownKeys, Size, TerminalKey};
use crate::id::ClientId;
use crate::program_status::{
    AppName, ChildId, ChildProgramStatus, Message, ProgramPhase, ProgramStatus,
    Snapshot as ProgramStatuses, Title,
};
use crate::terminal::{StandIn, StandInWake, ViewerGoing, viewer_channel};

const VIEWER_COUNT: usize = 64;
const CHURN_THREADS: usize = 2;
const TYPED_SAMPLES: usize = 200;
const LISTING_SAMPLES: usize = 40;
const ISOLATED_OPS: usize = 100;

struct BenchEnv {
    mux: Arc<Mux>,
    _wake: StandInWake,
    keys: Vec<TerminalKey>,
    _stand_ins: Vec<StandIn>,
    clients: Vec<ClientId>,
    _viewers: Vec<(ViewerGoing, oneshot::Receiver<()>)>,
}

fn setup_env(terminal_count: usize, viewer_count: usize) -> BenchEnv {
    let mux = Mux::new();
    let wake = StandInWake::new();
    let mut keys = Vec::with_capacity(terminal_count);
    let mut stand_ins = Vec::with_capacity(terminal_count);
    for _ in 0..terminal_count {
        let (key, stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
        keys.push(key);
        stand_ins.push(stand_in);
    }

    let mut clients = Vec::with_capacity(viewer_count);
    let mut viewers = Vec::with_capacity(viewer_count);
    for idx in 0..viewer_count {
        let (out, going) = viewer_channel();
        let (gone, let_go) = oneshot::channel();
        let client = mux
            .view(
                Greeting {
                    colours: Colours::default(),
                    runs_in: None,
                    scroll_frames: true,
                    client_session_id: None,
                },
                out,
                gone,
            )
            .expect("viewer joins");
        let mut shown = BTreeSet::new();
        for offset in 0..4 {
            shown.insert(keys[(idx * 4 + offset) % terminal_count]);
        }
        let shown_keys = ShownKeys::try_from_set(shown).expect("shown fits");
        assert!(
            mux.show(client, &shown_keys)
                .expect("show succeeds")
                .is_empty()
        );
        clients.push(client);
        viewers.push((going, let_go));
    }

    BenchEnv {
        mux,
        _wake: wake,
        keys,
        _stand_ins: stand_ins,
        clients,
        _viewers: viewers,
    }
}

fn sample_statuses(step: usize) -> ProgramStatuses {
    let make_status = |label: &[u8]| ProgramStatus {
        phase: ProgramPhase::Done {
            message: Message::from_raw_bytes(label),
        },
        app: Some(AppName::parse("agent").expect("valid app")),
        title: Title::from_raw_bytes(b"work"),
        at: None,
    };
    let label = format!("step-{step}");
    let child_id = ChildId::parse("c0").expect("valid child id");
    ProgramStatuses::new(
        Some(make_status(label.as_bytes())),
        vec![ChildProgramStatus {
            id: child_id,
            status: make_status(label.as_bytes()),
        }],
    )
    .expect("valid statuses")
}

fn percentiles(samples: &mut [Lasted]) -> (Lasted, Lasted, Lasted) {
    samples.sort_unstable();
    let len = samples.len();
    let p50 = samples[len / 2];
    let p95 = samples[(len * 95) / 100];
    let p99 = samples[(len * 99) / 100];
    (p50, p95, p99)
}

fn run_scale(terminal_count: usize) {
    let env = setup_env(terminal_count, VIEWER_COUNT);
    let active_client = env.clients[0];
    let active_key = env.keys[0];

    let stop = Arc::new(AtomicBool::new(false));
    let churn_ops = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(CHURN_THREADS);
    for worker in 0..CHURN_THREADS {
        let mux = Arc::clone(&env.mux);
        let keys = env.keys.clone();
        let stop = Arc::clone(&stop);
        let churn_ops = Arc::clone(&churn_ops);
        handles.push(thread::spawn(move || {
            let mut iter = worker;
            while !stop.load(Ordering::Relaxed) {
                let key = keys[iter % keys.len()];
                match iter % 3 {
                    0 => mux.titled(key.id, MetaUpdate::Title(format!("title-{iter}"))),
                    1 => mux.program_statuses(key.id, sample_statuses(iter)),
                    _ => {
                        let cols = u16::try_from(80 + (iter % 40)).expect("cols fit");
                        let rows = u16::try_from(24 + (iter % 20)).expect("rows fit");
                        let size = Size::new(cols, rows).expect("valid size");
                        let _ = mux.size_terminal(key, size);
                    }
                }
                churn_ops.fetch_add(1, Ordering::Relaxed);
                iter = iter.wrapping_add(CHURN_THREADS);
                thread::yield_now();
            }
        }));
    }

    let rt = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread runtime builds");

    let (mut typed_samples, typed_total, mut listing_samples, listing_total) = rt.block_on(async {
        let mut typed_samples = Vec::with_capacity(TYPED_SAMPLES);
        let typed_began = Began::now();
        for _ in 0..TYPED_SAMPLES {
            let began = Began::now();
            let sender = env
                .mux
                .typed(active_client, active_key, None)
                .expect("typed succeeds");
            std::hint::black_box(sender);
            typed_samples.push(began.lasted());
        }
        let typed_total = typed_began.lasted();

        let mut listing_samples = Vec::with_capacity(LISTING_SAMPLES);
        let listing_began = Began::now();
        for _ in 0..LISTING_SAMPLES {
            let began = Began::now();
            let listing = env.mux.listing();
            assert_eq!(listing.terminals.len(), terminal_count);
            std::hint::black_box(listing);
            listing_samples.push(began.lasted());
        }
        let listing_total = listing_began.lasted();

        (typed_samples, typed_total, listing_samples, listing_total)
    });

    stop.store(true, Ordering::Relaxed);
    for handle in handles {
        handle.join().expect("churn thread joins");
    }
    let total_churn = churn_ops.load(Ordering::Relaxed);

    let (tp50, tp95, tp99) = percentiles(&mut typed_samples);
    let (lp50, lp95, lp99) = percentiles(&mut listing_samples);

    let mut titled_samples = Vec::with_capacity(ISOLATED_OPS);
    let titled_began = Began::now();
    for step in 0..ISOLATED_OPS {
        let key = env.keys[step % terminal_count];
        let began = Began::now();
        env.mux
            .titled(key.id, MetaUpdate::Title(format!("iso-{step}")));
        titled_samples.push(began.lasted());
    }
    let titled_total = titled_began.lasted();
    let (mp50, mp95, mp99) = percentiles(&mut titled_samples);

    let mut status_samples = Vec::with_capacity(ISOLATED_OPS);
    let status_began = Began::now();
    for step in 0..ISOLATED_OPS {
        let key = env.keys[step % terminal_count];
        let statuses = sample_statuses(step);
        let began = Began::now();
        env.mux.program_statuses(key.id, statuses);
        status_samples.push(began.lasted());
    }
    let status_total = status_began.lasted();
    let (sp50, sp95, sp99) = percentiles(&mut status_samples);

    let mut size_samples = Vec::with_capacity(ISOLATED_OPS);
    let size_began = Began::now();
    for step in 0..ISOLATED_OPS {
        let key = env.keys[step % terminal_count];
        let cols = u16::try_from(80 + (step % 40)).expect("cols fit");
        let rows = u16::try_from(24 + (step % 20)).expect("rows fit");
        let size = Size::new(cols, rows).expect("valid size");
        let began = Began::now();
        env.mux.size_terminal(key, size).expect("resize succeeds");
        size_samples.push(began.lasted());
    }
    let size_total = size_began.lasted();
    let (rp50, rp95, rp99) = percentiles(&mut size_samples);

    eprintln!(
        "=== mux bench: terminals={terminal_count} viewers={VIEWER_COUNT} churn_ops={total_churn} ==="
    );
    eprintln!(
        "  typed ({TYPED_SAMPLES} ops, total={typed_total:?}): p50={tp50:?} p95={tp95:?} p99={tp99:?}"
    );
    eprintln!(
        "  listing ({LISTING_SAMPLES} ops, total={listing_total:?}): p50={lp50:?} p95={lp95:?} p99={lp99:?}"
    );
    eprintln!(
        "  titled ({ISOLATED_OPS} ops, total={titled_total:?}): p50={mp50:?} p95={mp95:?} p99={mp99:?}"
    );
    eprintln!(
        "  program_statuses ({ISOLATED_OPS} ops, total={status_total:?}): p50={sp50:?} p95={sp95:?} p99={sp99:?}"
    );
    eprintln!(
        "  size_terminal ({ISOLATED_OPS} ops, total={size_total:?}): p50={rp50:?} p95={rp95:?} p99={rp99:?}"
    );
}

#[test]
#[ignore = "load benchmark harness for lune-mux at 256 and 1024 terminals with 64 viewers"]
fn mux_load_benchmark() {
    run_scale(256);
    run_scale(1024);
}
