//! Import finalised engine WAVs from the private shared recording volume.

use siphon_pbx_core::message_waiting::Notifier;
use siphon_pbx_core::voicemail_email::Wake;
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
/// What became of the engine's file when a voicemail recording ended.
///
/// The empty case is its own answer rather than an error because a caller who hangs up during the
/// greeting is ordinary and common, and an error there puts a red row in the call log — the one signal
/// an operator has to be able to trust. It is not the same thing as a recording that could not be
/// stored, and it is not the same thing as a recording that *should* have held audio: which of those
/// two an empty file is depends on how long it was open, which is the flow executor's to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    /// The message is stored. How long it plays.
    Message { duration_ms: u64 },
    /// The engine finalised the file and it holds no audio at all, so there was no message to store.
    /// The file is removed: a WAV header with no samples behind it is not evidence of anything the log
    /// does not already say, and leaving it behind is how the recordings volume fills up.
    NoAudio,
}

pub type SaveFuture<'a> = Pin<Box<dyn Future<Output = Result<Saved, Error>> + Send + 'a>>;
/// The audio of a finalised engine file, or `None` when it holds none at all.
pub type CompletedFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Vec<u8>>, Error>> + Send + 'a>>;
pub trait Recordings: Send + Sync {
    fn path(&self, key: &str) -> String;
    fn save<'a>(&'a self, message: &'a Message) -> SaveFuture<'a>;
    /// Read a finalised engine recording at `path`, waiting for the engine to patch its RIFF sizes.
    ///
    /// `Ok(None)` is a complete file with no audio behind its header — a caller who said nothing, or a
    /// media gate that refused every packet. It is an answer and not a failure, for the reason
    /// [`Saved::NoAudio`] gives, and the caller decides what it means.
    ///
    /// Exposed on the trait rather than kept private so that a call's recording ([`crate::media_intent`])
    /// reads an engine file through the same wait a voicemail message does. A second copy of that wait
    /// is a second place for the three-second finalisation window to be got wrong.
    ///
    /// Unlike [`Self::save`] it neither stores nor removes anything: where a call's audio belongs is the
    /// caller's business, and the file is removed only once it is safely somewhere else.
    fn completed<'a>(&'a self, path: &'a str) -> CompletedFuture<'a>;
}

pub struct DatabaseRecordings {
    database: Database,
    directory: PathBuf,
    /// How a saved message reaches the phones watching the mailbox, when the telephony stack configures
    /// one: a message left is exactly when a message-waiting light has to come on.
    notifier: Option<Arc<Notifier>>,
    /// Wakes the voicemail email worker once a message is saved. Saving queues the email itself, in the
    /// statement that stores the message; this only makes it go now rather than at the worker's next
    /// poll, and nothing here waits on a mail server.
    email: Wake,
}
impl DatabaseRecordings {
    pub fn new(
        database: Database,
        directory: PathBuf,
        notifier: Option<Arc<Notifier>>,
        email: Wake,
    ) -> Self {
        Self {
            database,
            directory,
            notifier,
            email,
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

/// What the engine's file turned out to hold.
enum Finished {
    /// Audio, as the bytes the engine wrote.
    Audio(Vec<u8>),
    /// A finalised WAV with no audio behind its header.
    Empty,
}

/// Read the engine's recording once it has finalised the file.
///
/// An empty file is its own answer rather than a failure. A WAV whose header is complete and whose
/// data chunk holds no whole sample frame is not a file still being written: three seconds of waiting
/// on, it is everything the engine is ever going to put there. What that means for the call is
/// [`Saved::NoAudio`]'s business, not this function's.
async fn completed_audio(path: &std::path::Path) -> Result<Finished, Error> {
    let mut last_error = None;
    // A caller's BYE may precede RecordingFinished (and close the SDK channel). The engine patches
    // the RIFF sizes only when its writer finishes; require the complete WAV before import.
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
                // Under a millisecond of audio is no message either, and the store refuses a
                // zero-length message outright, so it is the empty answer and not a failed insert.
                Ok((_, info)) if info.duration_ms == 0 => return Ok(Finished::Empty),
                Ok(_) => return Ok(Finished::Audio(audio)),
                Err(error) => last_error = Some(error),
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    match last_error {
        Some(wav::WavError::Empty) => Ok(Finished::Empty),
        Some(error) => Err(io_error(error)),
        None => Err(io_error("the engine did not finalise the recording")),
    }
}

impl Recordings for DatabaseRecordings {
    fn completed<'a>(&'a self, path: &'a str) -> CompletedFuture<'a> {
        Box::pin(async move {
            match completed_audio(std::path::Path::new(path)).await? {
                Finished::Audio(bytes) => Ok(Some(bytes)),
                Finished::Empty => Ok(None),
            }
        })
    }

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
            let bytes = match completed_audio(std::path::Path::new(&path)).await? {
                Finished::Audio(bytes) => bytes,
                Finished::Empty => {
                    // Nothing to store, and nothing worth keeping: the file is a WAV header with no
                    // samples behind it, which says no more than the log line already does. Leaving
                    // it is how the recordings volume fills up with one 44-byte file per caller who
                    // hung up on the greeting.
                    if let Err(error) = tokio::fs::remove_file(&path).await {
                        tracing::warn!(%error, %path, "could not remove the empty engine recording");
                    }
                    return Ok(Saved::NoAudio);
                }
            };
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
            self.email.wake();
            if let Err(error) = tokio::fs::remove_file(&path).await {
                tracing::error!(%error, %path, "saved voicemail but could not remove the engine file");
            }
            Ok(Saved::Message {
                duration_ms: duration,
            })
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
        let Ok(Finished::Audio(audio)) = result else {
            panic!("expected the finalised audio");
        };
        assert_eq!(audio, complete);
        tokio::fs::remove_file(path).await.expect("cleanup");
    }

    /// The live shape of the fault this distinction exists for: the media engine finalises a WAV whose
    /// data chunk is empty (44 bytes, header only) and that is what is on the volume. It is a complete
    /// file, not a half-written one, so reading it must not be reported as unreadable storage.
    #[tokio::test]
    async fn a_finalised_wav_with_no_samples_reads_as_empty_rather_than_as_a_failure() {
        let path = std::env::temp_dir().join(format!(
            "pbx-recording-{}.wav",
            siphon_pbx_core::password::random_hex(8).expect("key")
        ));
        let header = &beep()[..44];
        let mut empty = header.to_vec();
        // The sizes the engine patches in when it closes a file it wrote nothing to.
        empty[4..8].copy_from_slice(&36u32.to_le_bytes());
        empty[40..44].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(empty.len(), 44);
        tokio::fs::write(&path, &empty).await.expect("empty wav");
        assert!(matches!(completed_audio(&path).await, Ok(Finished::Empty)));
        tokio::fs::remove_file(path).await.expect("cleanup");
    }

    /// A sliver of audio under a millisecond long is no message either, and the store refuses a
    /// zero-length one, so it must not become a failed insert.
    #[tokio::test]
    async fn a_recording_too_short_to_measure_reads_as_empty() {
        let path = std::env::temp_dir().join(format!(
            "pbx-recording-{}.wav",
            siphon_pbx_core::password::random_hex(8).expect("key")
        ));
        // Four 8 kHz frames: 0.5 ms, which rounds down to nothing.
        let mut sliver = beep()[..44].to_vec();
        sliver[4..8].copy_from_slice(&44u32.to_le_bytes());
        sliver[40..44].copy_from_slice(&8u32.to_le_bytes());
        sliver.extend_from_slice(&[1, 0, 2, 0, 3, 0, 4, 0]);
        tokio::fs::write(&path, &sliver).await.expect("sliver wav");
        assert!(matches!(completed_audio(&path).await, Ok(Finished::Empty)));
        tokio::fs::remove_file(path).await.expect("cleanup");
    }
}
