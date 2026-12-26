//! The distributor pins one origin at build time. A profile, plugin or redirected
//! response must never be able to select the recipient of a session or report.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use iris_base::net::http_client::{NetworkScope, Request, open_stream_once, read_bounded};
use iris_base::rt::CancelToken;
use url::Url;

#[derive(Clone)]
pub(crate) struct Service(Url);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    Unavailable,
    Unauthorized,
    Conflict,
}

impl Service {
    pub fn configured() -> Option<Self> {
        Self::new(option_env!("IRIS_SERVICE_ORIGIN")?)
    }

    pub(crate) fn new(origin: &str) -> Option<Self> {
        let url = Url::parse(origin).ok()?;
        if url.scheme() != "https"
            && !(cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1"))
        {
            return None;
        }
        (origin == url.origin().ascii_serialization()).then_some(Self(url))
    }

    pub fn origin(&self) -> String {
        self.0.origin().ascii_serialization()
    }

    pub fn post(
        &self,
        path: &str,
        session: Option<&str>,
        body: &[u8],
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, Error> {
        let mut url = self.0.clone();
        url.set_path(path);
        let mut headers = BTreeMap::from([("Content-Type".into(), "application/json".into())]);
        if let Some(session) = session {
            headers.insert("Authorization".into(), format!("Bearer {session}"));
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut response = open_stream_once(
            Request {
                method: "POST",
                url,
                headers: &headers,
                body: Some(body),
                range: None,
            },
            &NetworkScope::new(self.0.clone()),
            cancel,
            deadline,
        )
        .map_err(|_| Error::Unavailable)?;
        match response.status {
            200 => read_bounded(&mut response, 16 * 1024, false, cancel, deadline)
                .map_err(|_| Error::Unavailable),
            401 => Err(Error::Unauthorized),
            409 => Err(Error::Conflict),
            _ => Err(Error::Unavailable),
        }
    }
}

/// Each devtools test gets a separate loopback fixture and in-memory sessions.
#[cfg(all(test, feature = "devtools"))]
pub(crate) fn test_service() -> (Service, impl Drop) {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    struct Fixture(Child);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let mut fixture = Fixture(
        Command::new(if cfg!(windows) { "python" } else { "python3" })
            .arg("-B")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/tests/account_fixture.py"
            ))
            .stdout(Stdio::piped())
            .spawn()
            .expect("Python 3 is required for desktop service tests"),
    );
    let origin = BufReader::new(fixture.0.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    let service = Service::new(&origin).unwrap();
    (service, fixture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_requires_a_canonical_https_origin() {
        assert!(Service::new("https://iris.example:8443").is_some());
        for invalid in [
            "",
            "http://iris.example",
            "https://u@iris.example",
            "https://iris.example/path",
            "https://iris.example?redirect",
            "https://iris.example#x",
        ] {
            assert!(Service::new(invalid).is_none());
        }
    }
}
