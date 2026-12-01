//! Argument handling for the custom exec_stream harness.

#[path = "exec_stream/options.rs"]
mod options;

#[test]
fn ci_threads_are_not_a_filter() {
    let opts = options::parse(["--test-threads", "2"]).unwrap();
    assert!(!opts.list);
    assert!(opts.matches("a_stream_on_a_machine_is_relayed_both_ways"));
    assert!(opts.matches("stdout_arrives_while_the_program_still_runs"));
}

#[test]
fn filters_and_exact_work_with_standard_options() {
    let opts = options::parse(["--nocapture", "--test-threads=2", "relay"]).unwrap();
    assert!(opts.matches("a_stream_on_a_machine_is_relayed_both_ways"));
    assert!(!opts.matches("a_plain_connection_is_refused"));
    let opts = options::parse(["--exact", "a_plain_connection_is_refused"]).unwrap();
    assert!(opts.matches("a_plain_connection_is_refused"));
    assert!(!opts.matches("a_plain_connection_is_refused_extra"));
}

#[test]
fn bad_options_do_not_silently_run_the_wrong_tests() {
    for args in [vec!["--test-threads"], vec!["--test-threads", "0"], vec!["--test-threads", "x"], vec!["--typo"]] {
        assert!(options::parse(args).is_err());
    }
}
