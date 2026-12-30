//! The Windows release player uses the GUI subsystem, so Explorer never
//! opens a console beside its window. Commands started from a terminal
//! must attach to that terminal before they can print or read a reply.

/// How to start a command that asks for a reply. A Windows shell does not
/// wait for a GUI program, and both would read the reply. This form waits in
/// Command Prompt and PowerShell.
pub(crate) const COMMAND: &str = if cfg!(target_os = "windows") {
    "cmd /c start /wait iris"
} else {
    "iris"
};

/// Call only for a command that finishes without a window. A window attached
/// to a terminal would be terminated along with it.
#[cfg(target_os = "windows")]
pub(crate) fn attach_parent() {
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType},
        System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE,
            STD_OUTPUT_HANDLE, SetStdHandle,
        },
    };

    // SAFETY: These calls only query and set this process's standard handles.
    // GetFileType rejects missing handles, and no handle is closed here.
    unsafe {
        let streams = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|stream| {
            let handle = GetStdHandle(stream);
            (stream, handle, GetFileType(handle) != FILE_TYPE_UNKNOWN)
        });
        if streams.iter().all(|(_, _, usable)| *usable) || AttachConsole(ATTACH_PARENT_PROCESS) == 0
        {
            return;
        }
        // Attaching may replace all three. Keep the caller's pipes and files.
        for (stream, handle, usable) in streams {
            if usable {
                SetStdHandle(stream, handle);
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn attach_parent() {}
