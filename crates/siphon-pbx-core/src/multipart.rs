//! An in-memory `multipart/form-data` body encoder (RFC 7578, with RFC 2046's boundary rules).
//!
//! Pure: the caller supplies the random bytes the boundary is made from, so a test can fix them. Its output is
//! checked against Python's `email` parser, which shares none of its code.

/// One field of the form.
pub struct Part {
    /// The form field's name.
    pub name: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// An encoded form: the `Content-Type` header value to send and the body.
pub struct Encoded {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Why a form could not be encoded.
#[derive(Debug, PartialEq, Eq)]
pub enum MultipartError {
    InvalidName,
    InvalidFilename,
    InvalidContentType,
    NoParts,
    BoundaryExhausted,
    /// The operating system's random number generator failed.
    RandomUnavailable,
}

impl std::fmt::Display for MultipartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidName => "part name is empty or contains a control character",
            Self::InvalidFilename => "filename contains a control character",
            Self::InvalidContentType => {
                "content type must contain exactly one slash and no control characters"
            }
            Self::NoParts => "at least one part is required",
            Self::BoundaryExhausted => "all 16 boundary candidates collided with part bodies",
            Self::RandomUnavailable => "no random bytes were available for the boundary",
        })
    }
}

impl std::error::Error for MultipartError {}

/// Encodes validated parts, trying at most 16 boundary candidates.
/// Errors returned by the seed provider are propagated immediately.
///
/// `boundary_seed` fills its slice with random bytes; [`encode_with_system_random`] is the one to use outside
/// a test.
pub fn encode(
    parts: &[Part],
    boundary_seed: &mut dyn FnMut(&mut [u8]) -> Result<(), MultipartError>,
) -> Result<Encoded, MultipartError> {
    if parts.is_empty() {
        return Err(MultipartError::NoParts);
    }
    for part in parts {
        if part.name.is_empty() || part.name.chars().any(char::is_control) {
            return Err(MultipartError::InvalidName);
        }
        if let Some(filename) = &part.filename
            && filename.chars().any(char::is_control)
        {
            return Err(MultipartError::InvalidFilename);
        }
        if part.content_type.is_empty()
            || part.content_type.chars().any(char::is_control)
            || part
                .content_type
                .chars()
                .filter(|character| *character == '/')
                .count()
                != 1
        {
            return Err(MultipartError::InvalidContentType);
        }
    }

    for _ in 0..16 {
        let mut random_bytes = [0; 16];
        boundary_seed(&mut random_bytes)?;
        let mut boundary = String::from("siphon-");
        for byte in random_bytes {
            for digit in [byte >> 4, byte & 15] {
                boundary.push(char::from(match digit {
                    0..=9 => b'0' + digit,
                    _ => b'a' + (digit - 10),
                }));
            }
        }
        let delimiter = format!("--{boundary}");
        // Search everywhere, including at the start and after a body's CRLF.
        // Neither CR nor LF occurs in the delimiter, so prepending/appending
        // framing CRLF cannot create an additional match across a body edge.
        if parts.iter().any(|part| {
            part.body
                .windows(delimiter.len())
                .any(|window| window == delimiter.as_bytes())
        }) {
            continue;
        }

        let size: usize = parts.iter().map(|part| part.body.len() + 256).sum();
        let mut body = Vec::with_capacity(size);
        for part in parts {
            body.extend_from_slice(delimiter.as_bytes());
            body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
            body.extend_from_slice(part.name.replace('"', "%22").as_bytes());
            body.push(b'"');
            if let Some(filename) = &part.filename {
                body.extend_from_slice(b"; filename=\"");
                body.extend_from_slice(filename.replace('"', "%22").as_bytes());
                body.push(b'"');
            }
            body.extend_from_slice(b"\r\nContent-Type: ");
            body.extend_from_slice(part.content_type.as_bytes());
            body.extend_from_slice(b"\r\n\r\n");
            body.extend_from_slice(&part.body);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(delimiter.as_bytes());
        body.extend_from_slice(b"--\r\n");
        return Ok(Encoded {
            content_type: format!("multipart/form-data; boundary={boundary}"),
            body,
        });
    }
    Err(MultipartError::BoundaryExhausted)
}

/// [`encode`] with the boundary drawn from the operating system's random number generator.
pub fn encode_with_system_random(parts: &[Part]) -> Result<Encoded, MultipartError> {
    encode(parts, &mut |bytes| {
        crate::password::fill_random(bytes).map_err(|_| MultipartError::RandomUnavailable)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part() -> Part {
        Part {
            name: "field".into(),
            filename: None,
            content_type: "text/plain".into(),
            body: b"hello".to_vec(),
        }
    }

    fn fixed_seed(bytes: &mut [u8]) -> Result<(), MultipartError> {
        for (byte, value) in bytes.iter_mut().zip(0u8..) {
            *byte = value;
        }
        Ok(())
    }

    #[test]
    fn exact_layout() {
        let mut file = part();
        file.name = "upload".into();
        file.filename = Some("test.txt".into());
        file.body.clear();
        let encoded = encode(&[part(), file], &mut fixed_seed).unwrap();
        assert_eq!(
            encoded.content_type,
            "multipart/form-data; boundary=siphon-000102030405060708090a0b0c0d0e0f"
        );
        assert_eq!(
            encoded.body,
            concat!(
                "--siphon-000102030405060708090a0b0c0d0e0f\r\n",
                "Content-Disposition: form-data; name=\"field\"\r\n",
                "Content-Type: text/plain\r\n\r\nhello\r\n",
                "--siphon-000102030405060708090a0b0c0d0e0f\r\n",
                "Content-Disposition: form-data; name=\"upload\"; filename=\"test.txt\"\r\n",
                "Content-Type: text/plain\r\n\r\n\r\n",
                "--siphon-000102030405060708090a0b0c0d0e0f--\r\n",
            )
            .as_bytes()
        );
    }

    #[test]
    fn retries_collisions_everywhere() {
        for prefix in ["", "embedded", "\r\n"] {
            let mut colliding = part();
            colliding.body =
                format!("{prefix}--siphon-00000000000000000000000000000000").into_bytes();
            let mut calls = 0;
            let encoded = encode(&[part(), colliding], &mut |bytes| {
                bytes.fill(calls);
                calls += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(calls, 2);
            assert_eq!(
                encoded.content_type,
                "multipart/form-data; boundary=siphon-01010101010101010101010101010101"
            );
        }
    }

    #[test]
    fn exhausts_exactly_sixteen_candidates() {
        let mut colliding = part();
        colliding.body = b"--siphon-00000000000000000000000000000000".to_vec();
        let mut calls = 0;
        let result = encode(&[colliding], &mut |bytes| {
            bytes.fill(0);
            calls += 1;
            Ok(())
        });
        assert_eq!(result.err(), Some(MultipartError::BoundaryExhausted));
        assert_eq!(calls, 16);
    }

    #[test]
    fn rejects_header_injection_and_controls_before_seeding() {
        for control in [
            "\r\nInjected: yes",
            "\r",
            "\n",
            "\0",
            "\t",
            "\u{7f}",
            "\u{85}",
        ] {
            for field in 0..3 {
                let mut invalid = part();
                let expected = match field {
                    0 => {
                        invalid.name.push_str(control);
                        MultipartError::InvalidName
                    }
                    1 => {
                        invalid.filename = Some(format!("file{control}"));
                        MultipartError::InvalidFilename
                    }
                    _ => {
                        invalid.content_type.push_str(control);
                        MultipartError::InvalidContentType
                    }
                };
                assert_eq!(
                    encode(&[invalid], &mut |_| panic!("must validate first")).err(),
                    Some(expected)
                );
            }
        }
    }

    #[test]
    fn rejects_empty_parts_names_and_invalid_content_types() {
        assert_eq!(
            encode(&[], &mut fixed_seed).err(),
            Some(MultipartError::NoParts)
        );
        let mut invalid = part();
        invalid.name.clear();
        assert_eq!(
            encode(&[invalid], &mut fixed_seed).err(),
            Some(MultipartError::InvalidName)
        );
        for content_type in ["", "text", "text/plain/extra"] {
            let mut invalid = part();
            invalid.content_type = content_type.into();
            assert_eq!(
                encode(&[invalid], &mut fixed_seed).err(),
                Some(MultipartError::InvalidContentType)
            );
        }
    }

    #[test]
    fn escapes_quotes_and_preserves_backslashes() {
        let mut quoted = part();
        quoted.name = "a\"b\\c".into();
        quoted.filename = Some("d\"e\\f".into());
        let encoded = encode(&[quoted], &mut fixed_seed).unwrap();
        let text = String::from_utf8(encoded.body).unwrap();
        assert!(text.contains("name=\"a%22b\\c\"; filename=\"d%22e\\f\"\r\n"));
    }

    #[test]
    fn preserves_binary_body() {
        let mut binary = part();
        binary.content_type = "application/octet-stream".into();
        binary.body = (0..=255).collect();
        let encoded = encode(&[binary], &mut fixed_seed).unwrap();
        let mut expected = concat!(
            "--siphon-000102030405060708090a0b0c0d0e0f\r\n",
            "Content-Disposition: form-data; name=\"field\"\r\n",
            "Content-Type: application/octet-stream\r\n\r\n",
        )
        .as_bytes()
        .to_vec();
        expected.extend(0..=255);
        expected.extend_from_slice(b"\r\n--siphon-000102030405060708090a0b0c0d0e0f--\r\n");
        assert_eq!(encoded.body, expected);
    }

    #[test]
    fn propagates_seed_errors_immediately() {
        let mut calls = 0;
        let result = encode(&[part()], &mut |_| {
            calls += 1;
            Err(MultipartError::InvalidName)
        });
        assert_eq!(result.err(), Some(MultipartError::InvalidName));
        assert_eq!(calls, 1);
    }

    /// Python's `email` parser, which shares nothing with this encoder, reads back every field's name,
    /// filename, type and exact bytes, binary included. A round trip through our own decoder would pass
    /// on a bug both sides share; this cannot.
    #[test]
    fn an_independent_parser_reads_back_every_field_and_its_exact_bytes() {
        let metadata = Part {
            name: "metadata".into(),
            filename: None,
            content_type: "application/json".into(),
            body: br#"{"a":1}"#.to_vec(),
        };
        let audio = Part {
            name: "audio_1".into(),
            filename: Some("0a1b.opus".into()),
            content_type: "audio/ogg".into(),
            // Every byte value, CRLF runs, and something that looks like a delimiter without being ours.
            body: (0..=255u8)
                .chain(*b"\r\n--siphon-not-this-one\r\n\r\n")
                .collect(),
        };
        let encoded = encode_with_system_random(&[metadata, audio]).expect("encodes");
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-multipart-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("scratch directory");
        let message = directory.join("message.bin");
        let mut file = format!("Content-Type: {}\r\n\r\n", encoded.content_type).into_bytes();
        file.extend_from_slice(&encoded.body);
        std::fs::write(&message, file).expect("write");
        let script = r#"
import sys, email.parser, email.policy
message = email.parser.BytesParser(policy=email.policy.HTTP).parsebytes(open(sys.argv[1], "rb").read())
assert message.is_multipart() and not message.defects, message.defects
parts = list(message.iter_parts())
assert [p.get_param("name", header="content-disposition") for p in parts] == ["metadata", "audio_1"]
assert parts[0].get_content_type() == "application/json"
assert parts[0].get_payload(decode=True) == b'{"a":1}'
assert parts[1].get_content_type() == "audio/ogg"
assert parts[1].get_filename() == "0a1b.opus"
assert parts[1].get_payload(decode=True) == bytes(range(256)) + b"\r\n--siphon-not-this-one\r\n\r\n"
print("parsed", len(parts))
"#;
        let output = std::process::Command::new("python3")
            .args(["-I", "-c", script])
            .arg(&message)
            .output()
            .expect("python3 runs");
        let _ = std::fs::remove_dir_all(&directory);
        assert!(
            output.status.success(),
            "python3 refused our multipart body: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "parsed 2");
    }
}
