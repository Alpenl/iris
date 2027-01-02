//! Safe high-level guest helpers and shared strict wire validation for ABI v2
//! plugins (typed event dispatch, tasks, blobs, stream replies, host crypto,
//! clocks, randomness, and bounded JSON).
pub use iris_api as api;
pub use iris_api::v2::ViewportGesture;
pub use iris_api::{ApiCompatibility, ApiVersion, PLUGIN_API_VERSION, check_api_compatibility};
pub use serde_json;
pub mod client;
pub mod json;
pub mod ops;
pub mod preset;
pub mod source;
#[cfg(not(target_arch = "wasm32"))]
pub mod testing;
pub mod ui;
pub mod viewer;
pub mod window;
pub mod workbench_view;

#[cfg(any(target_arch = "wasm32", test))]
pub(crate) mod host_abi {
    use iris_api::v2::ErrorCode;

    pub(crate) fn decode_result(value: i64) -> Result<u64, ErrorCode> {
        if value < 0 {
            Err(i32::try_from(value)
                .ok()
                .and_then(ErrorCode::from_i32)
                .unwrap_or(ErrorCode::Internal))
        } else {
            Ok(value as u64)
        }
    }

    pub(crate) fn try_len<T: TryFrom<u64>>(
        value: u64,
        overflow: ErrorCode,
    ) -> Result<T, ErrorCode> {
        T::try_from(value).map_err(|_| overflow)
    }

    pub(crate) fn decode_len<T: TryFrom<u64>>(
        value: i64,
        overflow: ErrorCode,
    ) -> Result<T, ErrorCode> {
        try_len(decode_result(value)?, overflow)
    }
}

#[cfg(target_arch = "wasm32")]
pub mod guest;

/// Returns `true` when `event` (or a `HostEvent::Window` payload) decoded as
/// [`iris_api::v2::HostEvent::Unknown`], allowing guests to ignore future host events cleanly.
pub fn is_unknown_event<T>(event: &iris_api::v2::HostEvent<T>) -> bool {
    match event {
        iris_api::v2::HostEvent::Unknown => true,
        iris_api::v2::HostEvent::Window { body, .. } => is_unknown_event(body),
        _ => false,
    }
}

/// Static wire error labels avoiding `core::fmt::Debug` table bloat in Wasm guests.
pub const fn error_message(code: iris_api::v2::ErrorCode) -> &'static str {
    use iris_api::v2::ErrorCode;
    match code {
        ErrorCode::InvalidArgument => "InvalidArgument",
        ErrorCode::Denied => "Denied",
        ErrorCode::QuotaExceeded => "QuotaExceeded",
        ErrorCode::Backpressure => "Backpressure",
        ErrorCode::Cancelled => "Cancelled",
        ErrorCode::Timeout => "Timeout",
        ErrorCode::StaleHandle => "StaleHandle",
        ErrorCode::Unsupported => "Unsupported",
        ErrorCode::IoError => "IoError",
        ErrorCode::AuthFailed => "AuthFailed",
        ErrorCode::RangeInvalid => "RangeInvalid",
        ErrorCode::BadState => "BadState",
        ErrorCode::Internal => "Internal",
        ErrorCode::OutOfWindow => "OutOfWindow",
    }
}

/// Export a typed ABI v2 plugin without intermediate `serde_json::Value` parsing
/// or `format!("{code:?}")` binary bloat.
///
/// Forms:
/// - `export_typed_plugin!(handler_fn);` — stateless `fn(E) -> Result<Vec<C>, ErrorCode>`.
/// - `export_typed_plugin!(PluginType, |plugin, event| expr);` — Wasm-gated stateful
///   `thread_local!` export returning `Result<Vec<HostCommand>, ErrorCode>`.
#[macro_export]
macro_rules! export_typed_plugin {
    ($handler:path) => {
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn iris_abi_version() -> i32 {
            $crate::api::v2::ABI_VERSION as i32
        }
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub extern "C" fn iris_alloc(len: u32) -> u32 {
            $crate::guest::allocate(len)
        }
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn iris_dealloc(ptr: u32, len: u32) {
            // SAFETY: the host returns exactly the SDK allocation's ptr/len.
            unsafe { $crate::guest::deallocate(ptr, len) }
        }
        #[cfg(target_arch = "wasm32")]
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn iris_on_event(ptr: u32, len: u32) -> u64 {
            // SAFETY: the host owns a live allocation throughout this callback.
            unsafe { $crate::guest::dispatch_typed(ptr, len, $handler) }
        }
        #[cfg(not(target_arch = "wasm32"))]
        const _: fn() = || {
            fn check<E, C>(_: fn(E) -> Result<Vec<C>, $crate::api::v2::ErrorCode>) {}
            check($handler);
        };
    };
    ($plugin:ty, |$state:ident, $event:ident| $body:expr) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            std::thread_local! {
                static PLUGIN: std::cell::RefCell<$plugin> =
                    std::cell::RefCell::new(<$plugin>::default());
            }
            fn dispatch(
                $event: $crate::api::v2::HostEvent<$crate::serde_json::Value>,
            ) -> Result<Vec<$crate::api::v2::HostCommand>, $crate::api::v2::ErrorCode> {
                if $crate::is_unknown_event(&$event) {
                    return Ok(Vec::new());
                }
                PLUGIN.with_borrow_mut(|$state| $body)
            }
            $crate::export_typed_plugin!(dispatch);
        };
    };
}

#[cfg(test)]
mod tests {
    use super::error_message;
    use crate::json::decode;
    use iris_api::v2::{ErrorCode, HostCommand, HostEvent, Id, MESSAGE_LIMIT};
    use serde_json::Value;

    fn stateless_handler(_event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
        Ok(Vec::new())
    }
    crate::export_typed_plugin!(stateless_handler);

    #[test]
    fn error_messages_match_debug_variant_names() {
        for raw in -14..=-1 {
            let code = ErrorCode::from_i32(raw).expect("valid error code");
            assert_eq!(error_message(code), format!("{code:?}"));
        }
    }

    #[test]
    fn typed_host_event_decodes_directly_without_value_roundtrip() {
        let raw = br#"{"event":"window_closed","window":"42"}"#;
        let event: HostEvent<Value> = decode(raw, MESSAGE_LIMIT).unwrap();
        assert!(matches!(event, HostEvent::WindowClosed { window: Id(42) }));
        assert!(!super::is_unknown_event(&event));

        let future = br#"{"event":"future_v3_event","nested":{"x":1}}"#;
        let unknown: HostEvent<Value> = decode(future, MESSAGE_LIMIT).unwrap();
        assert!(matches!(unknown, HostEvent::Unknown));
        assert!(super::is_unknown_event(&unknown));

        let wrapped = br#"{"event":"window","window":"1","generation":{"media":"0","seek":"0","context":"0"},"body":{"event":"future_v3_event"}}"#;
        let wrapped_unknown: HostEvent<Value> = decode(wrapped, MESSAGE_LIMIT).unwrap();
        assert!(super::is_unknown_event(&wrapped_unknown));
    }

    #[test]
    fn host_abi_checked_len_rejects_u32_overflow_instead_of_truncating() {
        use super::host_abi::{decode_len, try_len};

        // Counterexamples: values > u32::MAX must fail instead of silently truncating on wasm32.
        for overflow in [1i64 << 32, (1i64 << 32) | 42, i64::MAX] {
            assert_eq!(
                decode_len::<u32>(overflow, ErrorCode::QuotaExceeded),
                Err(ErrorCode::QuotaExceeded)
            );
            assert_eq!(
                decode_len::<u32>(overflow, ErrorCode::Internal),
                Err(ErrorCode::Internal)
            );
            assert_eq!(
                try_len::<u32>(overflow as u64, ErrorCode::Internal),
                Err(ErrorCode::Internal)
            );
        }

        // Negative host error codes propagate cleanly.
        assert_eq!(
            decode_len::<u32>(ErrorCode::QuotaExceeded as i64, ErrorCode::Internal),
            Err(ErrorCode::QuotaExceeded)
        );
        assert_eq!(
            decode_len::<u32>(i64::MIN, ErrorCode::QuotaExceeded),
            Err(ErrorCode::Internal)
        );

        // Normal controls fit cleanly.
        for ok in [0i64, 1, 1024, i64::from(u32::MAX)] {
            assert_eq!(
                decode_len::<u32>(ok, ErrorCode::QuotaExceeded),
                Ok(ok as u32)
            );
            assert_eq!(
                decode_len::<usize>(ok, ErrorCode::QuotaExceeded),
                Ok(ok as usize)
            );
        }
    }
}

/// Return component acknowledgements in the same callback as the requested operation.
pub mod component {
    use crate::api::v2::{
        ComponentFailure, ComponentOutcome, ComponentRejection, ComponentValue, HostCommand, Id,
        WireU64,
    };

    pub fn applied() -> HostCommand {
        HostCommand::ComponentResult {
            outcome: ComponentOutcome::Applied,
        }
    }
    pub fn rejected(reason: ComponentRejection) -> HostCommand {
        HostCommand::ComponentResult {
            outcome: ComponentOutcome::Rejected { reason },
        }
    }
    pub fn failed(code: ComponentFailure) -> HostCommand {
        HostCommand::ComponentResult {
            outcome: ComponentOutcome::Failed { code },
        }
    }
    pub fn state(
        use_id: Id,
        revision: u64,
        values: impl IntoIterator<Item = (String, ComponentValue)>,
    ) -> HostCommand {
        HostCommand::ComponentState {
            use_id,
            revision: WireU64(revision),
            values: values.into_iter().collect(),
        }
    }
}
