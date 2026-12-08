//! Explicit command receipts for resources that must outlive native work.
use super::{Error, Mpv, Result, check, sys, with_cstr_array};
impl Mpv {
    pub fn command_with_reply(&self, id: u64, args: &[&str]) -> Result<()> {
        if id == 0 {
            return Err(Error {
                code: sys::MPV_ERROR_INVALID_PARAMETER,
                context: "zero command receipt".into(),
            });
        }
        with_cstr_array(args, |pointers| {
            // SAFETY: a live handle and NULL-terminated borrowed strings; libmpv
            // copies the command before returning. The receipt contains no pointers.
            check(
                unsafe { sys::mpv_command_async(self.handle, id, pointers) },
                || "command_with_reply".into(),
            )
        })
    }
}
