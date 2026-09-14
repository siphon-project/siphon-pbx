//! `siphon-pbx probe [--wait <secs>] <url>...`: wait until every URL answers 200.
//!
//! A compose stack waits on services whose images have no shell to run a health check with (the
//! media engine's is distroless), so this image does the asking. Plain HTTP/1.1 to an IP address and
//! port: the probe resolves no names and speaks no TLS, which is all a check across a container
//! network needs.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

/// How long `probe` waits when not told.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(60);
const ATTEMPT_EVERY: Duration = Duration::from_millis(500);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);

/// The address and path of an `http://<ip>:<port>/<path>` URL.
pub fn target(url: &str) -> Result<(SocketAddr, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("{url} is not an http:// URL"))?;
    let (authority, path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, "/"),
    };
    let address = authority.parse::<SocketAddr>().map_err(|_| {
        format!("{url} must name an IP address and a port; the probe resolves no names")
    })?;
    Ok((address, path.to_owned()))
}

/// Whether `address` answers a GET for `path` with 200.
pub fn answers_ok(address: SocketAddr, path: &str) -> bool {
    let attempt = || -> std::io::Result<bool> {
        let mut stream = TcpStream::connect_timeout(&address, ATTEMPT_TIMEOUT)?;
        stream.set_read_timeout(Some(ATTEMPT_TIMEOUT))?;
        stream.set_write_timeout(Some(ATTEMPT_TIMEOUT))?;
        // One write, so the request leaves as one segment: a server that answers after its first read
        // would otherwise close with the rest of the request unread, and the reset that follows can
        // reach this side before the answer does.
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes())?;
        let mut head = [0u8; 16];
        let mut read = 0;
        while read < head.len() {
            let count = stream.read(&mut head[read..])?;
            if count == 0 {
                break;
            }
            read += count;
        }
        let status = String::from_utf8_lossy(&head[..read]);
        Ok(status.starts_with("HTTP/1.1 200") || status.starts_with("HTTP/1.0 200"))
    };
    attempt().unwrap_or(false)
}

/// Wait until every URL answers 200, or `wait` has passed.
pub fn wait(urls: &[String], wait: Duration) -> Result<(), String> {
    if urls.is_empty() {
        return Err("name at least one URL to wait for".to_owned());
    }
    let targets = urls
        .iter()
        .map(|url| target(url))
        .collect::<Result<Vec<_>, _>>()?;
    let deadline = Instant::now() + wait;
    loop {
        let waiting: Vec<&str> = targets
            .iter()
            .zip(urls)
            .filter(|((address, path), _)| !answers_ok(*address, path))
            .map(|(_, url)| url.as_str())
            .collect();
        if waiting.is_empty() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "not answering 200 after {} s: {}",
                wait.as_secs(),
                waiting.join(", ")
            ));
        }
        std::thread::sleep(ATTEMPT_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A listener that answers every request with `status_line` until the test ends.
    fn serving(status_line: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|error| panic!("cannot bind a test listener: {error}"));
        let address = listener
            .local_addr()
            .unwrap_or_else(|error| panic!("the test listener has no address: {error}"));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                // A failed accept loses one connection, not the listener: keep serving.
                let Ok(mut stream) = stream else { continue };
                // Read the whole request before answering. Closing with part of it unread makes the
                // kernel reset the connection, and the reset can beat the answer to the client.
                let mut request = Vec::new();
                let mut chunk = [0u8; 512];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => request.extend_from_slice(&chunk[..count]),
                    }
                }
                let answer = format!("{status_line}\r\nContent-Length: 0\r\n\r\n");
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        address
    }

    #[test]
    fn a_target_is_an_http_url_with_an_ip_address_and_a_port() {
        assert_eq!(
            target("http://127.0.0.1:9091/readyz"),
            Ok((
                "127.0.0.1:9091".parse().expect("address"),
                "/readyz".to_owned()
            ))
        );
        assert_eq!(
            target("http://127.0.0.1:8888"),
            Ok(("127.0.0.1:8888".parse().expect("address"), "/".to_owned()))
        );
        for refused in [
            "https://127.0.0.1:9091/readyz",
            "http://siphon-sip:8888/metrics",
            "http://127.0.0.1/metrics",
            "127.0.0.1:9091/readyz",
        ] {
            assert!(target(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn only_a_200_counts_as_answering() {
        assert!(answers_ok(serving("HTTP/1.1 200 OK"), "/readyz"));
        assert!(!answers_ok(
            serving("HTTP/1.1 503 Service Unavailable"),
            "/readyz"
        ));
        let closed = TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port");
        assert!(!answers_ok(closed, "/readyz"), "nothing listens there now");
    }

    #[test]
    fn waiting_ends_as_soon_as_everything_answers() {
        let urls = vec![
            format!("http://{}/readyz", serving("HTTP/1.1 200 OK")),
            format!("http://{}/metrics", serving("HTTP/1.0 200 OK")),
        ];
        assert_eq!(wait(&urls, Duration::from_secs(5)), Ok(()));
    }

    #[test]
    fn waiting_gives_up_at_its_deadline_and_names_what_never_answered() {
        let ready = format!("http://{}/readyz", serving("HTTP/1.1 200 OK"));
        let starting = format!(
            "http://{}/readyz",
            serving("HTTP/1.1 503 Service Unavailable")
        );
        let error = wait(
            &[ready.clone(), starting.clone()],
            Duration::from_millis(600),
        )
        .expect_err("one never answers 200");
        assert!(error.contains(&starting), "{error}");
        assert!(!error.contains(&ready), "{error}");
        assert!(wait(&[], Duration::from_secs(1)).is_err());
    }
}
