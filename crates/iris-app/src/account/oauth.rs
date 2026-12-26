//! Browser authorization using PKCE S256 and a temporary, loopback-only callback.
//! No provider client secret, access token or Iris session enters the browser URL.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::{Duration, Instant, SystemTime};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::{
    AccountError, AccountJob, Change, Completion, Credentials, GithubGrant, Profile, Provider,
    Step, valid_id,
};
use AccountError::{Cancelled, Denied, Timeout, Unavailable};

#[derive(Deserialize)]
struct Authorization {
    state: String,
    url: String,
}

impl Authorization {
    fn validate(&self, provider: Provider, challenge: &str) -> Result<(), AccountError> {
        let url = Url::parse(&self.url).map_err(|_| Unavailable)?;
        let expected = match provider {
            Provider::Google => "https://accounts.google.com/o/oauth2/v2/auth",
            Provider::Github => "https://github.com/login/oauth/authorize",
        };
        if !valid_id(&self.state)
            || url.fragment().is_some()
            || !self.url.starts_with(&format!("{expected}?"))
            || url.as_str() != self.url
        {
            return Err(Unavailable);
        }
        for (key, expected) in [
            ("state", &*self.state),
            ("code_challenge", challenge),
            ("code_challenge_method", "S256"),
        ] {
            let mut values = url.query_pairs().filter(|(name, _)| name == key);
            if !values.next().is_some_and(|(_, value)| value == expected) || values.next().is_some()
            {
                return Err(Unavailable);
            }
        }
        Ok(())
    }
}

pub struct BrowserLogin {
    job: AccountJob,
    provider: Provider,
    auth: Authorization,
    listener: TcpListener,
    verifier: String,
    deadline: Instant,
}

impl AccountJob {
    pub(super) fn start_login(self, provider: Provider) -> Result<Step, AccountError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| Unavailable)?;
        listener.set_nonblocking(true).map_err(|_| Unavailable)?;
        let port = listener.local_addr().map_err(|_| Unavailable)?.port();
        let mut random = [0; 32];
        SystemRandom::new()
            .fill(&mut random)
            .map_err(|_| Unavailable)?;
        let verifier = URL_SAFE_NO_PAD.encode(random);
        let challenge =
            URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, verifier.as_bytes()));
        let name = match provider {
            Provider::Github => "github",
            Provider::Google => "google",
        };
        let deadline = Instant::now() + Duration::from_secs(300);
        let auth: Authorization = match self.request(
            "/v1/auth/start",
            json!({
                "provider": name, "port": port, "challenge": challenge
            }),
        ) {
            Ok(auth) => auth,
            Err(error) => return self.complete(Err(error)).map(Step::Done),
        };
        auth.validate(provider, &challenge)?;
        Ok(Step::Browser(Box::new(BrowserLogin {
            job: self,
            provider,
            auth,
            listener,
            verifier,
            deadline,
        })))
    }
}

impl BrowserLogin {
    pub fn url(&self) -> Option<&str> {
        (!self.job.cancel.is_cancelled()).then_some(self.auth.url.as_str())
    }

    /// Yield the executor between accepts. A partial browser request can only
    /// occupy a worker briefly and is interrupted on cancellation.
    pub async fn wait<F: Future<Output = ()>>(
        self,
        delay: impl Fn(Duration) -> F,
    ) -> Result<Grant, AccountError> {
        let host = self
            .listener
            .local_addr()
            .map_err(|_| Unavailable)?
            .to_string();
        while !self.job.cancel.is_cancelled() {
            if Instant::now() >= self.deadline {
                return Err(Timeout);
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _registration = self.job.cancel.register(&stream).map_err(|_| Cancelled)?;
                    if let Some(reply) = receive(&mut stream, &host, &self.auth.state) {
                        return Ok(Grant {
                            job: self.job,
                            provider: self.provider,
                            state: self.auth.state,
                            verifier: self.verifier,
                            code: reply?,
                        });
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => (),
                Err(_) => return Err(Unavailable),
            }
            delay(Duration::from_millis(120)).await;
        }
        Err(Cancelled)
    }
}

fn receive(
    socket: &mut TcpStream,
    host: &str,
    state: &str,
) -> Option<Result<String, AccountError>> {
    socket.set_nonblocking(false).ok()?;
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut buffer = [0; 16384];
    let mut n = 0;
    while !buffer[..n].ends_with(b"\r\n\r\n") {
        socket
            .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
            .ok()?;
        let count = socket.read(&mut buffer[n..]).ok()?;
        if count == 0 {
            return None;
        }
        n += count;
    }
    let result = parse(&buffer[..n], host, state)?;
    let _ = socket.set_write_timeout(Some(Duration::from_millis(300)));
    let _ = socket.write_all(concat!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\n",
        "Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'\r\n",
        "Connection: close\r\n\r\n请返回 Iris 查看授权结果。\nReturn to Iris to check the result."
    ).as_bytes());
    Some(result)
}

fn parse(bytes: &[u8], host: &str, state: &str) -> Option<Result<String, AccountError>> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    if request.parse(bytes).ok()? != httparse::Status::Complete(bytes.len())
        || request.method != Some("GET")
        || request.version != Some(1)
    {
        return None;
    }
    let mut hosts = request
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"));
    if hosts.next()?.value != host.as_bytes() || hosts.next().is_some() {
        return None;
    }
    let query = request.path?.strip_prefix("/callback?")?;
    let mut found_state = false;
    let mut result = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match &*key {
            "state" if !found_state && value == state => found_state = true,
            "error" if result.is_none() && value == "denied" => result = Some(Err(Denied)),
            "code"
                if result.is_none()
                    && !value.is_empty()
                    && value.len() <= 2048
                    && value.bytes().all(|b| b.is_ascii_graphic()) =>
            {
                result = Some(Ok(value.into_owned()))
            }
            _ => return None,
        }
    }
    found_state.then_some(result?)
}

pub struct Grant {
    pub(super) job: AccountJob,
    provider: Provider,
    state: String,
    verifier: String,
    code: String,
}

#[derive(Deserialize)]
struct Exchange {
    #[serde(flatten)]
    profile: Profile,
    session: String,
    github_token: Option<String>,
    github_expires_in: Option<u64>,
}

impl Grant {
    pub fn exchange(self) -> Result<Completion, AccountError> {
        let job = self.job;
        if job.cancel.is_cancelled() {
            return Err(Cancelled);
        }
        // Count the request itself against the token lifetime.
        let started = SystemTime::now();
        let reply: Exchange = match job.request(
            "/v1/auth/exchange",
            json!({
                "state": self.state, "code": self.code, "verifier": self.verifier,
            }),
        ) {
            Ok(reply) => reply,
            Err(error) => return job.complete(Err(error)),
        };
        if !reply.profile.valid()
            || job
                .credentials
                .as_ref()
                .is_some_and(|c| c.session != reply.session)
            || (self.provider == Provider::Github && reply.profile.github.is_none())
            || (self.provider == Provider::Google && reply.profile.google.is_none())
        {
            return Err(Unavailable);
        }
        let github = match (self.provider, reply.github_token, reply.github_expires_in) {
            (Provider::Github, Some(token), Some(seconds @ 1..=28_800)) => Some(GithubGrant {
                token,
                expires_at: started + Duration::from_secs(seconds),
            }),
            (Provider::Google, None, None) => job
                .credentials
                .as_ref()
                .and_then(Credentials::active_github)
                .cloned(),
            _ => return Err(Unavailable),
        };
        let credentials = Credentials {
            session: reply.session,
            github,
        };
        if !credentials.valid() {
            return Err(Unavailable);
        }
        job.save(Some(&credentials))?;
        Ok(Completion(Change::SignedIn(reply.profile, credentials)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callback_requires_exact_state_host_path_and_one_result() {
        let read = |path: &str, host: &str| {
            let req =
                format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nSec-Fetch-Mode: navigate\r\n\r\n");
            parse(req.as_bytes(), "127.0.0.1:4040", "random")
        };
        let host = "127.0.0.1:4040";
        let good = "/callback?state=random&code=a%2Fb";
        assert_eq!(read(good, host), Some(Ok("a/b".into())));
        assert_eq!(
            read("/callback?state=random&error=denied", host),
            Some(Err(Denied))
        );
        assert_eq!(read(good, "localhost:4040"), None);
        for path in [
            "/other?state=random&code=a",
            "/callback?code=a",
            "/callback?state=wrong&code=a",
            "/callback?state=random&state=random&code=a",
            "/callback?state=random&error=denied&code=a",
            "/callback?state=random&code=%0a",
        ] {
            assert_eq!(read(path, host), None);
        }
    }
}
