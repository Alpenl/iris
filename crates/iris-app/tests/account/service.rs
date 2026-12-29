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
    let (tx, rx) = sync_channel::<Operation>(4);
    thread::scope(|scope| {
        let task = scope.spawn(move || {
            let mut service = Server::default();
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
    issued: Vec<(Id, Authority, Id)>,
    report: Report,
}

pub struct Receipt {
    pub device: Id,
    pub space: Space,
    pub ids: Vec<Id>,
}

fn principal(provider: Provider) -> (Space, &'static str) {
    // The address is visible only at the provider. It is not an identity key.
    match provider {
        Provider::Google => (space(10), "same@example.invalid"),
        Provider::GitHub => (space(11), "same@example.invalid"),
    }
}

impl Server {
    pub fn exchange(
        &mut self,
        action: Action,
        device: Id,
        service: Option<Id>,
        origin: Option<Space>,
        expires_at: Instant,
    ) -> Result<Reply, Error> {
        if device != id(101) && device != id(102) {
            return Err(Error::WrongTarget);
        }
        let (authority, grant) = match action {
            Action::Login(provider) | Action::Bind(provider) => {
                let (space, _) = principal(provider);
                if service != Some(space.service) {
                    return Err(Error::WrongTarget);
                }
                if matches!(action, Action::Bind(_)) {
                    assert_eq!(principal(Provider::Google).1, principal(Provider::GitHub).1);
                    if origin != Some(space) {
                        return Err(Error::OwnedElsewhere);
                    }
                    return Err(Error::AlreadyBound);
                }
                let identity = Identity {
                    space,
                    methods: Methods::Only(provider),
                };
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
        Ok(Receipt {
            device,
            space: target,
            ids,
        })
    }
}
