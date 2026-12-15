use super::*;
use serde_json::{Value, json};

mod recovery;
mod restart;
mod terminal_replies;

#[tokio::test]
async fn waking_is_announced_before_waiting_for_a_holder() {
    use crate::events::{Filter, Sink};
    use std::sync::atomic::AtomicBool;

    let (core, root) = test_core();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() },
                now_ms(),
            )
            .unwrap();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        t.state = "asleep".into();
        t.arm_recovery_command(vec!["sh".into()]);
        core.subscribe(
            &mut st,
            Filter::default(),
            Sink::Plain { tx, behind: Arc::new(AtomicBool::new(false)), pid: None },
        );
        id
    };
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let holder = std::thread::spawn({
        let core = core.clone();
        move || {
            let _held = core.holder_start.lock().unwrap();
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        }
    });
    ready_rx.recv().unwrap();
    let wake = tokio::spawn({
        let core = core.clone();
        async move { core.wake_terminal(id).await }
    });
    tokio::task::yield_now().await;
    let state = core.lock().reg.terminals[&id].state.clone();
    let event = rx.try_recv().ok().map(|line| serde_json::from_str::<Value>(&line).unwrap());
    core.lock().stopping = true;
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    let _ = wake.await;
    drop(core);
    remove_root(root);
    assert_eq!(state, "waking");
    assert_eq!(event.unwrap()["params"]["type"], "waking");
}

#[tokio::test]
async fn wake_returns_the_spawn_acknowledgement_even_if_exit_is_already_recorded() {
    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id = st
            .reg
            .create(
                crate::terminals::NewTerminal { argv: vec!["sh".into()], keep: true, ..Default::default() },
                now_ms(),
            )
            .unwrap();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        t.state = "asleep".into();
        t.arm_recovery_command(vec!["sh".into()]);
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link {
            writer,
            pid: 0,
            instance: "fake".into(),
            current: true,
            exit_fallback: false,
            exit_fallback_ready: false,
            bye,
            bye_rx: None,
        });
        id
    };
    let wake = tokio::spawn({
        let core = core.clone();
        async move { core.wake_terminal(id).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while frames.try_recv().is_err() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("wake sends spawn");
    {
        let mut st = core.lock();
        core.spawn_result(&mut st, "fake", id, Ok(42));
        core.finish(&mut st, id, Exit { code: Some(0), signal: None });
    }
    let result = wake.await.unwrap();
    drop(core);
    remove_root(root);
    assert_eq!(result.unwrap().state, "live");
}

#[tokio::test(start_paused = true)]
async fn expiring_an_ended_terminals_image_wait_does_not_recreate_its_gate() {
    let (core, root) = test_core();
    core.lock().image_deadlines.insert(1, (1, tokio::time::Instant::now()));
    let timer = tokio::spawn(core.clone().expire_image_answers());
    tokio::task::yield_now().await;
    assert!(core.lock().image_deadlines.is_empty());
    let gate_recreated = core.lock().gates.contains_key(&1);
    timer.abort();
    let _ = timer.await;
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
    assert!(!gate_recreated);
}

#[tokio::test(start_paused = true)]
async fn image_streams_share_one_timer_task_and_keep_the_latest_deadline() {
    use crate::viewers::{AttachRequest, Display};
    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link {
            writer,
            pid: 0,
            instance: "fake".into(),
            current: true,
            exit_fallback: false,
            exit_fallback_ready: false,
            bye,
            bye_rx: None,
        });
        id
    };
    let viewer = Arc::new(crate::wire::Conn::default());
    let (channel, _) = core
        .attach(
            &viewer,
            id,
            AttachRequest {
                observe: false,
                observer_input: false,
                input_notifications: false,
                loss_notifications: false,
                paint_end: false,
                resize_notifications: false,
                input_rejections: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
            },
        )
        .unwrap();
    while frames.try_recv().is_ok() {}
    let runtime = tokio::runtime::Handle::current();
    let baseline = runtime.metrics().num_alive_tasks();
    let timer = tokio::spawn(core.clone().expire_image_answers());
    let probe = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";
    for _ in 0..1000 {
        core.output(&mut core.lock(), id, probe);
        core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c"));
        assert!(frames.try_recv().is_err());
        assert_eq!(core.lock().image_deadlines.len(), 1);
        assert_eq!(runtime.metrics().num_alive_tasks(), baseline + 1);
    }
    // An old, answered wait cannot release a newer unanswered one.
    let wait = crate::relay::image_answer_wait();
    tokio::time::advance(wait / 2).await;
    core.output(&mut core.lock(), id, probe);
    tokio::task::yield_now().await;
    tokio::time::advance(wait / 2 + Duration::from_millis(1)).await;
    tokio::task::yield_now().await;
    assert!(frames.try_recv().is_err());
    tokio::time::advance(wait / 2).await;
    tokio::task::yield_now().await;
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b[?62;22c"));
    assert!(core.lock().image_deadlines.is_empty());
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\"));
    // A complete answer received while input is gated owns its following DA1.
    for expire_before_release in [false, true] {
        core.lock().gates.entry(id).or_default().set_busy(true);
        core.output(&mut core.lock(), id, probe);
        core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
        assert!(frames.try_recv().is_err());
        if expire_before_release {
            tokio::time::advance(wait * 2).await;
            tokio::task::yield_now().await;
            assert!(frames.try_recv().is_err(), "expiry cannot overtake a queued answer");
        }
        let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
        assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c");
    }
    // The program can write DA1 in a later output chunk, after its answer was queued.
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\");
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    core.output(&mut core.lock(), id, b"\x1b[c\x1b[6n\x1b[5n");
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\x1b[1;1R\x1b[0n"));
    assert!(frames.try_recv().is_err(), "later DA1 cannot overtake a queued answer");
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c");
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, probe);
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    tokio::time::advance(wait * 2).await;
    tokio::task::yield_now().await;
    assert!(frames.try_recv().is_err(), "a later expiry cannot overtake an earlier queued answer");
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[?62;22c");
    core.output(&mut core.lock(), id, probe);
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\\x1b_Gi=99;O", true);
    assert_eq!(
        frames.try_recv().unwrap(),
        proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b_Gi=99;O")
    );
    core.viewer_input(&viewer, channel, b"K\x1b\\", true);
    assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"K\x1b\\"));
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, probe);
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    core.detach(&viewer, Some(channel));
    while let Ok(frame) = frames.try_recv() {
        assert_ne!(frame[0], proto::INPUT, "detaching cannot bypass an earlier queued answer");
    }
    let held = core.lock().gates.get_mut(&id).unwrap().set_busy(false);
    assert_eq!(held, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[?62;22c");
    timer.abort();
    let _ = timer.await;
    drop(core);
    remove_root(&root);
}

#[tokio::test]
async fn handover_carries_held_replies_and_answers_including_final_holder_output() {
    use crate::viewers::{AttachRequest, Display};
    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, done) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link {
            writer,
            pid: 0,
            instance: "fake".into(),
            current: true,
            exit_fallback: false,
            exit_fallback_ready: false,
            bye: bye.clone(),
            bye_rx: Some(done),
        });
        id
    };
    let viewer = Arc::new(crate::wire::Conn::default());
    let (channel, _) = core
        .attach(
            &viewer,
            id,
            AttachRequest {
                observe: false,
                observer_input: false,
                input_notifications: false,
                loss_notifications: false,
                paint_end: false,
                resize_notifications: false,
                input_rejections: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
            },
        )
        .unwrap();
    while frames.try_recv().is_ok() {}
    core.lock().gates.entry(id).or_default().set_busy(true);
    core.output(&mut core.lock(), id, b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    core.viewer_input(&viewer, channel, b"\x1b_Gi=31;OK\x1b\\", true);
    assert!(frames.try_recv().is_err());
    let last_output = core.clone();
    let holder = std::thread::spawn(move || {
        let goodbye = frames.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(goodbye[0], proto::GOODBYE);
        last_output.output(&mut last_output.lock(), id, b"\x1b_Gi=32,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
        bye.send(()).unwrap();
    });
    core.handover().await.unwrap();
    holder.join().unwrap();
    let successor = core;
    {
        let mut st = successor.lock();
        st.reg = read_state(&successor.paths.state.join("terminals.json")).unwrap();
        st.gates.clear();
        st.relays.clear();
        st.screens.clear();
    }
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    {
        let mut st = successor.lock();
        st.holders.push(Link {
            writer,
            pid: 0,
            instance: "fake".into(),
            current: true,
            exit_fallback: false,
            exit_fallback_ready: false,
            bye,
            bye_rx: None,
        });
        let welcome = proto::Welcome {
            version: proto::VERSION,
            instance: "fake".into(),
            pid: 0,
            build: crate::client::build_id(),
            login_session: None,
            draining: false,
            exit_fallback: false,
            exit_fallback_ready: false,
            previous: "handover".into(),
            terminals: vec![proto::HeldTerminal {
                id,
                pid: 0,
                cols: 80,
                rows: 24,
                exit: None,
                raw_offset: 0,
                saved_offset: 0,
                exit_fallback: None,
                exit_fallback_started: None,
                ready_ms: None,
            }],
        };
        successor.adopt(&mut st, &welcome, HashMap::new());
        assert!(st.reg.replies.is_empty());
        assert!(st.reg.drafts.is_empty());
    }
    assert_eq!(
        frames.try_recv().unwrap(),
        proto::frame(proto::INPUT, id, b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c\x1b[?62;22c")
    );
    assert!(frames.try_recv().is_err(), "carried replies are delivered once");
    drop(successor);
    remove_root(&root);
}

#[tokio::test(start_paused = true)]
async fn keys_pressed_during_a_paste_follow_its_submit() {
    use crate::viewers::{AttachRequest, Display};
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let (core, root) = test_core();
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let id = {
        let mut st = core.lock();
        let id =
            st.reg.create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, 0).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        st.screens.insert(id, Screen::new(80, 24, 1 << 20));
        st.holders.push(Link {
            writer,
            pid: 0,
            instance: "fake".into(),
            current: true,
            exit_fallback: false,
            exit_fallback_ready: false,
            bye,
            bye_rx: None,
        });
        id
    };
    let person = Arc::new(crate::wire::Conn::default());
    let (channel, _) = core
        .attach(
            &person,
            id,
            AttachRequest {
                observe: false,
                observer_input: false,
                input_notifications: false,
                loss_notifications: false,
                paint_end: false,
                resize_notifications: false,
                input_rejections: false,
                history: 0,
                size: (80, 24),
                display: Display::default(),
                resumed: false,
            },
        )
        .unwrap();
    // Ignore attach's resize frames. From here the fake holder sees only input.
    while frames.try_recv().is_ok() {}
    {
        let sending = core.send(id, "abc", false, None);
        tokio::pin!(sending);
        poll_fn(|cx| {
            assert!(sending.as_mut().poll(cx).is_pending(), "the paste must pause before submit");
            Poll::Ready(())
        })
        .await;
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"abc"));
        assert!(frames.try_recv().is_err());
        core.viewer_input(&person, channel, b"Z", false);
        assert!(frames.try_recv().is_err(), "the person's keys must stay held");
        tokio::time::advance(crate::input::PASTE_GAP).await;
        sending.await.unwrap();
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"\r"));
        assert_eq!(frames.try_recv().unwrap(), proto::frame(proto::INPUT, id, b"Z"));
    }
    drop(core);
    remove_root(&root);
}

#[tokio::test]
async fn server_exit_flushes_even_when_background_tasks_still_own_core() {
    let (mut core, root) = test_core();
    core.flush_saved().await.unwrap();
    let (release, blocked) = mpsc::channel();
    Arc::get_mut(&mut core).unwrap().registry_writer = RegistryWriter::start(move |_| {
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(())
    })
    .unwrap();
    let background_owner = core.clone();
    core.save(&core.lock());
    let finish = crate::server::finish(&core);
    tokio::pin!(finish);
    let waited = tokio::time::timeout(Duration::from_millis(10), &mut finish).await.is_err();
    release.send(()).unwrap();
    if waited {
        finish.await.unwrap();
    }
    drop(background_owner);
    remove_root(&root);
    assert!(waited, "serve returned before its queued snapshot finished");
}

#[tokio::test]
async fn server_stop_succeeds_even_when_the_registry_flush_times_out() {
    let (mut core, root) = test_core();
    core.flush_saved().await.unwrap();
    let (release, blocked) = mpsc::channel();
    let mut first = true;
    Arc::get_mut(&mut core).unwrap().registry_writer = RegistryWriter::start(move |_| {
        if first {
            first = false;
            blocked.recv_timeout(Duration::from_secs(15)).unwrap();
        }
        Ok(())
    })
    .unwrap();
    let call = crate::api::Call { core: &core, conn: None, plain: None };
    let started = Instant::now();
    let stop = crate::api::dispatch(&call, "server.stop", json!({})).await;
    release.send(()).unwrap();
    core.flush_saved().await.unwrap();
    drop(core);
    remove_root(&root);
    assert!(started.elapsed() >= Duration::from_secs(10), "stuck disks must still time out");
    assert_eq!(stop.unwrap()["stopped"], true);
}

#[tokio::test]
async fn a_wait_leaves_nothing_registered_however_it_ends() {
    let (core, root) = test_core();
    let spec = || crate::wait::WaitSpec { output: Some("never".into()), timeout: Duration::ZERO, after_turn: None };
    let new = || crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
    let (done, quiet) = {
        let mut st = core.lock();
        let done = st.reg.create(new(), now_ms()).unwrap();
        st.reg.finish(done, Some(0), None, "exited", now_ms());
        (done, st.reg.create(new(), now_ms()).unwrap())
    };
    // Neither sends anything afterwards that would clear a stale registration.
    assert_eq!(core.wait(done, spec(), None).await.reason, "exit");
    assert_eq!(core.wait(quiet, spec(), None).await.reason, "timeout");
    let left = {
        let st = core.lock();
        (st.events.subs.len(), st.output_watch.values().map(Vec::len).sum::<usize>())
    };
    drop(core);
    remove_root(&root);
    assert_eq!(left, (0, 0), "(event subscriptions, output watchers) left behind");
}

#[tokio::test(start_paused = true)]
async fn deferred_facts_keep_the_first_deadline_and_flush_only_the_remaining_terminals() {
    let (core, root) = test_core();
    let (a, b) = {
        let mut st = core.lock();
        let new = || crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
        let ids = (st.reg.create(new(), now_ms()).unwrap(), st.reg.create(new(), now_ms()).unwrap());
        core.save(&st);
        ids
    };
    core.registry_writer.flush().await.unwrap();
    let state = root.join("state");
    let snapshot = std::fs::read(state.join("terminals.json")).unwrap();
    let fact_path = |id| state.join("facts").join(format!("{id}.json"));
    let title = |id| {
        let saved: serde_json::Value = read_state(&fact_path(id)).unwrap();
        saved["facts"]["title"].clone()
    };

    let at = tokio::time::Instant::now();
    {
        let mut st = core.lock();
        st.reg.terminals.get_mut(&a).unwrap().title = "first".into();
        core.save_soon(a);
    }
    let deadline = at + SAVE_SOON;
    assert_eq!(core.submit_due_facts(), Some(deadline));
    tokio::time::advance(SAVE_SOON / 2).await;
    {
        let mut st = core.lock();
        st.reg.terminals.get_mut(&a).unwrap().title = "immediate".into();
        st.reg.terminals.get_mut(&b).unwrap().title = "deferred".into();
        core.save_soon(b);
        core.save_facts(&st, [a]);
    }
    core.registry_writer.flush().await.unwrap();
    assert_eq!(title(a), "immediate");
    assert!(!fact_path(b).exists());
    assert_eq!(core.submit_due_facts(), Some(deadline));
    tokio::time::advance(SAVE_SOON / 2).await;
    assert!(core.submit_due_facts().is_none());
    core.registry_writer.flush().await.unwrap();
    assert_eq!(title(b), "deferred");
    assert_eq!(std::fs::read(state.join("terminals.json")).unwrap(), snapshot);

    drop(core);
    remove_root(&root);
}

fn test_core() -> (Arc<Core>, PathBuf) {
    test_core_with_checkpoint(None)
}

fn test_core_with_checkpoint(legacy: Option<Value>) -> (Arc<Core>, PathBuf) {
    let root = std::env::temp_dir().join(format!("hc-persistence-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    if let Some(legacy) = legacy {
        std::fs::write(paths.state.join("docs.json"), legacy.to_string()).unwrap();
    }
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    (core, root)
}

#[tokio::test]
async fn starting_core_reads_legacy_documents_without_copying_them() {
    let legacy = json!({"mailbox": {"value": "pending", "version": 9}});
    let (core, root) = test_core_with_checkpoint(Some(legacy.clone()));
    let call = crate::api::Call { core: &core, conn: None, plain: None };
    let mailbox = crate::api::dispatch(&call, "doc.get", json!({"name": "mailbox"})).await.unwrap();
    let copied = core.paths.state.join("docs/doc-mailbox.json").exists();
    drop(core);
    remove_root(root);
    assert_eq!(mailbox, legacy["mailbox"]);
    assert!(!copied, "Core::start must not wait for the migration copy");
}

#[tokio::test]
async fn a_paused_document_import_preserves_legacy_versions_and_concurrent_cas() {
    let (core, root) = test_core_with_checkpoint(Some(json!({
        "app.first": {"value": null, "version": 4},
        "app.mailbox": {"value": "pending", "version": 9},
        "app.remaining": {"value": true, "version": 3},
    })));
    let docs = core.paths.state.join("docs");
    let (paused, awaiting_pause) = oneshot::channel();
    let (resume, awaiting_resume) = mpsc::channel();
    let pause = Mutex::new(Some((paused, awaiting_resume)));
    // Pause after staging the old mailbox value, before publishing it.
    let import = core
        .start_document_import_with(move |name| {
            if name == "app.mailbox" {
                let (paused, awaiting_resume) = pause.lock().unwrap().take().unwrap();
                paused.send(()).unwrap();
                awaiting_resume.recv_timeout(Duration::from_secs(5)).unwrap();
            }
        })
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), awaiting_pause).await.unwrap().unwrap();
    assert!(docs.join("doc-app.first.json").is_file());
    assert!(!docs.join("doc-app.mailbox.json").exists());
    assert!(!docs.join("doc-app.remaining.json").exists());

    let call = crate::api::Call { core: &core, conn: None, plain: None };
    let rpc = |method, params| crate::api::dispatch(&call, method, params);
    assert_eq!(
        rpc("doc.get", json!({"name": "app.mailbox"})).await.unwrap(),
        json!({"value": "pending", "version": 9})
    );
    assert_eq!(
        rpc("doc.list", json!({"prefix": "app."})).await.unwrap(),
        json!({"docs": [
            {"name": "app.first", "version": 4},
            {"name": "app.mailbox", "version": 9},
            {"name": "app.remaining", "version": 3}
        ]})
    );
    assert_eq!(
        rpc("doc.set", json!({"name": "app.mailbox", "version": 0, "value": "wrong"})).await.unwrap_err().kind,
        "conflict"
    );

    let deleting = rpc("doc.delete", json!({"name": "app.mailbox", "version": 9}));
    tokio::pin!(deleting);
    tokio::select! {
        biased;
        result = &mut deleting => panic!("delete did not wait for import: {result:?}"),
        () = async {} => {}
    }
    assert_eq!(
        rpc("doc.set", json!({"name": "app.mailbox", "version": 9, "value": "accepted"})).await.unwrap(),
        json!({"version": 10})
    );
    resume.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), &mut deleting).await.unwrap().unwrap_err().kind,
        "conflict",
        "delete must check CAS after import"
    );
    import.stop().await;
    let mailbox = json!({"value": "accepted", "version": 10});
    assert_eq!(rpc("doc.get", json!({"name": "app.mailbox"})).await.unwrap(), mailbox);
    assert_eq!(read_state::<Value>(&docs.join("doc-app.mailbox.json")).unwrap()["value"], mailbox["value"]);
    rpc("doc.delete", json!({"name": "app.first", "version": 4})).await.unwrap();
    assert!(!core.paths.state.join("docs.json").exists());
    assert_eq!(read_state::<Value>(&docs.join("doc-app.remaining.json")).unwrap()["version"], 3);
    remove_root(root);
}

#[tokio::test]
async fn label_and_kill_reply_with_the_record_observed_before_flushing() {
    for method in ["terminal.kill", "terminal.label"] {
        let (mut core, root) = test_core();
        core.flush_saved().await.unwrap();
        let (release, blocked) = mpsc::channel();
        Arc::get_mut(&mut core).unwrap().registry_writer = RegistryWriter::start(move |_| {
            blocked.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })
        .unwrap();
        let id = {
            let mut st = core.lock();
            let id = st
                .reg
                .create(crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() }, now_ms())
                .unwrap();
            st.reg.finish(id, Some(0), None, "exited", now_ms());
            core.save(&st);
            id
        };
        let reply = {
            let call = crate::api::Call { core: &core, conn: None, plain: None };
            let request =
                crate::api::dispatch(&call, method, json!({"terminal": crate::terminals::address(id), "labels": {}}));
            tokio::pin!(request);
            assert!(tokio::time::timeout(Duration::from_millis(10), &mut request).await.is_err());
            core.lock().reg.terminals.get_mut(&id).unwrap().turn = 1;
            // Both requests use the already queued snapshot.
            release.send(()).unwrap();
            request.await.unwrap()
        };
        let captured = reply["turn"].clone();
        drop(core);
        remove_root(&root);
        assert_eq!(captured, 0, "{method} returned a turn observed after its barrier: {reply}");
    }
}

#[cfg(unix)]
#[test]
fn a_blocked_registry_write_does_not_hold_the_core_lock() {
    use std::os::unix::ffi::OsStrExt;
    let root = crate::test_tmp().join(format!("hc-save-lock-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !core.paths.state.join("terminals.json").exists() {
        assert!(Instant::now() < deadline, "startup registry was not written");
        std::thread::sleep(Duration::from_millis(1));
    }
    let tmp = core.paths.state.join("terminals.tmp");
    let name = std::ffi::CString::new(tmp.as_os_str().as_bytes()).unwrap();
    // Opening this temporary file for writing waits for a reader, like a stalled disk.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (saved, done) = mpsc::channel();
    let saving = core.clone();
    let worker = std::thread::spawn(move || {
        saving.save(&saving.lock());
        saved.send(()).unwrap();
    });
    let returned = done.recv_timeout(Duration::from_millis(250)).is_ok();
    let unlocked = core.state.try_lock().is_ok();
    // Always release the blocked write, even when checking the old synchronous implementation.
    let reader = std::fs::File::open(&tmp).unwrap();
    worker.join().unwrap();
    drop(core);
    drop(reader);
    remove_root(&root);
    assert!(returned && unlocked, "saving to a stalled disk must leave output and input free to take the core lock");
}

#[tokio::test]
async fn a_prepared_restart_survives_sigterm_and_rejects_stop() {
    let root = std::env::temp_dir().join(format!("hc-restart-stop-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let call = crate::api::Call { core: &core, conn: None, plain: None };
    crate::api::dispatch(&call, "server.restart", serde_json::json!({})).await.unwrap();
    crate::restart::on_sigterm(&core);
    assert!(core.paths.state.join("restart-env.json").exists(), "SIGTERM keeps the explicit restart's note");
    let error = crate::api::dispatch(&call, "server.stop", serde_json::json!({})).await.unwrap_err();
    assert_eq!(error.kind, "unavailable");
    assert!(!core.lock().stopping, "a prepared handoff keeps its holders");
    crate::restart::discard(&core.paths);
    core.restart.store(false, std::sync::atomic::Ordering::SeqCst);
    crate::api::dispatch(&call, "server.stop", serde_json::json!({})).await.unwrap();
    assert!(crate::restart::prepare(&core, None).is_err(), "a stop already in progress wins");
    drop(core);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn host_shutdown_is_lost_without_overriding_explicit_actions() {
    for (killed, stopping, shutdown, expected) in [
        (false, false, false, "exited"),
        (false, false, true, "host_shutdown"),
        (false, true, false, "server_stop"),
        (false, true, true, "server_stop"),
        (true, false, false, "killed"),
        (true, false, true, "killed"),
        (true, true, false, "killed"),
        (true, true, true, "killed"),
    ] {
        assert_eq!(finish_reason(killed, stopping, shutdown), expected);
    }
}

#[cfg(unix)]
#[test]
fn a_new_holder_of_another_build_reports_both_identities() {
    let root = crate::test_tmp().join(format!("hc-holder-build-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (stream, mut holder) = UnixStream::pair().unwrap();
    let fake = std::thread::spawn(move || {
        assert_eq!(proto::read(&mut holder).unwrap().unwrap().0, proto::HELLO);
        let welcome = proto::Welcome {
            version: proto::VERSION,
            instance: "other".into(),
            pid: 0,
            build: "other-build".into(),
            login_session: None,
            draining: false,
            exit_fallback: false,
            exit_fallback_ready: false,
            previous: "none".into(),
            terminals: vec![],
        };
        io::Write::write_all(&mut holder, &proto::json_frame(proto::WELCOME, 0, &welcome)).unwrap();
        assert_eq!(proto::read(&mut holder).unwrap().unwrap().0, proto::DRAIN);
    });
    let err = core.take_over(stream, true, &root.join("run/core.holder.x.sock"), None).unwrap_err().to_string();
    assert!(err.contains("other-build"), "{err}");
    assert!(err.contains(&crate::client::build_id()), "{err}");
    assert!(core.lock().holders.is_empty());
    fake.join().unwrap();
    drop(core);
    remove_root(&root);
}

/// A frame no core can read: the reader of a link that gets it fails.
#[cfg(unix)]
const GARBAGE: [u8; 9] = [proto::OUTPUT, 1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff];

/// A core with one live terminal on a fake holder. Each connection's hello is
/// answered as told ("welcome", "garbage", or both), and the fake reports
/// what it saw: connection number, then "hello", "no hello" or "closed".
#[cfg(unix)]
fn on_fake_holder(root: &std::path::Path, answers: &[&str]) -> (Arc<Core>, u32, mpsc::Receiver<String>) {
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let id = {
        let mut st = core.lock();
        let new = crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
        let id = st.reg.create(new, now_ms()).unwrap();
        st.reg.terminals.get_mut(&id).unwrap().holder = Some("fake".into());
        id
    };
    let held = proto::HeldTerminal {
        id,
        pid: 0,
        cols: 80,
        rows: 24,
        exit: None,
        raw_offset: 0,
        saved_offset: 0,
        exit_fallback: None,
        exit_fallback_started: None,
        ready_ms: None,
    };
    let welcome = proto::Welcome {
        version: proto::VERSION,
        instance: "fake".into(),
        pid: 0,
        build: crate::client::build_id(),
        login_session: None,
        draining: false,
        exit_fallback: false,
        exit_fallback_ready: false,
        previous: "crash".into(),
        terminals: vec![held],
    };
    let mut welcome = proto::json_frame(proto::WELCOME, 0, &welcome);
    welcome.extend(proto::frame(proto::TAIL, id, b""));
    let socket = root.join("run/core.holder.fake.sock");
    let listener = platform::listen(&socket).unwrap();
    let answers: Vec<Vec<u8>> = answers
        .iter()
        .map(|a| {
            let mut frames = if a.contains("welcome") { welcome.clone() } else { vec![] };
            if a.contains("garbage") {
                frames.extend(GARBAGE);
            }
            frames
        })
        .collect();
    let (heard, reports) = mpsc::channel();
    std::thread::spawn(move || {
        for (n, (stream, answer)) in listener.incoming().zip(answers).enumerate() {
            let (mut stream, heard) = (stream.unwrap(), heard.clone());
            std::thread::spawn(move || {
                let Ok(Some(_)) = proto::read(&mut stream) else {
                    return heard.send(format!("{n} no hello")).unwrap();
                };
                heard.send(format!("{n} hello")).unwrap();
                std::thread::sleep(Duration::from_millis(50)); // time for the test to act, well within RELINK_WAIT
                let _ = io::Write::write_all(&mut stream, &answer);
                while let Ok(Some(_)) = proto::read(&mut stream) {} // the core's frames, until it closes
                let _ = heard.send(format!("{n} closed"));
            });
        }
    });
    core.take_over(platform::connect(&socket).unwrap(), false, &socket, None).unwrap();
    (core, id, reports)
}

#[cfg(unix)]
fn reported(reports: &mpsc::Receiver<String>, n: usize) -> Vec<String> {
    let mut seen: Vec<String> = (0..n).map_while(|_| reports.recv_timeout(Duration::from_secs(5)).ok()).collect();
    seen.sort();
    seen
}

/// Live and not ended by losing its holder: left for whoever adopts it next.
#[cfg(unix)]
fn still_live(core: &Core, id: u32) -> bool {
    core.lock().reg.terminals.get(&id).is_some_and(|t| t.is_live() && t.reason.is_none())
}

#[cfg(unix)]
#[test]
fn a_link_whose_reading_fails_reconnects_but_not_twice_in_a_row() {
    let root = crate::test_tmp().join(format!("hc-holder-relink-{}", platform::random_hex()));
    let (core, id, reports) = on_fake_holder(&root, &["welcome garbage", "welcome garbage", ""]);
    assert_eq!(
        reported(&reports, 5),
        ["0 closed", "0 hello", "1 closed", "1 hello", "2 no hello"],
        "each failed link closes; the first failure reconnects, the second soon after does not"
    );
    assert!(core.lock().holders.is_empty());
    assert!(still_live(&core, id));
    drop(core);
    remove_root(&root);
}

#[cfg(unix)]
#[test]
fn a_reconnect_the_holder_never_answers_gives_up_and_frees_holder_start() {
    let root = crate::test_tmp().join(format!("hc-holder-relink-{}", platform::random_hex()));
    let (core, id, reports) = on_fake_holder(&root, &["welcome garbage", ""]);
    assert_eq!(reported(&reports, 4), ["0 closed", "0 hello", "1 closed", "1 hello"]);
    let start = Instant::now();
    while core.holder_start.try_lock().is_err() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(core.holder_start.try_lock().is_ok(), "runs and stops can start holders again");
    assert!(still_live(&core, id));
    drop(core);
    remove_root(&root);
}

#[cfg(unix)]
#[test]
fn a_reconnect_whose_handshake_is_done_is_not_cut_however_slow_the_rest() {
    let root = crate::test_tmp().join(format!("hc-holder-relink-{}", platform::random_hex()));
    let (core, id, reports) = on_fake_holder(&root, &["welcome garbage", "welcome"]);
    while reports.recv_timeout(Duration::from_secs(5)).unwrap() != "1 hello" {}
    // Adopting waits for this lock: slow, but after the welcome came in time.
    let st = core.lock();
    std::thread::sleep(RELINK_WAIT * 3);
    drop(st);
    let start = Instant::now();
    while core.lock().holders.is_empty() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(RELINK_WAIT * 2);
    assert_eq!(core.lock().holders.len(), 1, "the new link stays");
    assert!(reports.try_iter().all(|r| r != "1 closed"), "and is not cut");
    assert!(still_live(&core, id));
    drop(core);
    remove_root(&root);
}

#[cfg(unix)]
#[test]
fn a_reconnect_that_fails_leaves_the_holders_terminals_live() {
    let root = crate::test_tmp().join(format!("hc-holder-relink-{}", platform::random_hex()));
    let (core, id, reports) = on_fake_holder(&root, &["welcome garbage", "garbage"]);
    assert_eq!(reported(&reports, 4), ["0 closed", "0 hello", "1 closed", "1 hello"]);
    assert!(core.lock().holders.is_empty());
    assert!(still_live(&core, id), "its holder still answers: nothing ends");
    drop(core);
    remove_root(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn waiting_for_holder_start_does_not_block_the_core_executor() {
    let root = crate::test_tmp().join(format!("hc-holder-start-{}", platform::random_hex()));
    let paths = Paths {
        state: root.join("state"),
        config: root.join("config.toml"),
        socket: root.join("run/core.sock"),
        holder_socket: root.join("run/core.holder.sock"),
    };
    paths.create_dirs().unwrap();
    let core = Core::start(paths, CoreInfo { id: "test".into(), name: "test".into() }).unwrap();
    let (ready, entered) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let c = core.clone();
    let blocker = std::thread::spawn(move || {
        let _starting = c.holder_start.lock().unwrap();
        ready.send(()).unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(1));
        // Prevent any real holder from starting, including if the regression stalls the executor.
        c.lock().stopping = true;
    });
    entered.recv().unwrap();
    let c = core.clone();
    let start = tokio::spawn(async move { c.ensure_holder().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let answered_while_starting = !core.lock().stopping;
    let _ = release.send(());
    blocker.join().unwrap();
    assert!(start.await.unwrap().is_err());
    drop(core);
    remove_root(&root);
    assert!(answered_while_starting, "holder startup blocked the core executor");
}

/// Holder threads can keep the core, and so its registry writer, alive a
/// moment after the test drops it: a last snapshot may still land.
fn remove_root(root: impl AsRef<std::path::Path>) {
    let start = Instant::now();
    loop {
        match std::fs::remove_dir_all(root.as_ref()) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if start.elapsed() < Duration::from_secs(5) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("removing {}: {e}", root.as_ref().display()),
        }
    }
}

/// What a subscriber hears when a holder whose program reported `tail` while
/// unwatched is adopted after a crash or a failed read (not a handover).
fn status_events_on_crash_adoption(tail: &[u8]) -> Vec<Value> {
    use crate::events::{Filter, Sink};
    use std::sync::atomic::AtomicBool;
    let (core, root) = test_core();
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let id = {
        let mut st = core.lock();
        let new = crate::terminals::NewTerminal { argv: vec!["sh".into()], ..Default::default() };
        let id = st.reg.create(new, now_ms()).unwrap();
        let t = st.reg.terminals.get_mut(&id).unwrap();
        t.holder = Some("fake".into());
        t.reported = true;
        t.status = Some(crate::status::Status {
            state: "working".into(),
            kind: None,
            progress: None,
            app: String::new(),
            title: String::new(),
            msg: String::new(),
        });
        core.subscribe(
            &mut st,
            Filter::default(),
            Sink::Plain { tx, behind: Arc::new(AtomicBool::new(false)), pid: None },
        );
        id
    };
    let welcome = proto::Welcome {
        version: proto::VERSION,
        instance: "fake".into(),
        pid: 0,
        build: crate::client::build_id(),
        login_session: None,
        draining: false,
        exit_fallback: false,
        exit_fallback_ready: false,
        previous: "crash".into(),
        terminals: vec![proto::HeldTerminal {
            id,
            pid: 1,
            cols: 80,
            rows: 24,
            exit: None,
            raw_offset: 0,
            saved_offset: 0,
            exit_fallback: None,
            exit_fallback_started: None,
            ready_ms: None,
        }],
    };
    {
        let mut st = core.lock();
        core.adopt(&mut st, &welcome, HashMap::from([(id, tail.to_vec())]));
    }
    let mut events = Vec::new();
    while let Ok(line) = rx.try_recv() {
        let msg: Value = serde_json::from_str(&line).unwrap();
        events.push(msg["params"].clone());
    }
    drop(core);
    remove_root(&root);
    events.into_iter().filter(|e| e["type"] == "status").collect()
}

#[test]
fn adopting_a_holder_announces_a_status_its_tail_changed() {
    let events = status_events_on_crash_adoption(b"\x1b]7501;state=working\x1b\\\x1b]7501;state=idle\x1b\\");
    assert_eq!(events.len(), 1, "one status event for the final word, not one per replayed report: {events:?}");
    assert_eq!(events[0]["data"]["status"]["state"], "idle");
    assert!(events[0]["data"]["status_ms"].is_u64(), "status events carry the machine timestamp");
}

#[test]
fn adopting_a_holder_whose_tail_repeats_the_status_announces_nothing() {
    let events = status_events_on_crash_adoption(b"\x1b]7501;state=working\x1b\\");
    assert!(events.is_empty(), "a replay of what subscribers already heard: {events:?}");
}
