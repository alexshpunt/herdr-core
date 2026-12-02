use super::*;

#[test]
fn disabled_traffic_does_not_inspect_keys_and_reset_clears_the_overflow_rows() {
    let stats = Stats::default();
    stats.record_event(|| panic!("off must not inspect event data"));
    stats.record_output(|| panic!("off must not inspect terminal output"));
    stats.snapshot(StatsParams { enable: Some(true), reset: false });
    for i in 0..MAX_CALLERS + 2 {
        stats.record_event(|| Some(("doc", format!("pid:{i}"), 5)));
    }
    let oversized = "x".repeat(MAX_TRAFFIC_KEY_BYTES + 1);
    stats.record_output(|| Some((&oversized, 4)));
    let frozen = stats.snapshot(StatsParams { enable: Some(false), reset: false });
    assert_eq!(frozen.traffic.events[0].volume.count, (MAX_CALLERS + 2) as u64);
    let overflow = frozen.traffic.events[0].subscribers.last().unwrap();
    assert_eq!(overflow.subscriber, None);
    assert_eq!((overflow.volume.count, overflow.volume.bytes), (2, 10));
    assert_eq!(frozen.traffic.terminal_output[0].terminal, None);
    assert_eq!(frozen.traffic.terminal_output[0].volume.bytes, 4);

    let cleared = stats.snapshot(StatsParams { enable: None, reset: true });
    assert!(!cleared.enabled);
    assert!(cleared.traffic.events.is_empty());
    assert!(cleared.traffic.terminal_output.is_empty());
}
