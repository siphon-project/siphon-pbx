//! Import finalised engine WAVs from the private shared recording volume.

use siphon_pbx_core::message_waiting::Notifier;
use siphon_pbx_core::{Error, TenantId, db::Database, voicemail, wav};
use siphon_pbx_flow::ids::MailboxId;
use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration};
use tokio::io::AsyncReadExt;

pub struct Message {
    pub tenant: TenantId,
    pub mailbox: MailboxId,
    pub key: String,
    pub sip_call_id: String,
    pub caller_number: Option<String>,
    pub caller_name: Option<String>,
}
pub type SaveFuture<'a> = Pin<Box<dyn Future<Output = Result<u64, Error>> + Send + 'a>>;
pub trait Recordings: Send + Sync {
    fn path(&self, key: &str) -> String;
    fn save<'a>(&'a self, message: &'a Message) -> SaveFuture<'a>;
}

pub struct DatabaseRecordings {
    database: Database,
    directory: PathBuf,
    /// How a saved message reaches the phones watching the mailbox, when the telephony stack configures
    /// one: a message left is exactly when a message-waiting light has to come on.
    notifier: Option<Arc<Notifier>>,
}
impl DatabaseRecordings {
    pub fn new(database: Database, directory: PathBuf, notifier: Option<Arc<Notifier>>) -> Self {
        Self {
            database,
            directory,
            notifier,
        }
    }
}

fn io_error(error: impl std::fmt::Display) -> Error {
    Error::Corrupt {
        what: "voicemail recording",
        reason: error.to_string(),
    }
}

// One hour of mono PCM at 48 kHz fits; refuse an unexpectedly large engine file before allocating it.
const MAX_BYTES: u64 = 3600 * 48000 * 2 + 4096;

async fn completed_audio(path: &std::path::Path) -> Result<Vec<u8>, Error> {
    let mut last_error = "the engine did not finalise the recording".to_owned();
    // A caller's BYE may precede RecordingFinished (and close the SDK channel). The engine patches
    // the RIFF sizes only when its writer finishes; require the complete non-empty WAV before import.
    for _ in 0..30 {
        if let Ok(file) = tokio::fs::File::open(path).await {
            let mut audio = Vec::new();
            file.take(MAX_BYTES + 1)
                .read_to_end(&mut audio)
                .await
                .map_err(io_error)?;
            if audio.len() as u64 > MAX_BYTES {
                return Err(io_error("recording exceeds the size limit"));
            }
            match wav::normalise(&audio) {
                Ok(_) => return Ok(audio),
                Err(error) => last_error = error.to_string(),
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(io_error(last_error))
}

impl Recordings for DatabaseRecordings {
    fn path(&self, key: &str) -> String {
        self.directory
            .join(format!("{key}.wav"))
            .to_string_lossy()
            .into_owned()
    }
    fn save<'a>(&'a self, message: &'a Message) -> SaveFuture<'a> {
        Box::pin(async move {
            // key is generated locally, never taken from a SIP header or completion-event path.
            let path = self.path(&message.key);
            let bytes = completed_audio(std::path::Path::new(&path)).await?;
            let duration = voicemail::save(
                &self.database,
                self.notifier.as_deref(),
                &voicemail::Recording {
                    tenant: &message.tenant,
                    mailbox: &message.mailbox,
                    key: &message.key,
                    sip_call_id: &message.sip_call_id,
                    caller_number: message.caller_number.as_deref(),
                    caller_name: message.caller_name.as_deref(),
                },
                &bytes,
            )
            .await?;
            if let Err(error) = tokio::fs::remove_file(&path).await {
                tracing::error!(%error, %path, "saved voicemail but could not remove the engine file");
            }
            Ok(duration)
        })
    }
}

/// A short 1 kHz beep, PCM mono at 8 kHz, played through the same path as greetings.
pub fn beep() -> Arc<[u8]> {
    let samples: [i16; 8] = [0, 5792, 8192, 5792, 0, -5792, -8192, -5792];
    let length = 2400u32 * 2;
    let mut bytes = Vec::with_capacity(44 + length as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + length).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    bytes.extend_from_slice(&8000u32.to_le_bytes());
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.extend_from_slice(b"\x02\0\x10\0data");
    bytes.extend_from_slice(&length.to_le_bytes());
    for sample in samples.iter().cycle().take(2400) {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_beep_is_nonempty_300ms_pcm_audio() {
        let (audio, info) = wav::normalise(&beep()).expect("valid wav");
        assert_eq!(info.duration_ms, 300);
        assert_eq!(info.channels, 1);
        assert!(audio[44..].iter().any(|byte| *byte != 0));
    }

    #[tokio::test]
    async fn a_recording_is_not_imported_until_its_wav_header_is_finalised() {
        let path = std::env::temp_dir().join(format!(
            "pbx-recording-{}.wav",
            siphon_pbx_core::password::random_hex(8).expect("key")
        ));
        let complete = beep().to_vec();
        let mut unfinished = complete.clone();
        unfinished[4..8].copy_from_slice(&0u32.to_le_bytes());
        unfinished[40..44].copy_from_slice(&0u32.to_le_bytes());
        tokio::fs::write(&path, unfinished)
            .await
            .expect("unfinished recording");
        let reading = completed_audio(&path);
        let finalise = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            tokio::fs::write(&path, &complete).await.expect("finalise");
        };
        let (result, ()) = tokio::join!(reading, finalise);
        assert_eq!(result.expect("completed recording"), complete);
        tokio::fs::remove_file(path).await.expect("cleanup");
    }
}
