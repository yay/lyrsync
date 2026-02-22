use lyrsync::lrc::parse_lrc_str;
use std::time::Duration;

#[test]
fn parses_supported_lrc_formats_and_sorts() {
    let content = "[00:10.50]second\n[00:03]first\n[00:05.005]middle";
    let cues = parse_lrc_str(content);

    assert_eq!(cues.len(), 3);
    assert_eq!(cues[0].text, "first");
    assert_eq!(cues[0].ts, Duration::from_secs(3));
    assert_eq!(cues[1].text, "middle");
    assert_eq!(cues[1].ts, Duration::from_millis(5005));
    assert_eq!(cues[2].text, "second");
    assert_eq!(cues[2].ts, Duration::from_millis(10_500));
}

#[test]
fn ignores_malformed_lines_and_tags() {
    let content = "[ar:Artist]\ninvalid\n[00:61]bad-seconds\n[01:02]ok";
    let cues = parse_lrc_str(content);

    assert_eq!(cues.len(), 1);
    assert_eq!(cues[0].text, "ok");
    assert_eq!(cues[0].ts, Duration::from_secs(62));
}
