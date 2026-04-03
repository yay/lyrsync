use anyhow::{Context, Result, anyhow};
use std::{
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::mpsc,
    thread::{self, JoinHandle},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavSpec {
    pub channels: u16,
    pub sample_rate: u32,
}

#[derive(Clone)]
pub struct WavSampleSender {
    tx: mpsc::Sender<Vec<i16>>,
}

impl WavSampleSender {
    pub fn send(&self, samples: Vec<i16>) -> Result<()> {
        if samples.is_empty() {
            return Ok(());
        }

        self.tx
            .send(samples)
            .map_err(|_| anyhow!("WAV writer thread is no longer available"))
    }
}

pub struct AsyncWavWriter {
    tx: Option<mpsc::Sender<Vec<i16>>>,
    join: Option<JoinHandle<Result<()>>>,
}

impl AsyncWavWriter {
    pub fn create(path: PathBuf, spec: WavSpec) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let join = thread::spawn(move || run_writer(path, spec, rx));

        Ok(Self {
            tx: Some(tx),
            join: Some(join),
        })
    }

    pub fn sender(&self) -> Result<WavSampleSender> {
        let tx = self
            .tx
            .as_ref()
            .context("WAV writer has already been closed")?
            .clone();

        Ok(WavSampleSender { tx })
    }

    pub fn finish(&mut self) -> Result<()> {
        self.tx.take();

        let Some(join) = self.join.take() else {
            return Ok(());
        };

        match join.join() {
            Ok(result) => result,
            Err(_) => Err(anyhow!("WAV writer thread panicked")),
        }
    }
}

impl Drop for AsyncWavWriter {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

fn run_writer(path: PathBuf, spec: WavSpec, rx: mpsc::Receiver<Vec<i16>>) -> Result<()> {
    let file = File::create(&path)
        .with_context(|| format!("failed to create WAV file {}", path.display()))?;
    let mut writer = BufWriter::new(file);

    write_header(&mut writer, spec, 0)?;

    let mut data_bytes = 0_u64;
    while let Ok(samples) = rx.recv() {
        for sample in samples {
            writer
                .write_all(&sample.to_le_bytes())
                .with_context(|| format!("failed to write WAV data to {}", path.display()))?;
            data_bytes = data_bytes.saturating_add(2);
        }
    }

    finalize_header(&mut writer, spec, data_bytes)?;
    writer
        .flush()
        .with_context(|| format!("failed to flush WAV file {}", path.display()))
}

fn finalize_header(writer: &mut BufWriter<File>, spec: WavSpec, data_bytes: u64) -> Result<()> {
    let clamped_data_bytes = data_bytes.min(u32::MAX as u64) as u32;
    writer
        .seek(SeekFrom::Start(0))
        .context("failed to seek while finalizing WAV header")?;
    write_header(writer, spec, clamped_data_bytes)
}

fn write_header(writer: &mut BufWriter<File>, spec: WavSpec, data_bytes: u32) -> Result<()> {
    let block_align = spec.channels.saturating_mul(2);
    let byte_rate = spec.sample_rate.saturating_mul(block_align as u32);
    let riff_chunk_size = 36_u32.saturating_add(data_bytes);

    writer.write_all(b"RIFF")?;
    writer.write_all(&riff_chunk_size.to_le_bytes())?;
    writer.write_all(b"WAVE")?;
    writer.write_all(b"fmt ")?;
    writer.write_all(&16_u32.to_le_bytes())?;
    writer.write_all(&1_u16.to_le_bytes())?;
    writer.write_all(&spec.channels.to_le_bytes())?;
    writer.write_all(&spec.sample_rate.to_le_bytes())?;
    writer.write_all(&byte_rate.to_le_bytes())?;
    writer.write_all(&block_align.to_le_bytes())?;
    writer.write_all(&16_u16.to_le_bytes())?;
    writer.write_all(b"data")?;
    writer.write_all(&data_bytes.to_le_bytes())?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{AsyncWavWriter, WavSpec};
    use std::{fs, path::PathBuf};

    #[test]
    fn writes_pcm_wav_header_and_payload() {
        let path = PathBuf::from("/tmp/lyrsync-wav-writer-test.wav");
        let _ = fs::remove_file(&path);

        let mut writer = AsyncWavWriter::create(
            path.clone(),
            WavSpec {
                channels: 2,
                sample_rate: 44_100,
            },
        )
        .expect("writer should be created");
        let sender = writer.sender().expect("sender should be available");
        sender
            .send(vec![0, 1_000, -1_000, 2_000])
            .expect("samples should be queued");
        drop(sender);
        writer.finish().expect("writer should finalize");

        let bytes = fs::read(&path).expect("test WAV file should exist");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 8);
        assert_eq!(bytes.len(), 52);

        let _ = fs::remove_file(path);
    }
}
