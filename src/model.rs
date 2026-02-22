use std::{path::PathBuf, time::Duration};

#[derive(Clone, Debug)]
pub struct TrackInfo {
    pub path: PathBuf,
    pub display_name: String,
    pub duration: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricCue {
    pub ts: Duration,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

#[derive(Clone, Debug, Default)]
pub struct UiState {
    pub track: Option<TrackInfo>,
    pub status: PlaybackStatus,
    pub position: Duration,
    pub lyrics: Vec<LyricCue>,
    pub current_lyric: String,
    pub seek_in_progress: bool,
}
