use crate::model::LyricCue;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LrcError {
    #[error("failed to read LRC file: {0}")]
    Read(#[from] std::io::Error),
    #[error("failed to write LRC file: {0}")]
    Write(std::io::Error),
}

pub fn matching_lrc_path(audio_path: &Path) -> PathBuf {
    audio_path.with_extension("lrc")
}

pub fn load_lrc_file(path: &Path) -> Result<Vec<LyricCue>, LrcError> {
    let content = fs::read_to_string(path)?;
    Ok(parse_lrc_str(&content))
}

pub fn parse_lrc_str(content: &str) -> Vec<LyricCue> {
    let mut cues = content
        .lines()
        .filter_map(parse_lrc_line)
        .collect::<Vec<_>>();
    cues.sort_by_key(|cue| cue.ts);
    cues
}

pub fn write_lrc_file(path: &Path, cues: &[LyricCue]) -> Result<(), LrcError> {
    let mut sorted = cues.to_vec();
    sorted.sort_by_key(|cue| cue.ts);

    let mut output = String::new();
    for cue in sorted {
        output.push('[');
        output.push_str(&format_lrc_timestamp(cue.ts));
        output.push(']');
        output.push_str(&cue.text);
        output.push('\n');
    }

    fs::write(path, output).map_err(LrcError::Write)
}

pub fn current_lyric_index(cues: &[LyricCue], position: Duration) -> Option<usize> {
    let idx = cues.partition_point(|cue| cue.ts <= position);
    if idx == 0 { None } else { Some(idx - 1) }
}

pub fn current_lyric_line(cues: &[LyricCue], position: Duration) -> Option<&str> {
    current_lyric_index(cues, position).map(|idx| cues[idx].text.as_str())
}

fn parse_lrc_line(line: &str) -> Option<LyricCue> {
    if !line.starts_with('[') {
        return None;
    }

    let close_ix = line.find(']')?;
    let timestamp_raw = &line[1..close_ix];
    let ts = parse_timestamp(timestamp_raw)?;
    let text = line[close_ix + 1..].trim().to_string();

    Some(LyricCue { ts, text })
}

fn parse_timestamp(raw: &str) -> Option<Duration> {
    let (minutes_raw, seconds_raw) = raw.split_once(':')?;
    let minutes = minutes_raw.parse::<u64>().ok()?;

    let (seconds, millis) = match seconds_raw.split_once('.') {
        Some((sec_raw, frac_raw)) => {
            let sec = sec_raw.parse::<u64>().ok()?;
            let millis = fraction_to_millis(frac_raw)?;
            (sec, millis)
        }
        None => (seconds_raw.parse::<u64>().ok()?, 0),
    };

    if seconds >= 60 {
        return None;
    }

    let total_millis = minutes
        .saturating_mul(60_000)
        .saturating_add(seconds.saturating_mul(1_000))
        .saturating_add(millis);

    Some(Duration::from_millis(total_millis))
}

fn fraction_to_millis(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }

    let millis = match raw.len() {
        1 => raw.parse::<u64>().ok()?.saturating_mul(100),
        2 => raw.parse::<u64>().ok()?.saturating_mul(10),
        _ => raw[..3].parse::<u64>().ok()?,
    };

    Some(millis)
}

fn format_lrc_timestamp(ts: Duration) -> String {
    let total_centiseconds = ((ts.as_millis() as u64).saturating_add(5)) / 10;
    let minutes = total_centiseconds / 6_000;
    let seconds = (total_centiseconds / 100) % 60;
    let centiseconds = total_centiseconds % 100;

    format!("{minutes:02}:{seconds:02}.{centiseconds:02}")
}
