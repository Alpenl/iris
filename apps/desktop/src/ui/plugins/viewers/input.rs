//! This is a metadata selection. A directory listing, file stamp and content
//! subscription give no right to read the user's bytes or run an entry point.
use super::{CHANGED, Result};
use crate::startup;
use iris_app::resources::{ReadSource, ResourceId};
use iris_base::{
    fs_util::FileStamp,
    rt::{CancelCallbackRegistration, CancelToken},
};
use iris_plugin_host::{
    catalog::viewers::{Directory, Input},
    grants::Scope,
};
use std::{path::PathBuf, time::Instant};

const INVALID: &str = "文件不可用或身份无法核对。请返回来源重新选择。";

pub(super) enum Origin {
    Local(PathBuf),
    Authorized(ReadSource),
}

#[derive(Clone)]
pub(super) struct Local {
    path: PathBuf,
    stamp: FileStamp,
}

impl Local {
    pub(super) fn verify(&self) -> Result<()> {
        if startup::resolve_local(&self.path).as_deref() != Some(self.path.as_path()) {
            return Err(CHANGED);
        }
        FileStamp::verify(&self.path, Some(&self.stamp)).map_err(|_| CHANGED)
    }
}

enum Evidence {
    Local(Local),
    Authorized(ReadSource),
}

pub(super) struct Prepared {
    id: ResourceId,
    size: u64,
    evidence: Evidence,
}

impl Origin {
    /// Worker only. The native local row already belongs to an explicit user
    /// selection. The object ID cannot replace the full revision stamp.
    pub(super) fn prepare(self, profile: u64, view: u64) -> Result<Prepared> {
        if profile == 0 || view == 0 {
            return Err(CHANGED);
        }
        match self {
            Self::Local(path) => {
                if !path.is_absolute()
                    || startup::resolve_local(&path).as_deref() != Some(path.as_path())
                {
                    return Err(INVALID);
                }
                let stamp = FileStamp::read(&path)
                    .ok()
                    .flatten()
                    .filter(|s| !s.is_empty())
                    .ok_or(INVALID)?;
                let (source, object) = stamp.object_id().ok_or(INVALID)?;
                Ok(Prepared {
                    id: ResourceId {
                        profile,
                        account: 0,
                        source,
                        object,
                        revision: view,
                        representation: 0,
                    },
                    size: stamp.len(),
                    evidence: Evidence::Local(Local { path, stamp }),
                })
            }
            Self::Authorized(source) => {
                if source.profile_id() != profile || source.size() == 0 {
                    return Err(CHANGED);
                }
                Ok(Prepared {
                    id: *source.identity(),
                    size: source.size(),
                    evidence: Evidence::Authorized(source),
                })
            }
        }
    }
}

pub(super) struct Selection {
    pub(super) input: Input,
    _directory: Directory,
    _withdrawal: Option<CancelCallbackRegistration>,
    evidence: Evidence,
}

impl Prepared {
    pub(super) fn bind(
        self,
        scope: Scope,
        expires: Instant,
        cancel: &CancelToken,
    ) -> Result<Selection> {
        if cancel.is_cancelled() || Instant::now() >= expires {
            return Err(CHANGED);
        }
        let directory = Directory::new(scope, [self.id]).map_err(|_| CHANGED)?;
        let input = directory
            .open(self.id, self.size, expires)
            .map_err(|_| CHANGED)?;
        cancel.link(input.token()).map_err(|_| CHANGED)?;
        let withdrawal = if let Evidence::Authorized(source) = &self.evidence {
            let token = input.token().clone();
            Some(
                source
                    .on_revoke(move || {
                        token.cancel();
                    })
                    .map_err(|_| CHANGED)?,
            )
        } else {
            None
        };
        if !input.current() {
            return Err(CHANGED);
        }
        Ok(Selection {
            input,
            _directory: directory,
            _withdrawal: withdrawal,
            evidence: self.evidence,
        })
    }
}

impl Selection {
    pub(super) fn local(&self) -> Option<Local> {
        match &self.evidence {
            Evidence::Local(local) => Some(local.clone()),
            Evidence::Authorized(_) => None,
        }
    }

    pub(super) fn description(&self) -> String {
        let source = match &self.evidence {
            Evidence::Local(_) => "本地所选文件",
            Evidence::Authorized(_) => "来源中已选文件",
        };
        format!("{source} · {} 字节", self.input.size())
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        if let Evidence::Authorized(source) = &self.evidence {
            source.revoke_all();
        }
    }
}
