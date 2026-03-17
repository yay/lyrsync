use crate::model::TrackInfo;
use anyhow::{Error, Result};
use rodio::{
    Decoder, DeviceSinkBuilder, MixerDeviceSink, Player, Source, source::SeekError,
    stream::DeviceSinkError,
};
use std::{fs::File, path::Path, process::Command, time::Duration};
use symphonia::core::{
    formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
};
use thiserror::Error;

pub trait AudioEngine {
    fn load(&mut self, path: &Path) -> Result<TrackInfo>;
    fn play(&mut self) -> Result<()>;
    fn pause(&mut self) -> Result<()>;
    fn seek(&mut self, position: Duration) -> Result<()>;
    fn position(&self) -> Duration;
    fn duration(&self) -> Option<Duration>;
    fn is_playing(&self) -> bool;
    fn volume(&self) -> f32;
    fn set_volume(&mut self, volume: f32) -> Result<()>;
}

#[derive(Debug, Error)]
enum AudioBackendError {
    #[error("failed to open default output sink: {0}")]
    OpenOutputSink(DeviceSinkError),
    #[error("failed to open audio file {path}: {source}")]
    OpenFile {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to decode audio file {path}: {source}")]
    DecodeFile {
        path: String,
        #[source]
        source: rodio::decoder::DecoderError,
    },
    #[error("failed to seek to position {position:?}: {source}")]
    Seek {
        position: Duration,
        #[source]
        source: SeekError,
    },
}

pub struct RodioEngine {
    _sink: MixerDeviceSink,
    player: Player,
    current_duration: Option<Duration>,
}

impl RodioEngine {
    pub fn new() -> Result<Self> {
        let sink = DeviceSinkBuilder::open_default_sink()
            .map_err(AudioBackendError::OpenOutputSink)
            .map_err(Error::new)?;
        let player = Player::connect_new(sink.mixer());

        Ok(Self {
            _sink: sink,
            player,
            current_duration: None,
        })
    }
}

impl AudioEngine for RodioEngine {
    fn load(&mut self, path: &Path) -> Result<TrackInfo> {
        self.player.stop();

        let path_display = path.display().to_string();

        let probe_file = File::open(path).map_err(|source| AudioBackendError::OpenFile {
            path: path_display.clone(),
            source,
        })?;
        let duration = Decoder::try_from(probe_file)
            .map_err(|source| AudioBackendError::DecodeFile {
                path: path_display.clone(),
                source,
            })?
            .total_duration()
            .or_else(|| probe_duration_with_symphonia(path))
            .or_else(|| probe_duration_with_ffprobe(path))
            .unwrap_or(Duration::ZERO);

        let playback_file = File::open(path).map_err(|source| AudioBackendError::OpenFile {
            path: path_display.clone(),
            source,
        })?;
        let decoder =
            Decoder::try_from(playback_file).map_err(|source| AudioBackendError::DecodeFile {
                path: path_display,
                source,
            })?;

        self.player.append(decoder);
        self.player.play();

        self.current_duration = Some(duration);

        let display_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());

        Ok(TrackInfo {
            path: path.to_path_buf(),
            display_name,
            duration,
        })
    }

    fn play(&mut self) -> Result<()> {
        self.player.play();
        Ok(())
    }

    fn pause(&mut self) -> Result<()> {
        self.player.pause();
        Ok(())
    }

    fn seek(&mut self, position: Duration) -> Result<()> {
        self.player
            .try_seek(position)
            .map_err(|source| AudioBackendError::Seek { position, source })
            .map_err(Error::new)
    }

    fn position(&self) -> Duration {
        self.player.get_pos()
    }

    fn duration(&self) -> Option<Duration> {
        self.current_duration
    }

    fn is_playing(&self) -> bool {
        !self.player.empty() && !self.player.is_paused()
    }

    fn volume(&self) -> f32 {
        self.player.volume()
    }

    fn set_volume(&mut self, volume: f32) -> Result<()> {
        self.player.set_volume(volume.clamp(0.0, 1.0));
        Ok(())
    }
}

fn probe_duration_with_symphonia(path: &Path) -> Option<Duration> {
    let src = File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(src), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(ext);
    }

    let mut probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;

    let track = probed.format.default_track()?;
    let track_id = track.id;
    let time_base = track.codec_params.time_base?;

    if let Some(n_frames) = track.codec_params.n_frames {
        return Some(time_base.calc_time(n_frames).into());
    }

    let mut max_ts = 0_u64;
    let mut max_dur = 0_u64;

    loop {
        match probed.format.next_packet() {
            Ok(packet) => {
                if packet.track_id() == track_id {
                    max_ts = packet.ts();
                    max_dur = packet.dur();
                }
            }
            Err(symphonia::core::errors::Error::IoError(io_err))
                if io_err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(_) => break,
        }
    }

    if max_ts == 0 && max_dur == 0 {
        return None;
    }

    Some(time_base.calc_time(max_ts.saturating_add(max_dur)).into())
}

fn probe_duration_with_ffprobe(path: &Path) -> Option<Duration> {
    let output = Command::new("ffprobe")
        .arg("-v")
        .arg("error")
        .arg("-show_entries")
        .arg("format=duration")
        .arg("-of")
        .arg("default=nw=1:nk=1")
        .arg(path)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let seconds_str = String::from_utf8(output.stdout).ok()?;
    let seconds = seconds_str.trim().parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }

    Some(Duration::from_secs_f64(seconds))
}
