//! Local rehearsals only. Use the application's reviewed objects. The
//! receivers exist entirely in each test and advance by synthetic days.
//! No wire format, real account, credential store or network service.
#[path = "diagnostics/automatic.rs"]
mod automatic;
#[path = "diagnostics/guest.rs"]
mod guest;
