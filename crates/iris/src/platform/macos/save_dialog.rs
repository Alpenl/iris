//! GPUI 0.3.0 strips the final extension of names like `mix.m3u8.m3u`
//! after NSSavePanel confirms the URL on macOS 15+. That can authorize
//! replacing a different file. Use the exact URL returned by AppKit.

use std::cell::Cell;
use std::ffi::{CStr, OsStr, c_char};
use std::os::unix::ffi::OsStrExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, ensure};
use block::ConcreteBlock;
use cocoa::appkit::{NSModalResponse, NSSavePanel};
use cocoa::base::{YES, id, nil};
use cocoa::foundation::{NSString, NSURL};
use futures::channel::oneshot;
use objc::rc::StrongPtr;
use objc::{msg_send, sel, sel_impl};

use super::{CFRelease, CFURLCreateFromFileSystemRepresentation};

pub(crate) fn prompt_for_save_path(
    cx: &gpui::App,
    directory: &Path,
    suggested_name: &'static str,
) -> oneshot::Receiver<Result<Option<PathBuf>>> {
    let (tx, rx) = oneshot::channel();
    let directory = directory.to_owned();
    cx.foreground_executor()
        .spawn(async move {
            // SAFETY: Show the modeless panel on the main thread outside GPUI's
            // App borrow. AppKit copies the block, which retains the panel.
            objc::rc::autoreleasepool(|| unsafe {
                let panel = NSSavePanel::savePanel(nil);
                if panel == nil {
                    let _ = tx.send(Err(anyhow!("could not create save panel")));
                    return;
                }
                let bytes = directory.as_os_str().as_bytes();
                if !bytes.is_empty() {
                    let url = CFURLCreateFromFileSystemRepresentation(
                        std::ptr::null(),
                        bytes.as_ptr(),
                        bytes.len() as isize,
                        true,
                    );
                    if !url.is_null() {
                        panel.setDirectoryURL(url as id);
                        CFRelease(url);
                    }
                }
                let name = StrongPtr::new(NSString::alloc(nil).init_str(suggested_name));
                let _: () = msg_send![panel, setNameFieldStringValue: *name];
                let tx = Cell::new(Some(tx));
                let retained = StrongPtr::retain(panel);
                let handler = ConcreteBlock::new(move |response: isize| {
                    let Some(tx) = tx.take() else { return };
                    // Never unwind through the Objective-C completion handler.
                    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| {
                        let result = if response == NSModalResponse::NSModalResponseOk as isize {
                            save_path((*retained).URL()).map(Some)
                        } else if response == NSModalResponse::NSModalResponseCancel as isize {
                            Ok(None)
                        } else {
                            Err(anyhow!("could not display save panel"))
                        };
                        let _ = tx.send(result);
                    })) {
                        std::mem::forget(payload);
                    }
                })
                .copy();
                let _: () = msg_send![panel, beginWithCompletionHandler: &*handler];
            });
        })
        .detach();
    rx
}

unsafe fn save_path(url: id) -> Result<PathBuf> {
    // SAFETY: AppKit supplies a borrowed NSURL valid throughout the completion.
    // Copy the filesystem representation while the URL is still alive.
    unsafe {
        ensure!(url != nil && url.isFileURL() == YES, "missing save URL");
        let bytes: *const c_char = msg_send![url, fileSystemRepresentation];
        ensure!(!bytes.is_null(), "missing save path");
        let path = Path::new(OsStr::from_bytes(CStr::from_ptr(bytes).to_bytes()));
        ensure!(
            path.is_absolute() && path.file_name().is_some(),
            "invalid save path"
        );
        Ok(path.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_url_preserves_the_entire_confirmed_filename() {
        // SAFETY: Only Foundation URL conversion is needed, no AppKit window.
        objc::rc::autoreleasepool(|| unsafe {
            assert!(save_path(nil).is_err());
            for path in [
                "/tmp/mix.m3u8.m3u",
                "/tmp/备份.json.json",
                "/tmp/Iris.txt.t",
            ] {
                let name = StrongPtr::new(NSString::alloc(nil).init_str(path));
                let url = NSURL::fileURLWithPath_isDirectory_(nil, *name, cocoa::base::NO);
                assert_eq!(save_path(url).unwrap(), Path::new(path));
            }
        });
    }
}
