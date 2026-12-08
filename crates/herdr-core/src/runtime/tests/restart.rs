use super::*;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;

const TERMINAL: &str = "t1";

fn calls(core: &Arc<Core>) -> crate::api::Call<'_> {
    crate::api::Call { core, conn: None, plain: None }
}

fn running(core: &Core) -> (u32, mpsc::Receiver<Vec<u8>>) {
    let (writer, frames) = mpsc::channel();
    let (bye, _) = mpsc::channel();
    let mut st = core.lock();
    let id = st
        .reg
        .create(
            crate::terminals::NewTerminal { argv: vec!["shell".into()], keep: true, ..Default::default() },
            now_ms(),
        )
        .unwrap();
    let t = st.reg.terminals.get_mut(&id).unwrap();
    assert_eq!(t.address, TERMINAL);
    t.arm_recovery_command(vec!["recover".into()]);
    t.pid = Some(41);
    t.holder = Some("fixture".into());
    t.program_started_ms = Some(0);
    t.paste_gap_ms = Some(30_000);
    st.screens.insert(id, Screen::new(80, 24, 1 << 20));
    st.holders.push(Link {
        writer,
        pid: 0,
        instance: "fixture".into(),
        current: true,
        exit_fallback: false,
        exit_fallback_ready: false,
        bye,
        bye_rx: None,
    });
    (id, frames)
}

async fn frame(frames: &mpsc::Receiver<Vec<u8>>, kind: u8) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(frame) = frames.try_recv() {
                let (actual, _, payload) = proto::read(&mut frame.as_slice()).unwrap().unwrap();
                if actual == kind {
                    return payload;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    })
    .await
    .expect("holder frame")
}

async fn pending<F: Future>(mut fut: Pin<&mut F>) {
    poll_fn(|cx| {
        assert!(fut.as_mut().poll(cx).is_pending(), "operation must wait for the holder");
        Poll::Ready(())
    })
    .await;
}

#[tokio::test]
async fn restart_cancels_the_old_send_and_shares_one_spawn_with_joiners() {
    use crate::api::dispatch;
    use crate::events::{Filter, Sink};
    use std::pin::pin;
    use std::sync::atomic::AtomicBool;

    let (core, root) = test_core();
    let (id, frames) = running(&core);
    let (tx, mut events) = tokio::sync::mpsc::channel(16);
    core.subscribe(
        &mut core.lock(),
        Filter::default(),
        Sink::Plain { tx, behind: Arc::new(AtomicBool::new(false)), pid: None },
    );
    let api = calls(&core);
    let params = || json!({"terminal": TERMINAL});
    let send = |text| dispatch(&api, "terminal.send", json!({"terminal": TERMINAL, "text": text}));
    let mut old = pin!(send("old input"));
    pending(old.as_mut()).await;
    assert_eq!(frame(&frames, proto::INPUT).await, b"old input");
    assert!(core.lock().gates[&id].busy());

    let mut first = pin!(dispatch(&api, "terminal.restart", params()));
    pending(first.as_mut()).await;
    let stopped = dispatch(&api, "terminal.get", params()).await.unwrap();
    assert_eq!(stopped["restartable"], false);
    assert!(!core.lock().gates.contains_key(&id));
    let err = tokio::time::timeout(Duration::from_secs(2), old).await.unwrap().unwrap_err();
    assert_eq!(err.kind, "unavailable");
    assert_eq!(proto::parse::<proto::Signal>(&frame(&frames, proto::SIGNAL).await).unwrap().signal, signal::HUP);

    let mut second = pin!(dispatch(&api, "terminal.restart", params()));
    let mut queued = pin!(send("new input"));
    pending(second.as_mut()).await;
    pending(queued.as_mut()).await;
    core.finish(&mut core.lock(), id, Exit { code: Some(0), signal: None });

    let spawn = proto::parse::<proto::Spawn>(&frame(&frames, proto::SPAWN).await).unwrap();
    assert_eq!(spawn.argv, ["recover"]);
    let mut third = pin!(dispatch(&api, "terminal.restart", params()));
    pending(third.as_mut()).await;
    let waking = dispatch(&api, "terminal.get", params()).await.unwrap();
    assert_eq!(waking["restartable"], false);
    assert!(waking["wake_attempt_id"].is_string());
    {
        let mut st = core.lock();
        st.reg.terminals.get_mut(&id).unwrap().paste_gap_ms = Some(0);
        core.spawn_result(&mut st, "fixture", id, Ok(42));
        st.reg.terminals.get_mut(&id).unwrap().program_started_ms = Some(0);
    }
    for result in [first.await, second.await, third.await] {
        let t = result.unwrap();
        assert_eq!(t["state"], "live");
        assert_eq!(t["restartable"], true);
        assert_eq!(t["pid"], 42);
    }
    queued.await.unwrap();
    assert_eq!(frame(&frames, proto::INPUT).await, b"new input");
    assert_eq!(frame(&frames, proto::INPUT).await, b"\r");

    let mut lifecycle = Vec::new();
    while let Ok(line) = events.try_recv() {
        let event: Value = serde_json::from_str(&line).unwrap();
        let event = &event["params"];
        if let Some(kind @ ("slept" | "waking" | "woke" | "finished" | "lost")) = event["type"].as_str() {
            if matches!(kind, "waking" | "woke") {
                assert_eq!(event["data"]["wake_attempt_id"], waking["wake_attempt_id"]);
            }
            lifecycle.push(kind.to_owned());
        }
    }
    assert_eq!(lifecycle, ["slept", "waking", "woke"]);
    assert!(!core.lock().gates[&id].busy());
    remove_root(root);
}

#[tokio::test]
async fn restart_joins_an_ordinary_sleep_before_the_program_has_exited() {
    use crate::api::dispatch;
    use std::pin::pin;

    let (core, root) = test_core();
    let (id, frames) = running(&core);
    let api = calls(&core);
    let params = || json!({"terminal": TERMINAL});
    let mut sleep = pin!(dispatch(&api, "terminal.sleep", params()));
    pending(sleep.as_mut()).await;
    frame(&frames, proto::SIGNAL).await;
    let mut restart = pin!(dispatch(&api, "terminal.restart", params()));
    pending(restart.as_mut()).await;
    core.finish(&mut core.lock(), id, Exit { code: Some(0), signal: None });
    frame(&frames, proto::SPAWN).await;
    core.spawn_result(&mut core.lock(), "fixture", id, Ok(42));
    assert_eq!(sleep.await.unwrap()["state"], "asleep");
    let restarted = restart.await.unwrap();
    assert_eq!(restarted["pid"], 42);
    assert_eq!(restarted["state"], "live");
    remove_root(root);
}
