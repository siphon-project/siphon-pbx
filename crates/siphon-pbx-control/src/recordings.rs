//! Import what the media engine finalised on the private shared recording volume: a voicemail message as a
//! WAV, a recorded call as an Ogg Opus file.

use siphon_pbx_core::message_waiting::Notifier;
use siphon_pbx_core::voicemail_email::Wake;
use siphon_pbx_core::{Error, TenantId, db::Database, ogg_opus, voicemail, wav};
use siphon_pbx_flow::ids::MailboxId;
use siphon_pbx_flow::validate::MAX_RECORDING_SECS;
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
    /// Where the engine writes a voicemail message, given its key: a WAV.
    fn path(&self, key: &str) -> String;
    /// Where the engine writes one part of a recorded call, given its key: an Ogg Opus file. The engine
    /// writes to exactly the path it is given, so the extension is ours to get right.
    fn call_path(&self, key: &str) -> String;
    /// The directory one accepted SIPREC session is recorded into, given its key: siphon-sip names the files
    /// in it and reports each by its path, which is only ever read when it is directly inside this directory.
    /// Named [`SIPREC_DIRECTORY_PREFIX`] and the key, so the retention sweep knows one when it finds it.
    fn siprec_directory(&self, key: &str) -> String;
    fn save<'a>(&'a self, message: &'a Message) -> SaveFuture<'a>;
    /// Read a finalised engine recording of a call at `path` (from [`Self::call_path`]), waiting for the
    /// engine to close the Ogg stream: the last page carries the end-of-stream flag.
    ///
    /// `Ok(None)` is a complete file with no audio in it: a call that carried none, or a media gate that
    /// refused every packet. It is an answer and not a failure, for the reason [`Saved::NoAudio`] gives,
    /// and the caller decides what it means. An empty or headerless file is not that: it is `Err`.
    ///
    /// Exposed on the trait rather than kept private so that a call's recording ([`crate::media_intent`])
    /// reads an engine file through the same wait a voicemail message does. A second copy of that wait
    /// is a second place for the three-second finalisation window to be got wrong.
    ///
    /// Unlike [`Self::save`] it neither stores nor removes anything: where a call's audio belongs is the
    /// caller's business, and the file is removed only once it is safely somewhere else.
    fn completed_call<'a>(&'a self, path: &'a str) -> CompletedFuture<'a>;
}

/// What every SIPREC session's directory on the recordings volume is named with, before its key.
pub const SIPREC_DIRECTORY_PREFIX: &str = "siprec-";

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

/// The most a part of a recorded call may hold, and still be read into memory.
///
/// The longest part a Record step may ask for ([`MAX_RECORDING_SECS`]), at 64 kbit/s: twice what the
/// engine writes for stereo Ogg Opus when no bitrate is named (16 kbit/s a channel), so a variable-rate
/// stream that runs hot still fits. About 115 MB. The 346 MB `MAX_BYTES` above is sized for an hour of
/// 48 kHz mono PCM, which a call recording no longer is.
const MAX_CALL_BYTES: u64 = MAX_RECORDING_SECS as u64 * 64_000 / 8 + 4096;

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

/// Read the engine's recording of a call once it has closed the Ogg stream.
///
/// The same wait as [`completed_audio`], for the same reason: the engine may still be writing when the
/// caller's BYE arrives. A file whose last page lacks the end-of-stream flag is not finished, so it is read
/// again; one that is still not finished after the window is an error, never a shorter recording. A closed
/// stream with no audio in it is [`Finished::Empty`].
async fn completed_call_audio(path: &std::path::Path) -> Result<Finished, Error> {
    let mut last_error = None;
    for _ in 0..30 {
        if let Ok(file) = tokio::fs::File::open(path).await {
            let mut audio = Vec::new();
            file.take(MAX_CALL_BYTES + 1)
                .read_to_end(&mut audio)
                .await
                .map_err(call_io_error)?;
            if audio.len() as u64 > MAX_CALL_BYTES {
                return Err(call_io_error("recording exceeds the size limit"));
            }
            match ogg_opus::inspect(&audio) {
                Ok(info) if info.duration_ms == 0 => return Ok(Finished::Empty),
                Ok(_) => return Ok(Finished::Audio(audio)),
                Err(error) => last_error = Some(error),
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    match last_error {
        Some(error) => Err(call_io_error(error)),
        None => Err(call_io_error("the engine did not finalise the recording")),
    }
}

fn call_io_error(error: impl std::fmt::Display) -> Error {
    Error::Corrupt {
        what: "call recording",
        reason: error.to_string(),
    }
}

impl Recordings for DatabaseRecordings {
    fn completed_call<'a>(&'a self, path: &'a str) -> CompletedFuture<'a> {
        Box::pin(async move {
            match completed_call_audio(std::path::Path::new(path)).await? {
                Finished::Audio(bytes) => Ok(Some(bytes)),
                Finished::Empty => Ok(None),
            }
        })
    }

    fn call_path(&self, key: &str) -> String {
        self.directory
            .join(format!("{key}.opus"))
            .to_string_lossy()
            .into_owned()
    }

    fn siprec_directory(&self, key: &str) -> String {
        self.directory
            .join(format!("{SIPREC_DIRECTORY_PREFIX}{key}"))
            .to_string_lossy()
            .into_owned()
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

    /// What `ffmpeg` (libopus) wrote: a stereo Ogg Opus file of 1.5 s, closed with the end-of-stream flag.
    const STEREO_OGG_OPUS: &[u8] =
        include_bytes!("../../siphon-pbx-core/tests/fixtures/ogg_opus/stereo_48k.opus");

    fn scratch_path(extension: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "pbx-recording-{}.{extension}",
            siphon_pbx_core::password::random_hex(8).expect("key")
        ))
    }

    #[tokio::test]
    async fn a_call_recording_is_not_imported_until_the_engine_has_closed_the_ogg_stream() {
        let path = scratch_path("opus");
        // The engine is still writing: every page so far, but not the last one, so no end-of-stream flag.
        let unfinished = &STEREO_OGG_OPUS[..STEREO_OGG_OPUS.len() - 100];
        tokio::fs::write(&path, unfinished)
            .await
            .expect("unfinished recording");
        let reading = completed_call_audio(&path);
        let finalise = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            tokio::fs::write(&path, STEREO_OGG_OPUS)
                .await
                .expect("finalise");
        };
        let (result, ()) = tokio::join!(reading, finalise);
        let Ok(Finished::Audio(audio)) = result else {
            panic!("expected the finalised audio");
        };
        assert_eq!(audio, STEREO_OGG_OPUS);
        tokio::fs::remove_file(path).await.expect("cleanup");
    }

    /// The control for the wait above: a file that never gets its last page is an error after the window,
    /// not a shorter recording stored as if it were whole.
    #[tokio::test(start_paused = true)]
    async fn a_call_recording_the_engine_never_closes_is_an_error_and_not_a_shorter_recording() {
        let path = scratch_path("opus");
        let unfinished = &STEREO_OGG_OPUS[..STEREO_OGG_OPUS.len() - 100];
        tokio::fs::write(&path, unfinished)
            .await
            .expect("unfinished recording");
        assert!(completed_call_audio(&path).await.is_err());
        tokio::fs::remove_file(path).await.expect("cleanup");
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_or_headerless_call_recording_is_refused() {
        let path = scratch_path("opus");
        tokio::fs::write(&path, b"").await.expect("empty file");
        assert!(completed_call_audio(&path).await.is_err(), "an empty file");
        tokio::fs::write(&path, b"RIFF....WAVEfmt ")
            .await
            .expect("a wav");
        assert!(
            completed_call_audio(&path).await.is_err(),
            "a WAV is not what a call recording is any more"
        );
        // And the control: the same path, holding a finished stream, is accepted.
        tokio::fs::write(&path, STEREO_OGG_OPUS)
            .await
            .expect("a finished stream");
        assert!(matches!(
            completed_call_audio(&path).await,
            Ok(Finished::Audio(_))
        ));
        tokio::fs::remove_file(path).await.expect("cleanup");
    }

    /// A closed stream with no audio in it (the two header pages and an empty end-of-stream page) is the
    /// empty answer, as a WAV with no samples is.
    #[tokio::test]
    async fn a_closed_ogg_stream_with_no_audio_reads_as_empty() {
        let path = scratch_path("opus");
        // The pages of `stereo_48k.opus` up to the end of its second one, then an empty EOS page. Built
        // by cutting the independent file where its audio starts, so the head and tags are real.
        let mut stream = STEREO_OGG_OPUS.to_vec();
        let first = page_length(&stream);
        let second = page_length(&stream[first..]);
        stream.truncate(first + second);
        stream.extend_from_slice(&end_of_stream_page(stream_serial(&stream), 2));
        tokio::fs::write(&path, &stream)
            .await
            .expect("empty stream");
        assert!(matches!(
            completed_call_audio(&path).await,
            Ok(Finished::Empty)
        ));
        tokio::fs::remove_file(path).await.expect("cleanup");
    }

    fn page_length(bytes: &[u8]) -> usize {
        let segments = usize::from(bytes[26]);
        27 + segments
            + bytes[27..27 + segments]
                .iter()
                .map(|s| usize::from(*s))
                .sum::<usize>()
    }

    fn stream_serial(bytes: &[u8]) -> u32 {
        u32::from_le_bytes(bytes[14..18].try_into().expect("serial"))
    }

    /// An empty end-of-stream page with granule position 0 and a correct CRC (RFC 3533 section 6).
    fn end_of_stream_page(serial: u32, sequence: u32) -> Vec<u8> {
        let mut page = b"OggS".to_vec();
        page.extend_from_slice(&[0, 4]);
        page.extend_from_slice(&0i64.to_le_bytes());
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&sequence.to_le_bytes());
        page.extend_from_slice(&[0, 0, 0, 0, 0]);
        let mut checksum = 0u32;
        for byte in &page {
            checksum ^= u32::from(*byte) << 24;
            for _ in 0..8 {
                checksum = if checksum & 0x8000_0000 != 0 {
                    (checksum << 1) ^ 0x04c1_1db7
                } else {
                    checksum << 1
                };
            }
        }
        page[22..26].copy_from_slice(&checksum.to_le_bytes());
        page
    }
}
