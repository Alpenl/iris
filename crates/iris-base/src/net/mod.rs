//! Shared network, transport, system DNS, and loopback HTTP utilities.

#[doc(hidden)]
pub mod fuzz_net;
pub mod hls;
#[forbid(unsafe_code)]
pub mod http_auth;
pub mod http_client;
pub mod loopback_http;
pub mod range;
