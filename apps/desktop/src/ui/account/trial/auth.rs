//! A browser round trip entirely in memory. Only a one-use code and state
//! come back from the simulated provider. No URL handler, socket or OS login.
use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iris_app::account::Lease;
use iris_base::{net::http_auth::SecretString, text::zeroize_bytes};
use ring::{
    digest::{Digest, SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};

pub(super) fn random() -> Result<SecretString, Error> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    let raw = URL_SAFE_NO_PAD.encode(bytes);
    zeroize_bytes(&mut bytes);
    SecretString::new(raw).map_err(|_| Error::Unavailable)
}

fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Subject {
    Primary,
    SecondGitHub,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Origin {
    subject: Subject,
    local: Local,
    opening: Id,
    service: Id,
    owner: Option<Space>,
    action: Action,
}

impl Origin {
    fn from_request(request: &Request, subject: Subject) -> Result<Self, Error> {
        Ok(Self {
            subject,
            local: request.local(),
            opening: request.profile_session(),
            service: request.service().ok_or(Error::Disabled)?,
            owner: request.origin(),
            action: request.action(),
        })
    }

    fn provider(self) -> Result<Provider, Error> {
        match self.action {
            Action::Login(p) | Action::Bind(p) => Ok(p),
            _ => Err(Error::WrongTarget),
        }
    }
}

struct Browser {
    origin: Origin,
    verifier: SecretString,
    state: SecretString,
}

pub(super) struct Code {
    origin: Origin,
    expires: Instant,
    challenge: String,
    value: SecretString,
}

#[derive(Clone)]
struct Callback {
    code: SecretString,
    state: SecretString,
    provider: Provider,
}

impl Browser {
    fn new(origin: Origin) -> Result<Self, Error> {
        Ok(Self {
            origin,
            verifier: random()?,
            state: random()?,
        })
    }

    fn open(&self, service: &mut Service, now: Instant) -> Result<Callback, Error> {
        let provider = self.origin.provider()?;
        let code = random()?;
        service.code = Some(Code {
            origin: self.origin,
            expires: now + Duration::from_secs(60),
            challenge: s256(self.verifier.expose()),
            value: code.clone(),
        });
        Ok(Callback {
            code,
            state: self.state.clone(),
            provider,
        })
    }

    fn redeem(
        &self,
        service: &mut Service,
        callback: Callback,
        origin: Origin,
        now: Instant,
    ) -> Result<(), Error> {
        if callback.state != self.state
            || self.origin != origin
            || callback.provider != origin.provider()?
        {
            return Err(Error::WrongTarget);
        }
        let code = service.code.as_ref().ok_or(Error::Stale)?;
        if code.value != callback.code || code.origin != origin {
            return Err(Error::WrongTarget);
        }
        let code = service.code.take().ok_or(Error::Stale)?;
        if now >= code.expires {
            return Err(Error::Expired);
        }
        if code.challenge != s256(self.verifier.expose()) {
            return Err(Error::WrongTarget);
        }
        Ok(())
    }
}

pub(super) struct Grant {
    slot: Rc<Slot>,
    expires: Instant,
    fingerprint: Digest,
}

pub(super) struct Exchange {
    pub(super) request: Request,
    response: Response<Result<Reply, Error>>,
    pub(super) credential: Id,
    token: SecretString,
}

impl Service {
    fn iris_grant(
        &mut self,
        request: &Request,
        subject: Subject,
        prior: Option<Slot>,
        now: Instant,
    ) -> Result<Identity, Error> {
        let owner = request.origin();
        if let Some(space) = owner {
            let slot = prior.ok_or(Error::SignInRequired)?;
            if slot.local != request.local()
                || slot.authority != Authority::Iris(space)
                || !self.authorized(slot, now)
            {
                return Err(Error::Stale);
            }
        }
        let (space, primary) = match (subject, request.action()) {
            (Subject::Primary, Action::Login(p) | Action::Bind(p)) => {
                let space = self.subject(p)?;
                if owner.is_some_and(|current| current != space) {
                    return Err(Error::OwnedElsewhere);
                }
                (space, p)
            }
            (Subject::SecondGitHub, action) => {
                // This second synthetic GitHub principal starts unowned.
                // The existing B principal remains attached to account B.
                let account = self.subject(Provider::Google)?;
                match action {
                    Action::Bind(Provider::GitHub) if owner == Some(account) => {
                        if self.second_github_owner.is_some() {
                            return Err(Error::AlreadyBound);
                        }
                        self.second_github_owner = Some(account.account);
                    }
                    Action::Login(Provider::GitHub)
                        if self.second_github_owner == Some(account.account) => {}
                    Action::Unbind(Provider::GitHub)
                        if owner == Some(account)
                            && self.second_github_owner == Some(account.account) =>
                    {
                        self.second_github_owner = None;
                    }
                    _ => return Err(Error::NotBound),
                }
                (account, Provider::Google)
            }
            _ => return Err(Error::WrongTarget),
        };
        let methods = if self.second_github_owner == Some(space.account) {
            Methods::Both
        } else {
            Methods::Only(primary)
        };
        Ok(Identity { space, methods })
    }

    fn answer(
        &mut self,
        request: &Request,
        subject: Subject,
        prior: Option<Slot>,
        token: &SecretString,
        now: Instant,
    ) -> Result<Reply, Error> {
        self.calls += 1;
        self.grants.retain(|_, grant| grant.expires > now);
        let (grant, authority) = match request.action() {
            Action::Authorize(key) => (Granted::External(key), Authority::External(key)),
            _ => {
                let identity = self.iris_grant(request, subject, prior, now)?;
                if prior.is_some() {
                    // A changed set of login methods invalidates every
                    // identity snapshot issued before the change.
                    self.revoke_in(identity.space, None);
                }
                (Granted::Iris(identity), Authority::Iris(identity.space))
            }
        };
        let credential = id(self.calls);
        let expires_at = now + LIFETIME;
        self.grants.insert(
            credential,
            Grant {
                slot: Rc::new(Slot {
                    local: request.local(),
                    authority,
                    credential,
                }),
                expires: expires_at,
                fingerprint: digest(&SHA256, token.expose().as_bytes()),
            },
        );
        Ok(Reply {
            device: request.local().device,
            expires_at,
            grant,
            credential,
        })
    }

    pub(super) fn authorized(&self, slot: Slot, now: Instant) -> bool {
        self.grants
            .get(&slot.credential)
            .is_some_and(|grant| *grant.slot == slot && now < grant.expires)
    }

    pub(super) fn withdraw(&mut self, ticket: &Rc<Slot>) -> Result<(), Error> {
        self.calls += 1;
        if let Some(grant) = self.grants.get(&ticket.credential) {
            if !Rc::ptr_eq(&grant.slot, ticket) {
                return Err(Error::WrongTarget);
            }
            self.grants.remove(&ticket.credential);
        }
        Ok(())
    }

    pub(super) fn revoke_in(&mut self, space: Space, device: Option<Id>) {
        self.grants.retain(|_, grant| {
            grant.slot.authority != Authority::Iris(space)
                || device.is_some_and(|d| grant.slot.local.device != d)
        });
    }
}

impl Device {
    pub(super) fn exchange(
        &mut self,
        service: &mut Service,
        action: Action,
        subject: Subject,
        now: Instant,
    ) -> Result<Exchange, Error> {
        if self.offline {
            return Err(Error::Unavailable);
        }
        let token = random()?;
        let request = self.account.begin(action, now, now + LIFETIME)?;
        let prior = if let Some(space) = request.origin() {
            match self.access(service, Authority::Iris(space), now) {
                Ok(slot) => Some(slot),
                Err(error) => {
                    self.account.cancel(&request);
                    return Err(error);
                }
            }
        } else {
            None
        };
        if let Action::Login(provider) | Action::Bind(provider) = action {
            let proof = (|| {
                let origin = Origin::from_request(&request, subject)?;
                let browser = Browser::new(origin)?;
                let callback = browser.open(service, now)?;
                browser.redeem(service, callback, origin, now)?;
                self.account.accept_callback(&request, provider, now)
            })();
            if let Err(error) = proof {
                self.account.cancel(&request);
                return Err(error);
            }
        }
        let response = self.account.exchange(&request, now, |req| {
            service.answer(req, subject, prior, &token, now)
        })?;
        Ok(Exchange {
            request,
            response,
            credential: id(service.calls),
            token,
        })
    }

    pub(super) fn finish(
        &mut self,
        service: &mut Service,
        exchange: Exchange,
        now: Instant,
    ) -> Result<Outcome, Error> {
        let result = self.vault.finish_response(
            &mut self.account,
            &exchange.request,
            exchange.response,
            exchange.token.expose().as_bytes(),
            now,
        );
        match result {
            Ok(retention) => {
                if matches!(exchange.request.action(), Action::Login(_)) {
                    self.retained_review = None;
                }
                let grant = service
                    .grants
                    .get(&exchange.credential)
                    .ok_or(Error::Stale)?;
                self.tickets
                    .retain(|slot| slot.authority != grant.slot.authority);
                self.tickets.push(grant.slot.clone());
                Ok(match retention {
                    Retention::System => Outcome::SystemStored,
                    Retention::SessionOnly => Outcome::SessionOnly,
                })
            }
            Err(error) => {
                service.grants.remove(&exchange.credential);
                Err(error)
            }
        }
    }

    pub(super) fn checked_slot(
        &self,
        service: &Service,
        lease: &Lease,
        target: Authority,
        now: Instant,
    ) -> Result<Slot, Error> {
        if self.offline {
            return Err(Error::Unavailable);
        }
        let slot = self
            .account
            .resolve(lease, target, now)
            .ok_or(Error::Stale)?;
        let secret = self
            .vault
            .load_for_lease(&self.account, lease, target, now)
            .map_err(|_| Error::VaultConflict)?
            .ok_or(Error::Stale)?;
        let grant = service.grants.get(&slot.credential).ok_or(Error::Stale)?;
        if !service.authorized(slot, now)
            || grant.fingerprint.as_ref() != digest(&SHA256, &secret.0).as_ref()
        {
            return Err(Error::Stale);
        }
        Ok(slot)
    }

    pub(super) fn access(
        &self,
        service: &Service,
        target: Authority,
        now: Instant,
    ) -> Result<Slot, Error> {
        let lease = self.account.lease(target, now).ok_or(Error::Stale)?;
        self.checked_slot(service, &lease, target, now)
    }

    pub(super) fn reauthenticate(
        &self,
        service: &mut Service,
        now: Instant,
    ) -> Result<Space, Error> {
        let identity = self.account.identity(now).ok_or(Error::SignInRequired)?;
        self.access(service, Authority::Iris(identity.space), now)?;
        let provider = match identity.methods {
            Methods::Only(provider) => provider,
            Methods::Both => Provider::Google,
        };
        let origin = Origin {
            subject: Subject::Primary,
            local: self.local,
            opening: self.opening,
            service: identity.space.service,
            owner: Some(identity.space),
            action: Action::Login(provider),
        };
        let browser = Browser::new(origin)?;
        let callback = browser.open(service, now)?;
        browser.redeem(service, callback, origin, now)?;
        service.calls += 1;
        (service.subject(provider)? == identity.space)
            .then_some(identity.space)
            .ok_or(Error::WrongTarget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_uses_the_rfc_7636_appendix_b_encoding() {
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn one_use_code_is_bound_to_the_correct_verifier_state_device_provider_opening_and_deadline() {
        let now = Instant::now();
        let mut client = Client::new(1, 2).unwrap();
        let request = client
            .active
            .account
            .begin(Action::Login(Provider::Google), now, now + LIFETIME)
            .unwrap();
        let service = &mut client.service;
        let origin = Origin::from_request(&request, Subject::Primary).unwrap();
        let browser = Browser::new(origin).unwrap();
        let callback = browser.open(service, now).unwrap();
        let mut wrong_state = callback.clone();
        wrong_state.state = random().unwrap();
        let mut wrong_provider = callback.clone();
        wrong_provider.provider = Provider::GitHub;
        for (bad, target) in [
            (wrong_state, origin),
            (
                callback.clone(),
                Origin {
                    subject: Subject::SecondGitHub,
                    ..origin
                },
            ),
            (wrong_provider, origin),
            (
                callback.clone(),
                Origin {
                    opening: id(99),
                    ..origin
                },
            ),
            (
                callback.clone(),
                Origin {
                    local: client.other.local,
                    ..origin
                },
            ),
        ] {
            assert_eq!(
                browser.redeem(service, bad, target, now),
                Err(Error::WrongTarget)
            );
        }
        browser
            .redeem(service, callback.clone(), origin, now)
            .unwrap();
        assert_eq!(
            browser.redeem(service, callback, origin, now),
            Err(Error::Stale)
        );
        let callback = browser.open(service, now).unwrap();
        assert_eq!(
            browser.redeem(service, callback, origin, now + Duration::from_secs(60)),
            Err(Error::Expired)
        );
        let callback = browser.open(service, now).unwrap();
        let invalid = Browser {
            verifier: random().unwrap(),
            ..browser
        };
        assert_eq!(
            invalid.redeem(service, callback, origin, now),
            Err(Error::WrongTarget)
        );
        assert!(service.grants.is_empty());
    }
}
