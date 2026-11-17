//! A prompt whose audio lives at a URL: fetching it.
//!
//! An organisation may point a prompt at an https URL so another system can publish the audio and the
//! PBX picks up each new version. This module is the fetch: one conditional GET, following at most
//! [`MAX_REDIRECTS`] redirects, every hop screened against [`Destinations`] so a typed URL cannot reach
//! a service inside the network. Whether the bytes are a playable WAV is decided where every prompt's
//! audio is, in [`crate::prompts`].
//!
//! The rules, each enforced here rather than left to the caller:
//!
//!   * **https only, on every hop.** A redirect to `http://` is refused, so a credential or the audio
//!     never crosses the network in clear text. A URL carrying a user name or password is refused: a
//!     credential goes in the bearer token, which is sealed, and not in a URL that is shown and logged.
//!   * **The bearer token goes to the origin the admin typed and nowhere else.** A redirect to another
//!     scheme, host or port drops it, as a browser drops `Authorization` on a cross-origin redirect.
//!   * **A URL is never logged or put in an error whole.** Its query string may be a signed URL's
//!     secret, so errors name the host alone.
//!   * **One deadline covers the whole chain**, redirects included, and the body is read through the
//!     prompt ceiling.

use std::time::{Duration, Instant};

use hyper::Uri;

use crate::https::{self, Destinations, HttpError, Limits, Request};
use crate::prompts::MAX_PROMPT_BYTES;

/// The most redirects one fetch follows.
pub const MAX_REDIRECTS: usize = 3;

/// How long one fetch may take in total, redirects included.
pub const FETCH_DEADLINE: Duration = Duration::from_secs(30);

/// The longest URL accepted. A prompt's URL is shown in a table and stored per prompt; nothing a file
/// server publishes needs more.
pub const MAX_URL_LENGTH: usize = 2048;

/// What a server said about the version it sent, sent back on the next fetch so an unchanged file is
/// answered 304 rather than sent again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validators {
    pub entity_tag: Option<String>,
    pub last_modified: Option<String>,
}

impl Validators {
    fn is_empty(&self) -> bool {
        self.entity_tag.is_none() && self.last_modified.is_none()
    }
}

/// What a fetch found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// The server's version is the one already stored.
    NotModified,
    /// A version, with what the server said about it.
    Audio {
        body: Vec<u8>,
        validators: Validators,
    },
}

/// Why a fetch failed. No variant carries the URL whole or the token.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// The URL is not one a prompt may be fetched from.
    #[error("{0}")]
    Url(String),
    /// Reaching the server failed.
    #[error(transparent)]
    Http(#[from] HttpError),
    /// The server answered something other than the file.
    #[error("{host} answered {status} rather than the file")]
    Status { host: String, status: u16 },
    /// The chain of redirects was longer than [`MAX_REDIRECTS`].
    #[error("{host} redirected more than {MAX_REDIRECTS} times")]
    TooManyRedirects { host: String },
    /// A redirect named no place to go.
    #[error("{host} answered a redirect without saying where to")]
    RedirectWithoutLocation { host: String },
    /// The whole chain took longer than [`FETCH_DEADLINE`].
    #[error("{host} did not deliver the file within {}s", FETCH_DEADLINE.as_secs())]
    Timeout { host: String },
}

/// Check that `url` is one a prompt may be fetched from: absolute https with a host, no user name or
/// password, and not over [`MAX_URL_LENGTH`]. Where it points is checked when it is fetched, since a
/// name resolves differently over time.
pub fn check_url(url: &str) -> Result<Uri, FetchError> {
    let url = url.trim();
    if url.len() > MAX_URL_LENGTH {
        return Err(FetchError::Url(format!(
            "a prompt's URL may be at most {MAX_URL_LENGTH} characters"
        )));
    }
    let uri: Uri = url
        .parse()
        .map_err(|_| FetchError::Url("this is not a URL".to_owned()))?;
    if uri.scheme_str() != Some("https") {
        return Err(FetchError::Url(
            "a prompt is fetched over https only: give an https:// address".to_owned(),
        ));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| FetchError::Url("the URL names no host".to_owned()))?;
    if authority.as_str().contains('@') {
        return Err(FetchError::Url(
            "a URL with a user name or password in it is refused: give the credential as a bearer token, which is stored sealed"
                .to_owned(),
        ));
    }
    if authority.host().is_empty() {
        return Err(FetchError::Url("the URL names no host".to_owned()));
    }
    Ok(uri)
}

/// The scheme, host and port a URL's requests go to, for deciding whether a redirect leaves it.
fn origin(uri: &Uri) -> (String, String, u16) {
    (
        uri.scheme_str().unwrap_or("").to_ascii_lowercase(),
        uri.host().unwrap_or("").to_ascii_lowercase(),
        uri.port_u16().unwrap_or(443),
    )
}

/// Where a redirect's `Location` points, resolved against the URL that answered it (RFC 9110 section
/// 10.2.2): absolute, scheme-relative, absolute-path or relative-path.
fn resolve(base: &Uri, location: &str) -> String {
    let location = location.trim();
    if location.contains("://") {
        return location.to_owned();
    }
    let scheme = base.scheme_str().unwrap_or("https");
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{scheme}://{rest}");
    }
    let authority = base.authority().map_or("", |authority| authority.as_str());
    if location.starts_with('/') {
        return format!("{scheme}://{authority}{location}");
    }
    let path = base.path();
    let directory = &path[..path.rfind('/').map_or(0, |index| index + 1)];
    let directory = if directory.is_empty() { "/" } else { directory };
    format!("{scheme}://{authority}{directory}{location}")
}

/// Fetch `url`, sending `validators` so an unchanged file comes back [`Fetched::NotModified`], and
/// `bearer_token` to the URL's own origin.
pub async fn fetch(
    url: &str,
    bearer_token: Option<&str>,
    validators: &Validators,
    destinations: &Destinations,
) -> Result<Fetched, FetchError> {
    let first = check_url(url)?;
    let host = first.host().unwrap_or("").to_owned();
    match tokio::time::timeout(
        FETCH_DEADLINE,
        follow(first, bearer_token, validators, destinations),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => Err(FetchError::Timeout { host }),
    }
}

async fn follow(
    first: Uri,
    bearer_token: Option<&str>,
    validators: &Validators,
    destinations: &Destinations,
) -> Result<Fetched, FetchError> {
    let started = Instant::now();
    let home = origin(&first);
    let mut current = first;
    for _hop in 0..=MAX_REDIRECTS {
        let host = current.host().unwrap_or("").to_owned();
        let mut request = Request::get(&current.to_string())?.screened(destinations);
        if let Some(tag) = &validators.entity_tag {
            request = request.header("if-none-match", tag)?;
        }
        if let Some(date) = &validators.last_modified {
            request = request.header("if-modified-since", date)?;
        }
        if let Some(token) = bearer_token
            && origin(&current) == home
        {
            request = request.secret_header("authorization", &format!("Bearer {token}"))?;
        }
        let limits = Limits {
            deadline: FETCH_DEADLINE.saturating_sub(started.elapsed()),
            max_response_bytes: MAX_PROMPT_BYTES,
        };
        let response = https::send(request, limits).await?;
        match response.status {
            200 => {
                return Ok(Fetched::Audio {
                    validators: Validators {
                        entity_tag: response.header("etag").map(str::to_owned),
                        last_modified: response.header("last-modified").map(str::to_owned),
                    },
                    body: response.body,
                });
            }
            // A 304 is only an answer to a conditional request; to one that sent nothing to compare it
            // says nothing about the file.
            304 if !validators.is_empty() => return Ok(Fetched::NotModified),
            301 | 302 | 303 | 307 | 308 => {
                let location = response
                    .header("location")
                    .ok_or_else(|| FetchError::RedirectWithoutLocation { host: host.clone() })?;
                current = check_url(&resolve(&current, location))?;
            }
            status => return Err(FetchError::Status { host, status }),
        }
    }
    Err(FetchError::TooManyRedirects {
        host: current.host().unwrap_or("").to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_server::{FileServer, Route};

    const TOKEN: &str = "tok_do_not_print_me";

    fn file(body: &[u8], entity_tag: Option<&str>) -> Route {
        Route::File {
            body: body.to_vec(),
            entity_tag: entity_tag.map(str::to_owned),
        }
    }

    fn redirect(location: &str) -> Route {
        Route::Redirect {
            status: 302,
            location: location.to_owned(),
        }
    }

    #[test]
    fn only_an_https_url_with_a_host_and_no_credentials_is_accepted() {
        assert!(check_url("https://files.example.com/prompts/hours.wav").is_ok());
        assert!(check_url("https://192.0.2.7:8443/a.wav?sig=abc").is_ok());
        for refused in [
            "http://files.example.com/a.wav",
            "ftp://files.example.com/a.wav",
            "https://user:secret@files.example.com/a.wav",
            "https://user@files.example.com/a.wav",
            "/a.wav",
            "not a url",
            "",
        ] {
            let error = check_url(refused).expect_err(refused);
            assert!(matches!(error, FetchError::Url(_)), "{refused}: {error}");
            assert!(!error.to_string().contains("secret"), "{error}");
        }
        let long = format!("https://files.example.com/{}", "a".repeat(MAX_URL_LENGTH));
        assert!(matches!(check_url(&long), Err(FetchError::Url(_))));
    }

    #[test]
    fn a_location_resolves_against_the_url_that_answered_it() {
        let base: Uri = "https://files.example.com:8443/prompts/today/hours.wav?v=1"
            .parse()
            .expect("a URL");
        assert_eq!(
            resolve(&base, "https://cdn.example.com/x.wav"),
            "https://cdn.example.com/x.wav"
        );
        assert_eq!(
            resolve(&base, "//cdn.example.com/x.wav"),
            "https://cdn.example.com/x.wav"
        );
        assert_eq!(
            resolve(&base, "/x.wav"),
            "https://files.example.com:8443/x.wav"
        );
        assert_eq!(
            resolve(&base, "tomorrow.wav"),
            "https://files.example.com:8443/prompts/today/tomorrow.wav"
        );
    }

    #[tokio::test]
    async fn a_file_comes_back_with_its_validators_and_an_unchanged_one_is_not_sent_again() {
        let server = FileServer::start().await;
        server.set("/hours.wav", file(b"RIFF-v1", Some("\"v1\"")));
        let fetched = fetch(
            &server.url("/hours.wav"),
            None,
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect("the file");
        let Fetched::Audio { body, validators } = fetched else {
            panic!("expected the file, got {fetched:?}");
        };
        assert_eq!(body, b"RIFF-v1");
        assert_eq!(validators.entity_tag.as_deref(), Some("\"v1\""));
        // Fetched again with what came back: the server answers 304.
        let again = fetch(
            &server.url("/hours.wav"),
            None,
            &validators,
            &FileServer::destinations(),
        )
        .await
        .expect("an answer");
        assert_eq!(again, Fetched::NotModified);
        let requests = server.requests();
        assert_eq!(requests[1].header("if-none-match"), Some("\"v1\""));
        // Positive control for the 304: a new version is sent whole.
        server.set("/hours.wav", file(b"RIFF-v2", Some("\"v2\"")));
        let changed = fetch(
            &server.url("/hours.wav"),
            None,
            &validators,
            &FileServer::destinations(),
        )
        .await
        .expect("the new file");
        assert!(matches!(changed, Fetched::Audio { ref body, .. } if body == b"RIFF-v2"));
    }

    #[tokio::test]
    async fn a_304_to_a_request_that_compared_nothing_is_an_error() {
        let server = FileServer::start().await;
        server.set("/a.wav", Route::Status(304));
        let error = fetch(
            &server.url("/a.wav"),
            None,
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("a 304 with nothing compared");
        assert!(
            matches!(error, FetchError::Status { status: 304, .. }),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_server_error_or_a_missing_file_is_an_error_naming_the_status_not_the_url() {
        let server = FileServer::start().await;
        server.set("/broken.wav", Route::Status(500));
        for path in ["/broken.wav", "/missing.wav?sig=topsecret"] {
            let error = fetch(
                &server.url(path),
                None,
                &Validators::default(),
                &FileServer::destinations(),
            )
            .await
            .expect_err(path);
            assert!(matches!(error, FetchError::Status { .. }), "{error}");
            assert!(!error.to_string().contains("topsecret"), "{error}");
        }
    }

    #[tokio::test]
    async fn three_redirects_are_followed_and_a_fourth_is_refused() {
        let server = FileServer::start().await;
        server.set("/0", redirect("/1"));
        server.set("/1", redirect("2"));
        server.set("/2", redirect(&server.url("/3")));
        server.set("/3", file(b"RIFF", None));
        let fetched = fetch(
            &server.url("/0"),
            None,
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect("three redirects are followed");
        assert!(matches!(fetched, Fetched::Audio { .. }));
        server.set("/3", redirect("/4"));
        server.set("/4", file(b"RIFF", None));
        let error = fetch(
            &server.url("/0"),
            None,
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("a fourth redirect");
        assert!(
            matches!(error, FetchError::TooManyRedirects { .. }),
            "{error}"
        );
        // The fourth redirect's target was never asked for.
        assert!(server.requests().iter().all(|seen| seen.path != "/4"));
    }

    #[tokio::test]
    async fn a_redirect_to_plain_http_or_without_a_location_is_refused() {
        let server = FileServer::start().await;
        server.set("/down", redirect("http://files.example.com/a.wav"));
        server.set("/nowhere", Route::Status(302));
        let error = fetch(
            &server.url("/down"),
            None,
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("a downgrade");
        assert!(matches!(error, FetchError::Url(_)), "{error}");
        let error = fetch(
            &server.url("/nowhere"),
            None,
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("no location");
        assert!(
            matches!(error, FetchError::RedirectWithoutLocation { .. }),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_redirect_into_a_private_network_is_refused_under_the_public_policy() {
        // The first hop's address is checked like every other, so under the public policy even the
        // loopback stub is refused. That is the redirect case too: each hop is screened from scratch.
        let server = FileServer::start().await;
        server.set("/a.wav", file(b"RIFF", None));
        let error = fetch(
            &server.url("/a.wav"),
            None,
            &Validators::default(),
            &Destinations::public(),
        )
        .await
        .expect_err("a loopback address under the public policy");
        assert!(
            matches!(error, FetchError::Http(HttpError::NotPublic { .. })),
            "{error}"
        );
        assert!(server.requests().is_empty());
    }

    #[tokio::test]
    async fn the_bearer_token_goes_to_the_typed_origin_and_is_dropped_when_a_redirect_leaves_it() {
        let origin = FileServer::start().await;
        let elsewhere = FileServer::start().await;
        // Same origin: a redirect within the server keeps the token on both requests.
        origin.set("/same", redirect("/a.wav"));
        origin.set("/a.wav", file(b"RIFF", None));
        fetch(
            &origin.url("/same"),
            Some(TOKEN),
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect("the file");
        let bearer = format!("Bearer {TOKEN}");
        assert!(
            origin
                .requests()
                .iter()
                .all(|seen| seen.header("authorization") == Some(bearer.as_str())),
            "{:?}",
            origin.requests()
        );
        // Another port is another origin: the token stays behind.
        origin.set("/away", redirect(&elsewhere.url("/b.wav")));
        elsewhere.set("/b.wav", file(b"RIFF", None));
        fetch(
            &origin.url("/away"),
            Some(TOKEN),
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect("the file from elsewhere");
        let seen = elsewhere.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].header("authorization"), None);
    }

    #[tokio::test]
    async fn an_error_never_carries_the_token() {
        let server = FileServer::start().await;
        server.set("/a.wav", Route::Status(401));
        let error = fetch(
            &server.url("/a.wav"),
            Some(TOKEN),
            &Validators::default(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("a refusal");
        assert!(!error.to_string().contains(TOKEN), "{error}");
        assert!(!format!("{error:?}").contains(TOKEN), "{error:?}");
    }
}
