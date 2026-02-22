use lyrsync::{lrc::current_lyric_line, model::LyricCue};
use std::time::Duration;

fn cues() -> Vec<LyricCue> {
    vec![
        LyricCue {
            ts: Duration::from_secs(5),
            text: "line 1".to_string(),
        },
        LyricCue {
            ts: Duration::from_secs(10),
            text: "line 2".to_string(),
        },
        LyricCue {
            ts: Duration::from_secs(20),
            text: "line 3".to_string(),
        },
    ]
}

#[test]
fn returns_none_before_first_timestamp() {
    assert_eq!(current_lyric_line(&cues(), Duration::from_secs(4)), None);
}

#[test]
fn returns_line_on_exact_timestamp() {
    assert_eq!(
        current_lyric_line(&cues(), Duration::from_secs(10)),
        Some("line 2")
    );
}

#[test]
fn returns_previous_line_between_timestamps() {
    assert_eq!(
        current_lyric_line(&cues(), Duration::from_secs(15)),
        Some("line 2")
    );
}

#[test]
fn holds_last_line_after_end() {
    assert_eq!(
        current_lyric_line(&cues(), Duration::from_secs(90)),
        Some("line 3")
    );
}
