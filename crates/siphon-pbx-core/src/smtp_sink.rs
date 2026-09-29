//! A minimal SMTP server for tests: it speaks just enough ESMTP (EHLO, AUTH PLAIN, MAIL, RCPT, DATA,
//! RSET, NOOP, QUIT) to take a message, and records what it was told so a test can assert on it.
//!
//! It is written here, by hand, rather than taken from the mail library the transport is built on, so a
//! test that checks what arrived does not share that library's view of the protocol. Its MIME reading is
//! the same: enough to find a header, the text and an attachment in what was delivered, with its own
//! base64 decoder, so a message the library encoded wrongly fails here instead of decoding the way it was
//! encoded.
//!
//! Compiled for this crate's own tests and with the `postgres-tests` feature, never into the server.

// Test support: a failure here is the test failing.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// How the sink behaves.
#[derive(Debug, Clone, Copy, Default)]
pub struct SinkBehaviour {
    /// Answer every AUTH with 535, as a server does to a wrong password.
    pub refuse_authentication: bool,
    /// Accept the connection and never say anything, as a firewall that drops rather than refuses does
    /// once the handshake is through.
    pub silent: bool,
    /// Answer this many recipients, counted across every connection, with 451, as a server that is
    /// briefly unable to take mail does; every one after them is accepted.
    pub temporarily_refuse: usize,
}

/// One message the sink accepted.
#[derive(Debug, Clone, Default)]
pub struct Delivery {
    /// The name the client gave in EHLO.
    pub hello: String,
    /// The user name and password an AUTH PLAIN carried, decoded.
    pub authenticated: Option<(String, String)>,
    /// The envelope sender, without its angle brackets.
    pub mail_from: String,
    /// The envelope recipients, without their angle brackets.
    pub recipients: Vec<String>,
    /// The message as it arrived, with dot-stuffing undone.
    pub data: Vec<u8>,
}

/// A running sink. It stops when dropped.
pub struct SmtpSink {
    address: SocketAddr,
    deliveries: Arc<Mutex<Vec<Delivery>>>,
    /// Every command line each connection sent, in order, one list per connection.
    sessions: Arc<Mutex<Vec<Vec<String>>>>,
    task: JoinHandle<()>,
}

impl Drop for SmtpSink {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SmtpSink {
    /// Listen on a free loopback port.
    pub async fn start(behaviour: SinkBehaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind a sink");
        let address = listener.local_addr().expect("the sink's address");
        let deliveries = Arc::new(Mutex::new(Vec::new()));
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let refused = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn({
            let deliveries = Arc::clone(&deliveries);
            let sessions = Arc::clone(&sessions);
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let deliveries = Arc::clone(&deliveries);
                    let sessions = Arc::clone(&sessions);
                    let refused = Arc::clone(&refused);
                    tokio::spawn(async move {
                        let index = {
                            let mut sessions =
                                sessions.lock().unwrap_or_else(PoisonError::into_inner);
                            sessions.push(Vec::new());
                            sessions.len() - 1
                        };
                        serve(stream, behaviour, &deliveries, &sessions, index, &refused).await;
                    });
                }
            }
        });
        Self {
            address,
            deliveries,
            sessions,
            task,
        }
    }

    /// The port it listens on, at 127.0.0.1.
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// Every message accepted so far.
    pub fn deliveries(&self) -> Vec<Delivery> {
        self.deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Every command line each connection has sent so far.
    pub fn sessions(&self) -> Vec<Vec<String>> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

async fn serve(
    stream: TcpStream,
    behaviour: SinkBehaviour,
    deliveries: &Mutex<Vec<Delivery>>,
    sessions: &Mutex<Vec<Vec<String>>>,
    index: usize,
    refused: &AtomicUsize,
) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    if behaviour.silent {
        let mut ignored = String::new();
        while reader
            .read_line(&mut ignored)
            .await
            .is_ok_and(|read| read > 0)
        {}
        return;
    }
    let say = |text: &'static str| text.as_bytes();
    if writer
        .write_all(say("220 sink.test ESMTP\r\n"))
        .await
        .is_err()
    {
        return;
    }
    let mut current = Delivery::default();
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let command = line.trim_end_matches(['\r', '\n']).to_owned();
        sessions.lock().unwrap_or_else(PoisonError::into_inner)[index].push(command.clone());
        let upper = command.to_ascii_uppercase();
        let reply: Vec<u8> = if let Some(name) = upper.strip_prefix("EHLO ") {
            current.hello = command[5..5 + name.len()].to_owned();
            b"250-sink.test\r\n250-AUTH PLAIN\r\n250 8BITMIME\r\n".to_vec()
        } else if upper.starts_with("AUTH PLAIN") {
            let initial = command.get("AUTH PLAIN ".len()..).unwrap_or("").trim();
            let response = if initial.is_empty() {
                if writer.write_all(b"334 \r\n").await.is_err() {
                    return;
                }
                let mut answer = String::new();
                if reader.read_line(&mut answer).await.is_err() {
                    return;
                }
                answer.trim().to_owned()
            } else {
                initial.to_owned()
            };
            if behaviour.refuse_authentication {
                b"535 5.7.8 Authentication credentials invalid\r\n".to_vec()
            } else {
                let decoded = decode_base64(&response).unwrap_or_default();
                let mut fields = decoded.split(|&byte| byte == 0);
                let _authorisation = fields.next();
                let user = String::from_utf8_lossy(fields.next().unwrap_or_default()).into_owned();
                let password =
                    String::from_utf8_lossy(fields.next().unwrap_or_default()).into_owned();
                current.authenticated = Some((user, password));
                b"235 2.7.0 Authentication successful\r\n".to_vec()
            }
        } else if upper.starts_with("MAIL FROM:") {
            current.mail_from = angle_address(&command["MAIL FROM:".len()..]);
            b"250 2.1.0 OK\r\n".to_vec()
        } else if upper.starts_with("RCPT TO:")
            && refused.fetch_add(1, Ordering::SeqCst) < behaviour.temporarily_refuse
        {
            b"451 4.3.0 Try again later\r\n".to_vec()
        } else if upper.starts_with("RCPT TO:") {
            current
                .recipients
                .push(angle_address(&command["RCPT TO:".len()..]));
            b"250 2.1.5 OK\r\n".to_vec()
        } else if upper == "DATA" {
            if writer
                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                .await
                .is_err()
            {
                return;
            }
            let mut data = Vec::new();
            loop {
                let mut raw = Vec::new();
                match reader.read_until(b'\n', &mut raw).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                if raw == b".\r\n" {
                    break;
                }
                // Undo dot-stuffing (RFC 5321 section 4.5.2).
                let unstuffed = raw.strip_prefix(b".").unwrap_or(&raw);
                data.extend_from_slice(unstuffed);
            }
            current.data = data;
            deliveries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(current.clone());
            let hello = std::mem::take(&mut current.hello);
            let authenticated = current.authenticated.take();
            current = Delivery {
                hello,
                authenticated,
                ..Delivery::default()
            };
            b"250 2.0.0 queued\r\n".to_vec()
        } else if upper == "RSET" || upper == "NOOP" {
            b"250 2.0.0 OK\r\n".to_vec()
        } else if upper == "QUIT" {
            let _ = writer.write_all(b"221 2.0.0 Bye\r\n").await;
            return;
        } else {
            b"502 5.5.2 Command not recognised\r\n".to_vec()
        };
        if writer.write_all(&reply).await.is_err() {
            return;
        }
    }
}

/// The address inside `<...>`, parameters after it dropped.
fn angle_address(text: &str) -> String {
    let text = text.trim();
    match (text.find('<'), text.find('>')) {
        (Some(open), Some(close)) if open < close => text[open + 1..close].to_owned(),
        _ => text.split_whitespace().next().unwrap_or("").to_owned(),
    }
}

/// Decode standard base64 (RFC 4648 section 4), ignoring line breaks. `None` on anything else.
pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |byte: u8| -> Option<u32> {
        Some(u32::from(match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    };
    let symbols: Vec<u8> = text
        .bytes()
        .filter(|byte| !matches!(byte, b'\r' | b'\n' | b' ' | b'\t'))
        .collect();
    if !symbols.len().is_multiple_of(4) {
        return None;
    }
    let mut decoded = Vec::with_capacity(symbols.len() / 4 * 3);
    for chunk in symbols.chunks(4) {
        let padding = chunk.iter().rev().take_while(|&&byte| byte == b'=').count();
        if padding > 2 {
            return None;
        }
        let mut group = 0u32;
        for &byte in &chunk[..4 - padding] {
            group = (group << 6) | value(byte)?;
        }
        group <<= 6 * padding;
        let bytes = [(group >> 16) as u8, (group >> 8) as u8, group as u8];
        decoded.extend_from_slice(&bytes[..3 - padding]);
    }
    Some(decoded)
}

/// A delivered message's headers and body, split at the first empty line.
fn split_message(data: &[u8]) -> (String, &[u8]) {
    let text = data;
    let position = text
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(text.len());
    let headers = String::from_utf8_lossy(&text[..position]).into_owned();
    let body = text.get(position + 4..).unwrap_or_default();
    (headers, body)
}

/// The value of header `name` in a block of headers, with folded lines joined (RFC 5322 section 2.2.3).
fn header_in(headers: &str, name: &str) -> Option<String> {
    let mut unfolded: Vec<String> = Vec::new();
    for line in headers.split("\r\n") {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = unfolded.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else {
            unfolded.push(line.to_owned());
        }
    }
    unfolded.iter().find_map(|line| {
        let (field, value) = line.split_once(':')?;
        field
            .trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// A parameter of a header value, such as the `boundary` of a Content-Type, unquoted.
fn parameter(value: &str, name: &str) -> Option<String> {
    value.split(';').skip(1).find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// A top-level header of a delivered message.
pub fn header(data: &[u8], name: &str) -> Option<String> {
    header_in(&split_message(data).0, name)
}

/// A part of a delivered message: its headers and its body, the transfer encoding undone.
#[derive(Debug, Clone)]
pub struct Part {
    pub headers: String,
    pub body: Vec<u8>,
}

impl Part {
    pub fn header(&self, name: &str) -> Option<String> {
        header_in(&self.headers, name)
    }
}

/// Decode quoted-printable (RFC 2045 section 6.7): `=` and two hex digits is a byte, `=` at the end of
/// a line is a soft line break. `None` on an `=` that is neither.
pub fn decode_quoted_printable(body: &[u8]) -> Option<Vec<u8>> {
    let hex = |byte: u8| char::from(byte).to_digit(16);
    let mut decoded = Vec::with_capacity(body.len());
    let mut index = 0;
    while index < body.len() {
        if body[index] != b'=' {
            decoded.push(body[index]);
            index += 1;
            continue;
        }
        match body.get(index + 1..index + 3) {
            Some(b"\r\n") => index += 3,
            Some(&[high, low]) if high != b'\n' => {
                decoded.push(u8::try_from(hex(high)? * 16 + hex(low)?).ok()?);
                index += 3;
            }
            _ if body.get(index + 1) == Some(&b'\n') => index += 2,
            _ => return None,
        }
    }
    Some(decoded)
}

/// Undo a part's Content-Transfer-Encoding: base64 and quoted-printable by the decoders above, 7bit
/// and 8bit as they are.
fn decoded(headers: &str, body: &[u8]) -> Option<Vec<u8>> {
    match header_in(headers, "Content-Transfer-Encoding")
        .map(|value| value.to_ascii_lowercase())
        .as_deref()
    {
        Some("base64") => decode_base64(&String::from_utf8_lossy(body)),
        Some("quoted-printable") => decode_quoted_printable(body),
        None | Some("7bit" | "8bit") => Some(body.to_vec()),
        Some(_) => None,
    }
}

/// The parts of a delivered message: every part of a multipart one, or the message itself as its one
/// part. `None` when a part's encoding will not decode.
pub fn parts(data: &[u8]) -> Option<Vec<Part>> {
    let (headers, body) = split_message(data);
    let content_type = header_in(&headers, "Content-Type").unwrap_or_default();
    let Some(boundary) = parameter(&content_type, "boundary") else {
        return Some(vec![Part {
            body: decoded(&headers, body)?,
            headers,
        }]);
    };
    let delimiter = format!("--{boundary}");
    let body = String::from_utf8_lossy(body).into_owned();
    let mut found = Vec::new();
    for section in body.split(&delimiter).skip(1) {
        if section.starts_with("--") {
            break;
        }
        let section = section.strip_prefix("\r\n").unwrap_or(section);
        let section = section.strip_suffix("\r\n").unwrap_or(section);
        let (part_headers, part_body) = split_message(section.as_bytes());
        found.push(Part {
            body: decoded(&part_headers, part_body)?,
            headers: part_headers,
        });
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_the_rfc_4648_test_vectors() {
        for (encoded, plain) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
        ] {
            assert_eq!(decode_base64(encoded).as_deref(), Some(plain.as_bytes()));
        }
        assert_eq!(
            decode_base64("Zm9v\r\nYmFy").as_deref(),
            Some(&b"foobar"[..])
        );
        assert_eq!(decode_base64("Zm9"), None);
        assert_eq!(decode_base64("Zm9*"), None);
    }

    #[test]
    fn quoted_printable_decodes_escapes_and_soft_line_breaks() {
        assert_eq!(
            decode_quoted_printable(b"caf=C3=A9 is a soft=\r\nbreak").as_deref(),
            Some("café is a softbreak".as_bytes())
        );
        assert_eq!(decode_quoted_printable(b"=ZZ"), None);
    }
}
