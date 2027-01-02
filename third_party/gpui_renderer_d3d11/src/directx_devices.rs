/// Platform-independent device-lost recovery state machine shared by
/// `D3D11Renderer` and `try_to_recover_from_device_lost`.
#[cfg(any(target_os = "windows", test))]
pub(crate) mod recovery {
    use std::time::Duration;

    pub(crate) const MAX_RECOVERY_ATTEMPTS: u64 = 5;

    /// Backoff before attempt `attempt` (0-indexed; attempt 0 runs immediately).
    pub(crate) fn retry_delay(attempt: u64) -> Option<Duration> {
        (attempt > 0).then(|| Duration::from_millis(100 + attempt * 10))
    }

    /// Runs up to `MAX_RECOVERY_ATTEMPTS` attempts of `attempt_fn`, waiting via
    /// `sleep` between retries. Stops at the first `Ok` or returns the last `Err`.
    pub(crate) fn retry_attempts<T, E>(
        mut attempt_fn: impl FnMut(u64) -> Result<T, E>,
        mut sleep: impl FnMut(Duration),
    ) -> Result<T, E> {
        let mut attempt = 0;
        loop {
            if let Some(delay) = retry_delay(attempt) {
                sleep(delay);
            }
            match attempt_fn(attempt) {
                Ok(value) => return Ok(value),
                Err(err) if attempt + 1 >= MAX_RECOVERY_ATTEMPTS => return Err(err),
                Err(_) => attempt += 1,
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum DrawGate {
        /// Skip drawing safely while recovery is pending or resources are absent.
        Skip,
        /// GPU resources are present and ready to render.
        Render,
    }

    /// Tracks `D3D11Renderer`'s immutable DirectComposition mode and draw readiness
    /// across device-lost teardown and retry attempts.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct RecoveryState {
        disable_direct_composition: bool,
        ready: bool,
        skip_draws: bool,
    }

    impl RecoveryState {
        pub(crate) const fn new(disable_direct_composition: bool) -> Self {
            Self {
                disable_direct_composition,
                ready: true,
                skip_draws: false,
            }
        }

        #[cfg(test)]
        pub(crate) const fn disable_direct_composition(&self) -> bool {
            self.disable_direct_composition
        }

        #[cfg(test)]
        pub(crate) const fn is_ready(&self) -> bool {
            self.ready
        }

        #[cfg(test)]
        pub(crate) const fn skip_draws(&self) -> bool {
            self.skip_draws
        }

        pub(crate) fn begin_recovery(&mut self) {
            self.ready = false;
            self.skip_draws = true;
        }

        pub(crate) fn finish_recovery(&mut self) {
            self.ready = true;
            self.skip_draws = true;
        }

        /// Re-enables drawing only when GPU resources are actually installed.
        pub(crate) fn mark_drawable(&mut self) {
            if self.ready {
                self.skip_draws = false;
            }
        }

        pub(crate) const fn draw_gate(&self) -> DrawGate {
            if self.skip_draws || !self.ready {
                DrawGate::Skip
            } else {
                DrawGate::Render
            }
        }

        /// Executes the bounded recovery retry loop, always passing the original
        /// immutable `disable_direct_composition` setting to every attempt and
        /// leaving drawing paused if all attempts fail.
        pub(crate) fn recover<E>(
            &mut self,
            mut attempt: impl FnMut(bool) -> Result<(), E>,
            sleep: impl FnMut(Duration),
        ) -> Result<(), E> {
            let disable_dc = self.disable_direct_composition;
            retry_attempts(
                |_| {
                    self.begin_recovery();
                    attempt(disable_dc)?;
                    self.finish_recovery();
                    Ok(())
                },
                sleep,
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn first_attempt_failure_preserves_direct_composition_and_recovers_on_retry() {
            let mut state = RecoveryState::new(false);
            let mut resources = Some("initial-resources");
            let mut direct_composition = Some("initial-dcomp-topmost");
            let mut seen_disable_flags = Vec::new();
            let mut delays = Vec::new();
            let mut attempts = 0u64;

            let result = state.recover(
                |disable_dc| {
                    // Teardown clears old targets before attempting rebuild.
                    resources.take();
                    direct_composition.take();
                    seen_disable_flags.push(disable_dc);
                    let current = attempts;
                    attempts += 1;
                    if current == 0 {
                        return Err("transient driver reset");
                    }
                    resources = Some("rebuilt-resources");
                    if !disable_dc {
                        direct_composition = Some("rebuilt-dcomp-topmost");
                    }
                    Ok(())
                },
                |delay| delays.push(delay),
            );

            assert_eq!(result, Ok(()));
            assert_eq!(seen_disable_flags, vec![false, false]);
            assert_eq!(delays, vec![Duration::from_millis(110)]);
            assert_eq!(resources, Some("rebuilt-resources"));
            assert_eq!(direct_composition, Some("rebuilt-dcomp-topmost"));
            assert!(!state.disable_direct_composition());
            assert!(state.is_ready());
            assert!(state.skip_draws());
            assert_eq!(state.draw_gate(), DrawGate::Skip);

            state.mark_drawable();
            assert!(!state.skip_draws());
            assert_eq!(state.draw_gate(), DrawGate::Render);
        }

        #[test]
        fn total_recovery_failure_keeps_draws_skipped_even_after_mark_drawable() {
            let mut state = RecoveryState::new(false);
            let mut resources = Some("initial-resources");
            let mut direct_composition = Some("initial-dcomp-topmost");
            let mut seen_disable_flags = Vec::new();
            let mut delays = Vec::new();
            let mut attempts = 0u64;

            let result = state.recover(
                |disable_dc| {
                    resources.take();
                    direct_composition.take();
                    seen_disable_flags.push(disable_dc);
                    attempts += 1;
                    Err(attempts)
                },
                |delay| delays.push(delay),
            );

            assert_eq!(result, Err(MAX_RECOVERY_ATTEMPTS));
            assert_eq!(seen_disable_flags, vec![false; 5]);
            assert_eq!(
                delays,
                vec![
                    Duration::from_millis(110),
                    Duration::from_millis(120),
                    Duration::from_millis(130),
                    Duration::from_millis(140),
                ]
            );
            assert!(resources.is_none());
            assert!(direct_composition.is_none());
            assert!(!state.is_ready());
            assert!(state.skip_draws());
            assert_eq!(state.draw_gate(), DrawGate::Skip);

            // Even if a forced-update path invokes mark_drawable(), drawing MUST stay
            // skipped while resources are absent so draw() never panics.
            state.mark_drawable();
            assert!(!state.is_ready());
            assert!(state.skip_draws());
            assert_eq!(state.draw_gate(), DrawGate::Skip);

            // A subsequent recovery once the driver is back still preserves DirectComposition.
            let later = state.recover(
                |disable_dc| {
                    assert!(!disable_dc);
                    resources = Some("recovered-later");
                    direct_composition = Some("recovered-dcomp-topmost");
                    Ok::<(), ()>(())
                },
                |_| panic!("first attempt succeeds without sleeping"),
            );
            assert_eq!(later, Ok(()));
            assert!(state.is_ready());
            assert_eq!(state.draw_gate(), DrawGate::Skip);
            state.mark_drawable();
            assert_eq!(state.draw_gate(), DrawGate::Render);
            assert_eq!(direct_composition, Some("recovered-dcomp-topmost"));
        }

        #[test]
        fn disabled_direct_composition_stays_disabled_and_first_try_needs_no_sleep() {
            let mut state = RecoveryState::new(true);
            let mut seen = Vec::new();
            let mut attempts = 0u64;
            let result = state.recover(
                |disable_dc| {
                    seen.push(disable_dc);
                    attempts += 1;
                    if attempts == 1 { Err("retry") } else { Ok(()) }
                },
                |_| {},
            );
            assert_eq!(result, Ok(()));
            assert_eq!(seen, vec![true, true]);
            assert!(state.disable_direct_composition());

            let mut immediate = RecoveryState::new(false);
            let mut slept = false;
            assert_eq!(
                immediate.recover(
                    |disable_dc| {
                        assert!(!disable_dc);
                        Ok::<(), ()>(())
                    },
                    |_| slept = true
                ),
                Ok(())
            );
            assert!(!slept);
            assert_eq!(immediate.draw_gate(), DrawGate::Skip);
            immediate.mark_drawable();
            assert_eq!(immediate.draw_gate(), DrawGate::Render);
        }
    }
}

#[cfg(target_os = "windows")]
use anyhow::{Context, Result};
#[cfg(target_os = "windows")]
use gpui_util::ResultExt;
#[cfg(target_os = "windows")]
use windows::Win32::{
    Foundation::HMODULE,
    Graphics::{
        Direct3D::{
            D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
        },
        Direct3D11::{
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG,
            D3D11_FEATURE_D3D10_X_HARDWARE_OPTIONS, D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS,
            D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
        },
        Dxgi::{
            CreateDXGIFactory2, DXGI_CREATE_FACTORY_DEBUG, DXGI_CREATE_FACTORY_FLAGS,
            IDXGIAdapter1, IDXGIFactory6,
        },
    },
};
#[cfg(target_os = "windows")]
use windows::core::Interface;

#[cfg(target_os = "windows")]
pub(crate) fn try_to_recover_from_device_lost<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    recovery::retry_attempts(|_| f(), std::thread::sleep)
        .context("Failed to recover from lost DirectX device after multiple attempts")
}

#[cfg(target_os = "windows")]
#[derive(Clone)]
pub(crate) struct DirectXDevices {
    pub(crate) adapter: IDXGIAdapter1,
    pub(crate) dxgi_factory: IDXGIFactory6,
    pub(crate) device: ID3D11Device,
    pub(crate) device_context: ID3D11DeviceContext,
}

#[cfg(target_os = "windows")]
impl DirectXDevices {
    pub(crate) fn new() -> Result<Self> {
        let debug_layer_available = check_debug_layer_available();
        let dxgi_factory =
            get_dxgi_factory(debug_layer_available).context("Creating DXGI factory")?;
        let (adapter, device, device_context, feature_level) =
            get_adapter(&dxgi_factory, debug_layer_available).context("Getting DXGI adapter")?;
        match feature_level {
            D3D_FEATURE_LEVEL_11_1 => {
                log::info!("Created device with Direct3D 11.1 feature level.")
            }
            D3D_FEATURE_LEVEL_11_0 => {
                log::info!("Created device with Direct3D 11.0 feature level.")
            }
            D3D_FEATURE_LEVEL_10_1 => {
                log::info!("Created device with Direct3D 10.1 feature level.")
            }
            _ => unreachable!(),
        }

        Ok(Self {
            adapter,
            dxgi_factory,
            device,
            device_context,
        })
    }
}

#[cfg(target_os = "windows")]
#[inline]
fn check_debug_layer_available() -> bool {
    #[cfg(debug_assertions)]
    {
        use windows::Win32::Graphics::Dxgi::{DXGIGetDebugInterface1, IDXGIInfoQueue};

        unsafe { DXGIGetDebugInterface1::<IDXGIInfoQueue>(0) }
            .log_err()
            .is_some()
    }
    #[cfg(not(debug_assertions))]
    {
        false
    }
}

#[cfg(target_os = "windows")]
#[inline]
fn get_dxgi_factory(debug_layer_available: bool) -> Result<IDXGIFactory6> {
    let factory_flag = if debug_layer_available {
        DXGI_CREATE_FACTORY_DEBUG
    } else {
        #[cfg(debug_assertions)]
        log::warn!(
            "Failed to get DXGI debug interface. DirectX debugging features will be disabled."
        );
        DXGI_CREATE_FACTORY_FLAGS::default()
    };
    unsafe { Ok(CreateDXGIFactory2(factory_flag)?) }
}

#[cfg(target_os = "windows")]
#[inline]
fn get_adapter(
    dxgi_factory: &IDXGIFactory6,
    debug_layer_available: bool,
) -> Result<(
    IDXGIAdapter1,
    ID3D11Device,
    ID3D11DeviceContext,
    D3D_FEATURE_LEVEL,
)> {
    for adapter_index in 0.. {
        let adapter: IDXGIAdapter1 = unsafe { dxgi_factory.EnumAdapters(adapter_index)?.cast()? };
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            let gpu_name = String::from_utf16_lossy(&desc.Description)
                .trim_matches(char::from(0))
                .to_string();
            log::info!("Using GPU: {}", gpu_name);
        }
        // Check to see whether the adapter supports Direct3D 11 and create
        // the device if it does.
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut feature_level = D3D_FEATURE_LEVEL::default();
        if let Some(device) = get_device(
            &adapter,
            Some(&mut context),
            Some(&mut feature_level),
            debug_layer_available,
        )
        .log_err()
        {
            return Ok((adapter, device, context.unwrap(), feature_level));
        }
    }

    unreachable!()
}

#[cfg(target_os = "windows")]
#[inline]
fn get_device(
    adapter: &IDXGIAdapter1,
    context: Option<*mut Option<ID3D11DeviceContext>>,
    feature_level: Option<*mut D3D_FEATURE_LEVEL>,
    debug_layer_available: bool,
) -> Result<ID3D11Device> {
    let mut device: Option<ID3D11Device> = None;
    let device_flags = if debug_layer_available {
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_DEBUG
    } else {
        D3D11_CREATE_DEVICE_BGRA_SUPPORT
    };
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            device_flags,
            // 4x MSAA is required for Direct3D Feature Level 10.1 or better
            Some(&[
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
            ]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            feature_level,
            context,
        )?;
    }
    let device = device.unwrap();
    let mut data = D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS::default();
    unsafe {
        device
            .CheckFeatureSupport(
                D3D11_FEATURE_D3D10_X_HARDWARE_OPTIONS,
                &mut data as *mut _ as _,
                std::mem::size_of::<D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS>() as u32,
            )
            .context("Checking GPU device feature support")?;
    }
    if data
        .ComputeShaders_Plus_RawAndStructuredBuffers_Via_Shader_4_x
        .as_bool()
    {
        Ok(device)
    } else {
        Err(anyhow::anyhow!(
            "Required feature StructuredBuffer is not supported by GPU/driver"
        ))
    }
}
