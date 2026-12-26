use super::*;

fn run(account: &mut Account, action: Action) {
    let result = account.begin(action).unwrap().run().map(|step| {
        let Step::Done(completion) = step else {
            panic!("unexpected browser request")
        };
        completion
    });
    account.finish(result);
}

#[test]
fn guest_actions_require_a_checked_vault_and_never_implicitly_link() {
    let mut account = Account::new(
        Service::new("https://iris.example").unwrap(),
        CredentialVault::in_memory(),
    );
    assert!(account.begin(Action::Login(Provider::Github)).is_none());
    run(&mut account, Action::Restore);
    assert!(!account.unchecked() && account.profile().is_none());
    assert!(account.begin(Action::Link(Provider::Google)).is_none());
    assert!(account.begin(Action::Discover).is_none());
    assert!(account.begin(Action::AuthorizeGithub).is_none());
    let login = account.begin(Action::Login(Provider::Google)).unwrap();
    assert!(account.begin(Action::Login(Provider::Github)).is_none());
    account.cancel();
    assert!(login.cancel.is_cancelled());
    account.finish(Err(AccountError::Unavailable));
    assert!(account.pending().is_none() && account.error().is_none());
}

#[test]
fn corrupt_or_changed_credentials_are_never_overwritten() {
    let service = Service::new("https://iris.example").unwrap();
    let vault = CredentialVault::in_memory();
    let mut account = Account::new(service.clone(), vault.clone());
    let new = Credentials {
        session: "b".repeat(64),
        github: None,
    };
    run(&mut account, Action::Restore);
    let job = account.begin(Action::Login(Provider::Google)).unwrap();
    for stored in ["bad".to_owned(), serde_json::to_string(&new).unwrap()] {
        vault
            .set_secret("iris:account", &service.origin(), Some(&stored))
            .unwrap();
        assert_eq!(job.save(None), Err(AccountError::Vault));
        assert_eq!(
            vault
                .try_get_secret("iris:account", &service.origin())
                .unwrap(),
            Some(stored)
        );
    }
    vault
        .set_secret("iris:account", &service.origin(), Some("{"))
        .unwrap();
    account.finish(Err(AccountError::Vault));
    run(&mut account, Action::Restore);
    assert_eq!(account.error(), Some(AccountError::Vault));
    assert!(account.unchecked());
    assert!(account.begin(Action::Login(Provider::Google)).is_none());
    let mut other = Account::new(Service::new("https://different.example").unwrap(), vault);
    run(&mut other, Action::Restore);
    assert!(!other.unchecked());
}

fn signed_in_github() -> (Account, Credentials) {
    let service = Service::new("http://127.0.0.1:1").unwrap();
    let vault = CredentialVault::in_memory();
    let credentials = Credentials {
        session: "a".repeat(64),
        github: Some(GithubGrant {
            token: "ghu_fixture".into(),
            expires_at: SystemTime::now() + Duration::from_secs(3600),
        }),
    };
    vault
        .set_secret(
            "iris:account",
            &service.origin(),
            Some(&serde_json::to_string(&credentials).unwrap()),
        )
        .unwrap();
    let mut account = Account::new(service, vault);
    account.state = State::SignedIn(
        Profile {
            google: None,
            github: Some("alice".into()),
            github_app: "iris".into(),
        },
        credentials.clone(),
    );
    (account, credentials)
}

#[test]
fn linking_google_preserves_an_unchanged_github_grant_and_downloads() {
    let (mut account, credentials) = signed_in_github();
    let cancel = account.session_cancel.clone();
    account.plugins = Some(Vec::new());
    account.begin(Action::Link(Provider::Google)).unwrap();
    account.finish(Ok(Completion(Change::SignedIn(
        Profile {
            google: Some("Alice".into()),
            github: Some("alice".into()),
            github_app: "iris".into(),
        },
        credentials,
    ))));
    assert!(account.plugins().is_some());
    assert!(!cancel.is_cancelled());
    assert!(account.github_authorized());
    assert!(account.begin(Action::Restore).is_some());
}

#[test]
fn logout_revokes_downloads_before_the_network_and_works_offline() {
    let (mut account, _) = signed_in_github();
    let cancel = account.session_cancel.clone();
    assert!(account.begin(Action::Login(Provider::Google)).is_none());
    assert!(account.begin(Action::Link(Provider::Github)).is_none());
    let job = account.begin(Action::Logout).unwrap();
    assert!(cancel.is_cancelled());
    let Step::Done(done) = job.run().unwrap() else {
        panic!()
    };
    account.finish(Ok(done));
    assert!(account.profile().is_none());
    assert_eq!(account.error(), Some(AccountError::LocalLogoutOnly));
    assert!(
        account
            .vault
            .try_get_secret("iris:account", &account.service.origin())
            .unwrap()
            .is_none()
    );
}

// Exercise the desktop HTTP client and its real browser callback listener
// against fixed identities on a disposable loopback server.
#[cfg(feature = "devtools")]
mod integration {
    use super::*;

    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    use url::Url;

    fn get(url: &Url) -> TcpStream {
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        let host = format!("127.0.0.1:{}", url.port().unwrap());
        let mut socket = TcpStream::connect(&host).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "GET {}?{} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
            url.path(),
            url.query().unwrap()
        )
        .unwrap();
        socket
    }

    fn callback(
        account: &mut Account,
        action: Action,
        provider: &str,
        denied: bool,
    ) -> Result<Grant, AccountError> {
        let origin = account.service.origin();
        let Step::Browser(browser) = account.begin(action).unwrap().run().unwrap() else {
            panic!("expected a browser")
        };
        let url = Url::parse(browser.url().unwrap()).unwrap();
        let state = url.query_pairs().find(|(key, _)| key == "state").unwrap().1;
        let result = if denied {
            "error=access_denied".to_owned()
        } else {
            format!("code=fixture-{provider}")
        };
        let callback = Url::parse(&format!(
            "{origin}/v1/auth/callback/{provider}?state={state}&{result}"
        ))
        .unwrap();
        let mut response = String::new();
        get(&callback).read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 302"));
        let location = response
            .lines()
            .find_map(|line| line.strip_prefix("Location: "))
            .unwrap();
        let redirect = Url::parse(location).unwrap();
        // Exercise the listener's pending path on every run. A completed
        // client write need not make a nonblocking accept immediately ready.
        let socket = std::cell::OnceCell::new();
        let start = std::time::Instant::now();
        futures::executor::block_on(browser.wait(|delay| {
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "callback timed out"
            );
            socket.get_or_init(|| get(&redirect));
            std::thread::sleep(delay);
            std::future::ready(())
        }))
    }

    fn authorize(account: &mut Account, action: Action, provider: &str) {
        let grant = callback(account, action, provider, false).unwrap();
        assert!(account.begin_exchange(&grant));
        assert!(!account.cancellable());
        account.finish(grant.exchange());
        assert_eq!(account.error(), None);
    }

    #[test]
    fn desktop_service_roundtrip() {
        let (service, _fixture) = crate::service::test_service();
        let vault = CredentialVault::in_memory();
        let mut account = Account::new(service.clone(), vault.clone());
        run(&mut account, Action::Restore);
        authorize(&mut account, Action::Login(Provider::Google), "google");
        assert_eq!(account.profile().unwrap().google.as_deref(), Some("Alice"));
        assert!(!account.github_authorized());
        authorize(&mut account, Action::Link(Provider::Github), "github");
        assert_eq!(account.profile().unwrap().github.as_deref(), Some("alice"));
        assert!(account.github_authorized());
        let mut restored = Account::new(service.clone(), vault.clone());
        run(&mut restored, Action::Restore);
        assert!(restored.github_authorized());
        assert_eq!(
            restored.profile().unwrap().repository_settings_url(),
            "https://github.com/apps/iris-fixture/installations/new"
        );
        // A rejected GitHub grant clears only the provider credential, even when
        // Cancel races the worker's return to the UI.
        let discovery = restored.begin(Action::Discover).unwrap();
        let result = discovery.complete(Err(AccountError::GithubAuthorization));
        restored.cancel();
        restored.finish(result);
        assert_eq!(restored.error(), Some(AccountError::GithubAuthorization));
        assert!(!restored.github_authorized());
        assert!(restored.profile().is_some());
        let mut restored = Account::new(service.clone(), vault.clone());
        run(&mut restored, Action::Restore);
        assert!(!restored.github_authorized());
        assert_eq!(restored.profile().unwrap().github.as_deref(), Some("alice"));
        run(&mut restored, Action::Logout);
        assert_eq!(restored.error(), None);
        authorize(&mut restored, Action::Login(Provider::Github), "github");
        assert_eq!(restored.profile().unwrap().google.as_deref(), Some("Alice"));
        run(&mut restored, Action::Logout);
        authorize(&mut restored, Action::Login(Provider::Google), "google");
        assert_eq!(restored.profile().unwrap().github.as_deref(), Some("alice"));
        assert!(!restored.github_authorized());
        authorize(&mut restored, Action::AuthorizeGithub, "github");
        assert!(restored.github_authorized());
        run(&mut restored, Action::Logout);
    }

    #[test]
    fn desktop_service_roundtrip_merges_independent_accounts_and_rejects_stale_sessions() {
        let (service, _fixture) = crate::service::test_service();
        let mut google = Account::new(service.clone(), CredentialVault::in_memory());
        let mut github = Account::new(service, CredentialVault::in_memory());
        run(&mut google, Action::Restore);
        run(&mut github, Action::Restore);
        authorize(&mut google, Action::Login(Provider::Google), "google");
        authorize(&mut github, Action::Login(Provider::Github), "github");
        let rejected = callback(&mut github, Action::Link(Provider::Google), "google", true);
        assert!(matches!(rejected, Err(AccountError::Denied)));
        github.finish(rejected.and_then(Grant::exchange));
        assert!(github.profile().unwrap().google.is_none());
        assert!(github.github_authorized());
        let cancelled =
            callback(&mut github, Action::Link(Provider::Google), "google", false).unwrap();
        github.cancel();
        assert!(!github.begin_exchange(&cancelled));
        github.finish(Err(AccountError::Cancelled));
        run(&mut google, Action::Restore);
        assert!(google.profile().unwrap().github.is_none());
        authorize(&mut github, Action::Link(Provider::Google), "google");
        assert!(github.github_authorized());
        assert_eq!(github.profile().unwrap().google.as_deref(), Some("Alice"));
        run(&mut google, Action::Restore);
        assert!(google.profile().is_none());
        assert_eq!(google.error(), Some(AccountError::Expired));
        authorize(&mut google, Action::Login(Provider::Google), "google");
        assert_eq!(google.profile().unwrap().github.as_deref(), Some("alice"));
        assert!(!google.github_authorized());
    }

    #[test]
    fn desktop_service_roundtrip_expired_github_access_preserves_iris_login() {
        let (service, _fixture) = crate::service::test_service();
        let vault = CredentialVault::in_memory();
        let mut account = Account::new(service.clone(), vault.clone());
        run(&mut account, Action::Restore);
        authorize(&mut account, Action::Login(Provider::Github), "github");
        let remaining = account.github_access_remaining().unwrap();
        assert!(remaining.as_secs() > 28000 && remaining.as_secs() <= 28800);
        account.plugins = Some(vec![]);
        let State::SignedIn(_, credentials) = &mut account.state else {
            panic!()
        };
        credentials.github.as_mut().unwrap().expires_at = SystemTime::UNIX_EPOCH;
        vault
            .set_secret(
                "iris:account",
                &service.origin(),
                Some(&serde_json::to_string(&credentials).unwrap()),
            )
            .unwrap();
        assert!(account.plugins().is_none());
        assert!(account.begin(Action::Discover).is_none());
        let mut restored = Account::new(service.clone(), vault.clone());
        run(&mut restored, Action::Restore);
        assert!(!restored.github_authorized());
        assert_eq!(restored.profile().unwrap().github.as_deref(), Some("alice"));
        let saved: Credentials = serde_json::from_str(
            &vault
                .try_get_secret("iris:account", &service.origin())
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert!(saved.github.is_none());
        authorize(&mut restored, Action::AuthorizeGithub, "github");
        assert!(restored.github_authorized());
    }
}
