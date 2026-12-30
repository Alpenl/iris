//! Linux Secret Service (`org.freedesktop.secrets`) backend via already-linked
//! `zbus` (`async-io`, `internal_executor(false)`, driven via `futures::executor::block_on`).
//! Fails closed immediately to `VaultError::Unavailable` whenever the session
//! bus or Secret Service is absent, unowned, or locked; never writes plaintext files.

use super::MAX_ENVELOPE_BYTES;
use futures::{FutureExt, executor::block_on, pin_mut, select_biased};
use iris_app::account::VaultError;
use std::{collections::HashMap, future::Future, os::unix::fs::MetadataExt, time::Duration};
use zbus::{
    Address, Connection, Proxy,
    address::{Transport, transport::UnixSocket},
    connection::Builder,
    proxy::{Builder as ProxyBuilder, CacheProperties},
    zvariant::{Dict, OwnedObjectPath, OwnedValue, Signature, Value},
};

const TIMEOUT: Duration = Duration::from_secs(2);
const SECRETS_BUS: &str = "org.freedesktop.secrets";
const SECRETS_SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SECRETS_SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
const SECRETS_SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
const SECRETS_DEFAULT_COLLECTION: &str = "/org/freedesktop/secrets/aliases/default";
const SECRETS_COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
const SECRETS_ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
const ITEM_LABEL: &str = "Iris Next credential";
type SecretTuple = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn local_unix_bus(address: &Address) -> bool {
    let Transport::Unix(unix) = address.transport() else {
        return false;
    };
    match unix.path() {
        UnixSocket::File(path) => path.is_absolute() && !path.ends_with("system_bus_socket"),
        UnixSocket::Abstract(_) => true,
        _ => false,
    }
}

async fn drive<F: Future>(connection: &Connection, work: F) -> F::Output {
    let task = work.fuse();
    pin_mut!(task);
    loop {
        select_biased! {
            result = task => return result,
            _ = connection.executor().tick().fuse() => {},
        }
    }
}

async fn proxy<'a>(
    conn: &Connection,
    dest: &'a str,
    path: &'a str,
    iface: &'a str,
) -> Result<Proxy<'a>, VaultError> {
    ProxyBuilder::<Proxy<'a>>::new(conn)
        .destination(dest)
        .map_err(|_| VaultError::Unavailable)?
        .path(path)
        .map_err(|_| VaultError::Unavailable)?
        .interface(iface)
        .map_err(|_| VaultError::Unavailable)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|_| VaultError::Unavailable)
}

async fn open_unlocked_session() -> Result<(Connection, OwnedObjectPath), VaultError> {
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none_or(|v| v.is_empty()) {
        return Err(VaultError::Unavailable);
    }
    let address = Address::session().map_err(|_| VaultError::Unavailable)?;
    if !local_unix_bus(&address)
        || Address::system().is_ok_and(|s| s.transport() == address.transport())
    {
        return Err(VaultError::Unavailable);
    }
    let uid = std::fs::metadata("/proc/self")
        .map_err(|_| VaultError::Unavailable)?
        .uid();
    let conn = Builder::address(address)
        .map_err(|_| VaultError::Unavailable)?
        .internal_executor(false)
        .method_timeout(TIMEOUT)
        .max_queued(8)
        .build()
        .await
        .map_err(|_| VaultError::Unavailable)?;
    if conn
        .peer_creds()
        .await
        .map_err(|_| VaultError::Unavailable)?
        .unix_user_id()
        != Some(uid)
    {
        return Err(VaultError::Unavailable);
    }

    let dbus = proxy(
        &conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await?;
    let owned: bool = drive(&conn, dbus.call("NameHasOwner", &(SECRETS_BUS,)))
        .await
        .map_err(|_| VaultError::Unavailable)?;
    if !owned {
        return Err(VaultError::Unavailable);
    }

    let collection = proxy(
        &conn,
        SECRETS_BUS,
        SECRETS_DEFAULT_COLLECTION,
        SECRETS_COLLECTION_IFACE,
    )
    .await?;
    let locked: bool = drive(&conn, collection.get_property("Locked"))
        .await
        .map_err(|_| VaultError::Unavailable)?;
    if locked {
        return Err(VaultError::Unavailable);
    }

    let service = proxy(
        &conn,
        SECRETS_BUS,
        SECRETS_SERVICE_PATH,
        SECRETS_SERVICE_IFACE,
    )
    .await?;
    let (_output, session_path): (OwnedValue, OwnedObjectPath) = drive(
        &conn,
        service.call("OpenSession", &("plain", Value::from(""))),
    )
    .await
    .map_err(|_| VaultError::Unavailable)?;

    Ok((conn, session_path))
}

async fn close_session(conn: &Connection, session_path: &OwnedObjectPath) {
    if let Ok(session) = proxy(
        conn,
        SECRETS_BUS,
        session_path.as_str(),
        SECRETS_SESSION_IFACE,
    )
    .await
    {
        let _: zbus::Result<()> = drive(conn, session.call("Close", &())).await;
    }
    let _ = drive(conn, conn.clone().close()).await;
}

async fn search_items(
    conn: &Connection,
    namespace: &str,
    key: &str,
) -> Result<Vec<OwnedObjectPath>, VaultError> {
    let collection = proxy(
        conn,
        SECRETS_BUS,
        SECRETS_DEFAULT_COLLECTION,
        SECRETS_COLLECTION_IFACE,
    )
    .await?;
    let mut attrs = HashMap::new();
    attrs.insert("application", namespace);
    attrs.insert("slot", key);
    drive(conn, collection.call("SearchItems", &(attrs,)))
        .await
        .map_err(|_| VaultError::Unavailable)
}

pub(super) fn write_raw(namespace: &str, key: &str, payload: &[u8]) -> Result<(), VaultError> {
    block_on(async {
        let (conn, session_path) = open_unlocked_session().await?;
        let outcome = async {
            let collection = proxy(
                &conn,
                SECRETS_BUS,
                SECRETS_DEFAULT_COLLECTION,
                SECRETS_COLLECTION_IFACE,
            )
            .await?;
            let mut attrs = Dict::new(&Signature::Str, &Signature::Str);
            attrs
                .append(Value::from("application"), Value::from(namespace))
                .map_err(|_| VaultError::ChangedOrUnreadable)?;
            attrs
                .append(Value::from("slot"), Value::from(key))
                .map_err(|_| VaultError::ChangedOrUnreadable)?;
            let mut props: HashMap<&str, Value<'_>> = HashMap::new();
            props.insert("org.freedesktop.Secret.Item.Label", Value::from(ITEM_LABEL));
            props.insert("org.freedesktop.Secret.Item.Attributes", Value::Dict(attrs));
            let secret: SecretTuple = (
                session_path.clone(),
                Vec::new(),
                payload.to_vec(),
                "application/octet-stream".to_owned(),
            );
            let (item_path, prompt_path): (OwnedObjectPath, OwnedObjectPath) =
                drive(&conn, collection.call("CreateItem", &(props, secret, true)))
                    .await
                    .map_err(|_| VaultError::Unavailable)?;
            if item_path.as_str() == "/" || prompt_path.as_str() != "/" {
                return Err(VaultError::Unavailable);
            }
            Ok(())
        }
        .await;
        close_session(&conn, &session_path).await;
        outcome
    })
}

pub(super) fn read_raw(namespace: &str, key: &str) -> Result<Option<Vec<u8>>, VaultError> {
    block_on(async {
        let (conn, session_path) = open_unlocked_session().await?;
        let outcome = async {
            let items = search_items(&conn, namespace, key).await?;
            let Some(item_path) = items.into_iter().next() else {
                return Ok(None);
            };
            let item = proxy(&conn, SECRETS_BUS, item_path.as_str(), SECRETS_ITEM_IFACE).await?;
            let locked: bool = drive(&conn, item.get_property("Locked"))
                .await
                .map_err(|_| VaultError::Unavailable)?;
            if locked {
                return Err(VaultError::Unavailable);
            }
            let (_sess, _params, value, _content_type): SecretTuple =
                drive(&conn, item.call("GetSecret", &(&session_path,)))
                    .await
                    .map_err(|_| VaultError::Unavailable)?;
            if value.is_empty() || value.len() > MAX_ENVELOPE_BYTES {
                return Err(VaultError::ChangedOrUnreadable);
            }
            Ok(Some(value))
        }
        .await;
        close_session(&conn, &session_path).await;
        outcome
    })
}

pub(super) fn delete_raw(namespace: &str, key: &str) -> Result<bool, VaultError> {
    block_on(async {
        let (conn, session_path) = open_unlocked_session().await?;
        let outcome = async {
            let items = search_items(&conn, namespace, key).await?;
            if items.is_empty() {
                return Ok(false);
            }
            for item_path in items {
                let item =
                    proxy(&conn, SECRETS_BUS, item_path.as_str(), SECRETS_ITEM_IFACE).await?;
                let prompt: OwnedObjectPath = drive(&conn, item.call("Delete", &()))
                    .await
                    .map_err(|_| VaultError::Unavailable)?;
                if prompt.as_str() != "/" {
                    return Err(VaultError::Unavailable);
                }
            }
            Ok(true)
        }
        .await;
        close_session(&conn, &session_path).await;
        outcome
    })
}
