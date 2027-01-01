//! One test-only service shared by two isolated clients. A bounded mailbox
//! allows a reply to be held while the other client or a new login proceeds.
//! No socket, browser, system credential API, filesystem or environment.
use super::*;
use std::{
    sync::mpsc::{SyncSender, sync_channel},
    thread,
};

type Operation = Box<dyn FnOnce(&mut Server) + Send>;

pub struct Mailbox(SyncSender<Operation>);

impl Mailbox {
    pub fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Server) -> T + Send + 'static,
    ) -> Receiver<T> {
        let (tx, rx) = sync_channel(1);
        self.0
            .send(Box::new(move |server| {
                let _ = tx.send(work(server));
            }))
            .unwrap();
        rx
    }
}

pub fn isolated(test: impl FnOnce(&Mailbox)) -> Report {
    with_github_owner(Some(space(11)), test)
}

/// These two authenticated subjects share an address. Only the service
/// knows whether the GitHub subject is already bound to an Iris identity.
pub fn with_github_owner(github: Option<Space>, test: impl FnOnce(&Mailbox)) -> Report {
    let (tx, rx) = sync_channel::<Operation>(4);
    thread::scope(|scope| {
        let task = scope.spawn(move || {
            let mut service = Server {
                google: Some(space(10)),
                github,
                ..Server::default()
            };
            for operation in rx {
                service.report.requests += 1;
                operation(&mut service);
            }
            service.report
        });
        test(&Mailbox(tx));
        task.join().unwrap()
    })
}

#[derive(Default)]
pub struct Report {
    pub requests: usize,
    pub deliveries: Vec<(Id, Space, Vec<Id>)>,
    pub revoked: Vec<Id>,
}

#[derive(Default)]
pub struct Server {
    google: Option<Space>,
    github: Option<Space>,
    issued: Vec<(Id, Authority, Id)>,
    report: Report,
}

pub struct Receipt {
    pub device: Id,
    pub space: Space,
    pub accepted: sync::Receipt,
}

impl Server {
    fn principal(&self, provider: Provider) -> (Option<Space>, &'static str) {
        match provider {
            Provider::Google => (self.google, "same@example.invalid"),
            Provider::GitHub => (self.github, "same@example.invalid"),
        }
    }

    fn edit_methods(
        &mut self,
        action: Action,
        provider: Provider,
        device: Id,
        origin: Option<(Space, Id)>,
    ) -> Result<Space, Error> {
        let (space, credential) = origin.ok_or(Error::SignInRequired)?;
        let prior = (device, Authority::Iris(space), credential);
        if !self.issued.contains(&prior) {
            return Err(Error::WrongTarget);
        }
        assert_eq!(
            self.principal(Provider::Google).1,
            self.principal(Provider::GitHub).1
        );
        let (owner, other) = match provider {
            Provider::Google => (&mut self.google, self.github),
            Provider::GitHub => (&mut self.github, self.google),
        };
        match (action, *owner) {
            (Action::Bind(_), None) if other == Some(space) => *owner = Some(space),
            (Action::Bind(_), Some(existing)) if existing == space => {
                return Err(Error::AlreadyBound);
            }
            (Action::Bind(_), _) => return Err(Error::OwnedElsewhere),
            (Action::Unbind(_), Some(existing)) if existing == space => {
                if other != Some(space) {
                    return Err(Error::LastProvider);
                }
                *owner = None;
            }
            _ => return Err(Error::NotBound),
        }
        self.issued.retain(|grant| *grant != prior);
        Ok(space)
    }

    pub fn exchange(
        &mut self,
        action: Action,
        device: Id,
        service: Option<Id>,
        origin: Option<(Space, Id)>,
        expires_at: Instant,
    ) -> Result<Reply, Error> {
        if device != id(101) && device != id(102) {
            return Err(Error::WrongTarget);
        }
        let (authority, grant) = match action {
            Action::Login(_) | Action::Bind(_) | Action::Unbind(_) => {
                if service != Some(id(7)) {
                    return Err(Error::WrongTarget);
                }
                let space = match action {
                    Action::Login(provider) if origin.is_none() => {
                        self.principal(provider).0.ok_or(Error::NotBound)?
                    }
                    Action::Bind(provider) | Action::Unbind(provider) => {
                        self.edit_methods(action, provider, device, origin)?
                    }
                    _ => return Err(Error::WrongTarget),
                };
                let methods = match (self.google == Some(space), self.github == Some(space)) {
                    (true, true) => Methods::Both,
                    (true, false) => Methods::Only(Provider::Google),
                    (false, true) => Methods::Only(Provider::GitHub),
                    (false, false) => return Err(Error::NotBound),
                };
                let identity = Identity { space, methods };
                (Authority::Iris(space), Granted::Iris(identity))
            }
            Action::Authorize(external) if service.is_none() && origin.is_none() => {
                (Authority::External(external), Granted::External(external))
            }
            _ => return Err(Error::WrongTarget),
        };
        let credential = id(self.report.requests as u64);
        self.issued.push((device, authority, credential));
        Ok(Reply {
            device,
            expires_at,
            grant,
            credential,
        })
    }

    pub fn revoke(&mut self, device: Id, authority: Authority, credential: Id) {
        self.issued
            .retain(|grant| *grant != (device, authority, credential));
        self.report.revoked.push(credential);
    }

    pub fn receive(
        &mut self,
        device: Id,
        target: Space,
        credential: Id,
        ids: Vec<Id>,
    ) -> Result<Receipt, Error> {
        if !self
            .issued
            .contains(&(device, Authority::Iris(target), credential))
        {
            return Err(Error::WrongTarget);
        }
        self.report.deliveries.push((device, target, ids.clone()));
        // The two clients start from revision 3. Each accepted write advances
        // only its own space, including writes whose replies are still queued.
        let writes = self
            .report
            .deliveries
            .iter()
            .filter(|(_, space, _)| *space == target)
            .count();
        Ok(Receipt {
            device,
            space: target,
            accepted: sync::Receipt {
                revision: id(3 + writes as u64),
                changes: ids,
            },
        })
    }
}
